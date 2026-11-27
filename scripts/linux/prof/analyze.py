#!/usr/bin/env python3
"""analyze.py <samples.txt> <maps.txt> <victory.exe> [top=60] [threads.txt]
Groups sampler output by module, symbolizes victory.exe (preferred base, PDB beside it)."""
import bisect, collections, subprocess, sys

samples, maps, exe = sys.argv[1], sys.argv[2], sys.argv[3]
TOP = int(sys.argv[4]) if len(sys.argv) > 4 else 60
names = {}
if len(sys.argv) > 5:
    for ln in open(sys.argv[5]):
        p = ln.split(None, 1)
        if len(p) == 2: names[int(p[0])] = p[1].strip()

out = subprocess.run(["llvm-readobj", "--file-headers", exe], capture_output=True, text=True).stdout
base = int(out.split("ImageBase: ")[1].split()[0], 16)
size = int(out.split("SizeOfImage: ")[1].split()[0])

regs = []
for ln in open(maps):
    p = ln.split()
    lo, hi = (int(x, 16) for x in p[0].split("-"))
    path = p[5] if len(p) > 5 else "[anon]"
    regs.append((lo, hi, path.rsplit("/", 1)[-1]))
regs.sort()
starts = [r[0] for r in regs]

def module(ip):
    if base <= ip < base + size: return "victory.exe"
    i = bisect.bisect_right(starts, ip) - 1
    if i >= 0 and regs[i][0] <= ip < regs[i][1]: return regs[i][2] if regs[i][2] != "[anon]" else f"[anon {ip >> 24:#x}xxxxxx]"
    return "[unmapped]"

mods, vic, per_thread = collections.Counter(), collections.Counter(), collections.defaultdict(collections.Counter)
n = 0
for ln in open(samples):
    t, ip = ln.split(); ip = int(ip, 16); t = int(t); n += 1
    m = module(ip); mods[m] += 1; per_thread[t][m] += 1
    if m == "victory.exe": vic[ip] += 1

print(f"{n} samples")
print("\n== modules")
for m, c in mods.most_common(25): print(f"{100*c/n:6.2f}%  {m}")

# symbolize victory.exe IPs to functions
ips = list(vic)
res = subprocess.run(["llvm-symbolizer", "--obj", exe, "--no-inlines", "--functions=linkage", "--demangle"],
                     input="\n".join(hex(i) for i in ips), capture_output=True, text=True).stdout
blocks = [b for b in res.strip().split("\n\n")]
func = collections.Counter(); ip2f = {}
for ip, b in zip(ips, blocks):
    f = b.split("\n")[0]
    # shorten rust generics/hashes
    f = f.replace("victory_gpu::", "gpu::")
    ip2f[ip] = f; func[f] += vic[ip]
print(f"\n== victory.exe functions (self time; % of all samples)")
for f, c in func.most_common(TOP): print(f"{100*c/n:6.2f}%  {f[:170]}")

print("\n== busiest threads")
tot = collections.Counter({t: sum(c.values()) for t, c in per_thread.items()})
for t, c in tot.most_common(15):
    top = ", ".join(f"{m} {100*k/c:.0f}%" for m, k in per_thread[t].most_common(3))
    print(f"{100*c/n:6.2f}%  tid {t} {names.get(t, '')[:30]:30}  {top}")
