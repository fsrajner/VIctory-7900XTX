#!/usr/bin/env python3
"""offcpu.py <pid> <seconds> <out>: samples state+wchan of every thread at ~50 Hz."""
import collections, os, sys, time
pid, secs, out = sys.argv[1], float(sys.argv[2]), sys.argv[3]
c = collections.Counter(); names = {}; n = 0
end = time.time() + secs
while time.time() < end:
    try: tids = os.listdir(f"/proc/{pid}/task")
    except FileNotFoundError: break
    for t in tids:
        try:
            if t not in names: names[t] = open(f"/proc/{pid}/task/{t}/comm").read().strip()
            s = open(f"/proc/{pid}/task/{t}/stat").read(); st = s[s.rfind(")") + 2]
            w = open(f"/proc/{pid}/task/{t}/wchan").read().strip() if st != "R" else "-"
        except OSError: continue
        c[(t, st, w)] += 1
    n += 1; time.sleep(0.02)
with open(out, "w") as f:
    f.write(f"{n} rounds\n")
    per = collections.defaultdict(collections.Counter)
    for (t, st, w), k in c.items(): per[t][f"{st}:{w}"] += k
    for t, cc in sorted(per.items(), key=lambda kv: -sum(v for s, v in kv[1].items() if s[0] in "RD")):
        tot = sum(cc.values())
        f.write(f"{t} {names.get(t,'')[:16]:16} " + ", ".join(f"{s} {100*v/tot:.0f}%" for s, v in cc.most_common(4)) + "\n")
