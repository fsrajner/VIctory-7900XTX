#!/usr/bin/env python3
"""ab-slow.py <pairs> [skip_s=5] [share=0.2] [logs_dir]

The A/B behind the frame rate: for the last 2*<pairs> runs in the logs folder (ab2.sh runs
A, B, A, B, ... in that order), every figure slow-windows.py reads, as the median over the
runs of each side, in the slowest seconds, the fastest and all of them. Sorted by how much
B differs from A in the slow seconds. So a change that makes its own part faster shows it
even when the frame waits for something else.
"""
import glob
import json
import os
import statistics
import subprocess
import sys

here = os.path.dirname(os.path.abspath(__file__))
pairs = int(sys.argv[1])
skip = sys.argv[2] if len(sys.argv) > 2 else "5"
share = sys.argv[3] if len(sys.argv) > 3 else "0.2"
logs = sys.argv[4] if len(sys.argv) > 4 else os.path.expanduser("~/Games/Leonidas/DexNomRuntime/logs")
runs = sorted(glob.glob(os.path.join(logs, "run-*-port.log")), key=os.path.getmtime)[-2 * pairs:]
if len(runs) < 2 * pairs:
    sys.exit("not enough runs")
sides = {"A": [], "B": []}
for i, log in enumerate(runs):
    out = log + ".windows.json"
    r = subprocess.run([sys.executable, "-I", os.path.join(here, "slow-windows.py"), log, skip, share, out], capture_output=True, text=True)
    if r.returncode != 0 or not os.path.exists(out):
        print(f"skipped {os.path.basename(log)}: {r.stderr.strip() or r.stdout.strip()}")
        continue
    sides["A" if i % 2 == 0 else "B"].append(json.load(open(out)))
if not sides["A"] or not sides["B"]:
    sys.exit("a side has no runs")
keys = sorted({k for side in sides.values() for run in side for k in run["slow"]})
med = lambda side, part, k: statistics.median(run[part].get(k, 0.0) for run in sides[side])
print(f"runs: A {len(sides['A'])}, B {len(sides['B'])} (oldest first: {', '.join(os.path.basename(r)[4:17] for r in runs)})")
print(f"{'figure':30} {'slow A':>8} {'slow B':>8} {'diff':>8}   {'fast A':>8} {'fast B':>8}   {'all A':>8} {'all B':>8}")
rows = [(k, med('A', 'slow', k), med('B', 'slow', k), med('A', 'fast', k), med('B', 'fast', k), med('A', 'all', k), med('B', 'all', k)) for k in keys]
rows.sort(key=lambda r: abs(r[2] - r[1]), reverse=True)
for k, sa, sb, fa, fb, aa, ab in rows:
    print(f"{k:30} {sa:8.1f} {sb:8.1f} {sb - sa:+8.1f}   {fa:8.1f} {fb:8.1f}   {aa:8.1f} {ab:8.1f}")
