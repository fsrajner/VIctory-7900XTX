#!/usr/bin/env python3
"""VICTORY_PROFILE kimenetének összesítése.

A fájl sorai: `thread <id> <start> <cpu ms> <samples> <name>` és
`stack <thread> <phase> <count> <frame>;<frame>;...` (a legbelső frame elöl, `module+rva`).
A victory.exe frame-eket llvm-symbolizerrel oldja fel (victory.pdb a victory.exe mellett).

Használat: profile-summary.py <profil.txt> <victory.exe> [--top 40] [--thread <név-részlet>]
Kimenet: szálak CPU-ideje; a legbelső frame szerinti "önidő" (ntdll rendszerhívások külön);
a függvények "teljes ideje" (bárhol a láncban), a runtime és a Wine-hívások közti határon.
"""
import collections
import re
import subprocess
import sys


def main():
    path, exe = sys.argv[1], sys.argv[2]
    top = int(sys.argv[sys.argv.index("--top") + 1]) if "--top" in sys.argv else 40
    only = sys.argv[sys.argv.index("--thread") + 1] if "--thread" in sys.argv else None
    threads, stacks = {}, []
    for line in open(path, encoding="utf-8", errors="replace"):
        parts = line.rstrip("\n").split(" ", 5)
        if parts[0] == "thread" and len(parts) >= 6:
            threads[parts[1]] = (float(parts[3]), int(parts[4]), parts[5])
        elif parts[0] == "stack" and len(parts) >= 5:
            tid, phase, count = parts[1], parts[2], int(parts[3])
            frames = line.rstrip("\n").split(" ", 4)[4].split(";")
            if only and only not in threads.get(tid, (0, 0, ""))[2]:
                continue
            stacks.append((tid, phase, count, [f for f in frames if f]))
    # victory.exe címek feloldása egyszerre.
    addrs = sorted({f for _, _, _, fr in stacks for f in fr if f.startswith("victory.exe+")})
    names = {}
    if addrs:
        inp = "\n".join(hex(0x140000000 + int(a.split("+")[1], 16)) for a in addrs) + "\n"
        out = subprocess.run(["llvm-symbolizer", "--obj=" + exe, "--functions=short", "--no-inlines", "--demangle"],
                             input=inp, capture_output=True, text=True).stdout.strip("\n").split("\n\n")
        for a, block in zip(addrs, out):
            fn = block.splitlines()[0] if block else "??"
            fn = re.sub(r"<[^<>]*(<[^<>]*>[^<>]*)*>", "<..>", fn)
            names[a] = "victory!" + fn[:110]
    # Wine-os DLL-ek (ntdll, kernelbase, ...): exporttábla alapján, a Proton mappájából.
    import os
    wdir = os.path.expanduser("~/.local/share/Steam/steamapps/common/Proton - Experimental/files/lib/wine/x86_64-windows")
    by_mod = collections.defaultdict(set)
    for _, _, _, fr in stacks:
        for f in fr:
            mod, _, off = f.partition("+")
            if mod.lower().endswith(".dll") and off:
                by_mod[mod.lower()].add(f)
    for mod, frames in by_mod.items():
        dll = os.path.join(wdir, mod)
        if not os.path.exists(dll):
            continue
        hdr = subprocess.run(["llvm-objdump", "-p", dll], capture_output=True, text=True).stdout
        m = re.search(r"ImageBase\s+([0-9a-fA-F]+)", hdr)
        base = int(m.group(1), 16) if m else 0
        fl = sorted(frames)
        inp = "\n".join(hex(base + int(f.split("+")[1], 16)) for f in fl) + "\n"
        out = subprocess.run(["llvm-symbolizer", "--obj=" + dll, "--functions=short", "--no-inlines"],
                             input=inp, capture_output=True, text=True).stdout.strip("\n").split("\n\n")
        for f, block in zip(fl, out):
            fn = block.splitlines()[0] if block else "??"
            if fn and fn != "??":
                names[f] = mod.removesuffix(".dll") + "!" + fn
    name = lambda f: names.get(f, f)
    total = sum(c for _, _, c, _ in stacks) or 1
    print(f"minták: {total}")
    print("\n== szálak (cpu ms, minták, név)")
    for tid, (cpu, n, nm) in sorted(threads.items(), key=lambda kv: -kv[1][0])[:15]:
        print(f"  {cpu:10.0f} {n:7d}  {tid} {nm}")
    self_t, incl, phases = collections.Counter(), collections.Counter(), collections.Counter()
    for tid, phase, c, fr in stacks:
        phases[phase] += c
        if not fr:
            continue
        # Önidő: a legbelső frame; ha az ntdll/kernelbase, a hívó runtime-frame-mel együtt.
        inner = name(fr[0])
        caller = next((name(f) for f in fr[1:] if f.startswith("victory.exe+")), "")
        self_t[f"{inner}  <-  {caller}" if not fr[0].startswith("victory.exe+") else inner] += c
        for f in set(fr):
            if f.startswith("victory.exe+"):
                incl[name(f)] += c
    print("\n== fázisok")
    for p, c in phases.most_common(12):
        print(f"  {100 * c / total:5.1f}%  {p}")
    print(f"\n== önidő (legbelső frame), top {top}")
    for k, c in self_t.most_common(top):
        print(f"  {100 * c / total:5.1f}%  {k[:200]}")
    print(f"\n== teljes idő (runtime-függvények), top {top}")
    for k, c in incl.most_common(top):
        print(f"  {100 * c / total:5.1f}%  {k}")


if __name__ == "__main__":
    main()
