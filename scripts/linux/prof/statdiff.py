#!/usr/bin/env python3
"""statdiff.py a.txt b.txt seconds: per-thread CPU% (user/sys) over the window, grouped by name."""
import collections, re, sys
def load(p):
    d = {}
    for ln in open(p):
        t, u, s, c = ln.rstrip("\n").split(" ", 3); d[t] = (int(u), int(s), c)
    return d
a, b, secs = load(sys.argv[1]), load(sys.argv[2]), float(sys.argv[3]); hz = 100
g = collections.defaultdict(lambda: [0, 0, 0]); tu = ts = 0
rows = []
for t, (u, s, c) in b.items():
    u0, s0, _ = a.get(t, (0, 0, c)); du, ds = (u - u0) / hz / secs * 100, (s - s0) / hz / secs * 100
    key = re.sub(r"[ :$]?\d+$", "", c); g[key][0] += du; g[key][1] += ds; g[key][2] += 1; tu += du; ts += ds
    rows.append((du + ds, du, ds, t, c))
print(f"total: user {tu:.0f}%  sys {ts:.0f}%  (100% = one core)")
for k, (u, s, n) in sorted(g.items(), key=lambda kv: -(kv[1][0] + kv[1][1]))[:18]:
    print(f"  {u+s:6.1f}%  user {u:5.1f}  sys {s:5.1f}  x{n:<3} {k}")
print("top threads:")
for tot, u, s, t, c in sorted(rows, reverse=True)[:12]:
    print(f"  {tot:6.1f}%  user {u:5.1f}  sys {s:5.1f}  {t} {c}")
