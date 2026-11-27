#!/usr/bin/env python3
"""pesym.py maps samples threads: attributes IPs to PE images (header mapped from a file at offset 0),
names them by nearest export (and COFF symbols via llvm-symbolizer when present)."""
import bisect, collections, re, subprocess, sys, os
maps, samples, threads = sys.argv[1:4]
names = {l.split(None,1)[0]: (l.split(None,1)[1].strip() if len(l.split(None,1))>1 else "") for l in open(threads)}
mods = []
for l in open(maps):
    p = l.split(maxsplit=5)
    if len(p) > 5 and p[2] == "00000000" and p[5].strip().lower().endswith((".dll", ".exe")):
        path = p[5].strip().replace("/run/host/", "/")
        lo = int(p[0].split("-")[0], 16)
        h = subprocess.run(["llvm-readobj", "--file-headers", path], capture_output=True, text=True).stdout
        m = re.search(r"SizeOfImage: (\d+)", h); b = re.search(r"ImageBase: (0x[0-9a-fA-F]+)", h)
        if m: mods.append((lo, lo + int(m.group(1)), path, int(b.group(1), 16)))
mods.sort(); starts = [m[0] for m in mods]
exports = {}
def exps(path):
    if path not in exports:
        out = subprocess.run(["llvm-readobj", "--coff-exports", path], capture_output=True, text=True).stdout
        e = sorted((int(r, 16), n) for n, r in re.findall(r"Name: (\S+)\n\s+RVA: (0x[0-9A-Fa-f]+)", out))
        exports[path] = e
    return exports[path]
c = collections.Counter(); thr = collections.defaultdict(collections.Counter); tot = 0
for l in open(samples):
    t, ip = l.split(); ip = int(ip, 16); tot += 1
    i = bisect.bisect_right(starts, ip) - 1
    if i < 0 or not (mods[i][0] <= ip < mods[i][1]): continue
    lo, hi, path, pref = mods[i]; rva = ip - lo
    e = exps(path); j = bisect.bisect_right([x[0] for x in e], rva) - 1
    nm = f"{os.path.basename(path)}!{e[j][1] if j >= 0 else '?'}+{rva - e[j][0] if j>=0 else rva:#x}"
    key = re.sub(r"\+0x[0-9a-f]+$", "", nm)
    c[key] += 1; thr[key][names.get(t, t)] += 1
print(f"{tot} samples; PE-image share {100*sum(c.values())/tot:.1f}%")
for k, v in c.most_common(30):
    print(f"{100*v/tot:5.2f}% {k[:60]:60} {', '.join(f'{n} {x}' for n, x in thr[k].most_common(2))}")
