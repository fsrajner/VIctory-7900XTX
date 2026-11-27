#!/usr/bin/env python3
"""VICTORY_AB napló-kiértékelő: ab-phases.py <run.log> [min_draws=500]
A >= min_draws draw/frame-es szakaszokból kombinációnként: súlyozott átlag ms/frame, és a
szomszédos szakaszpárokból (ugyanaz a jelenet) kapcsolónként a be/ki arány mediánja."""
import re, statistics, sys
ANSI = re.compile(r"\x1b\[[0-9;]*m")
PH = re.compile(r"A/B phase (\d+) bits (\d+) on \[([^\]]*)\]: (\d+) frames, mean ([0-9.]+) ms, median ([0-9.]+), p90 ([0-9.]+), (\d+) draws")
MIN = int(sys.argv[2]) if len(sys.argv) > 2 else 500
ph = []
names = {}
for line in open(sys.argv[1], encoding="utf-8", errors="replace"):
    m = PH.search(ANSI.sub("", line))
    if not m: continue
    n, bits, on, fr, mean, med, p90, dr = m.groups()
    for i, s in enumerate(on.split()):
        pass
    ph.append(dict(n=int(n), bits=int(bits), on=on.split(), frames=int(fr), mean=float(mean), median=float(med), draws=int(dr)))
ph = [p for p in ph if p["draws"] >= MIN and p["frames"] >= 3]
if not ph: sys.exit("nincs szakasz")
# switch names from phases where bits have exactly one bit set
for p in ph:
    if p["bits"] and p["bits"] & (p["bits"] - 1) == 0 and p["on"]:
        names[p["bits"].bit_length() - 1] = p["on"][0]
combo = {}
for p in ph:
    c = combo.setdefault(p["bits"], [0.0, 0])
    c[0] += p["mean"] * p["frames"]; c[1] += p["frames"]
print(f"{len(ph)} szakasz (>= {MIN} draw)")
for b, (t, f) in sorted(combo.items()):
    on = [names.get(i, f"bit{i}") for i in range(8) if b >> i & 1]
    print(f"  bits {b} [{' '.join(on) or '-'}]: {t / f:.1f} ms/frame átlag, {f} frame")
for i in sorted(set(i for b in combo for i in range(8) if b >> i & 1)):
    ratios = []
    for a, b in zip(ph, ph[1:]):
        if b["n"] != a["n"] + 1: continue
        if (a["bits"] ^ b["bits"]) != (1 << i): continue
        on, off = (a, b) if a["bits"] >> i & 1 else (b, a)
        ratios.append(on["mean"] / off["mean"])
    if ratios:
        print(f"  {names.get(i, f'bit{i}')}: be/ki arány medián {statistics.median(ratios):.3f} ({len(ratios)} szomszédos pár; <1 = gyorsabb)")
