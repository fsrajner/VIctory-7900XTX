#!/usr/bin/env python3
"""memlock-summary.py <list file: "spec log" per line (abn-last-logs.txt)>: per run, the title-memory
lock lines (memory::ready) averaged, its stages and questions, the longest list submit->end, split pieces."""
import re, sys, statistics as st

def nums(s):
    return [float(x) for x in re.findall(r"-?\d+(?:\.\d+)?", s)]

for line in open(sys.argv[1]):
    line = line.strip()
    if not line:
        continue
    spec, log = line.rsplit(" ", 1)
    mem, longest, sub, split, pieces = [], [], [], [], []
    for l in open(log, errors="replace"):
        if "title memory by address, per frame:" in l:
            t = l.split("per frame:", 1)[1]
            n = nums(t)
            # calls, wait, hold, maxwait, maxhold, bringup, cleared, frames, [left]
            mem.append(n)
        elif "the longest list translated since the last line" in l:
            t = l.split("(VICTORY_THIN):", 1)[1]
            n = nums(t)
            longest.append(n[0])
            sub.append(n[2])
        elif "lists split for several threads since the last line" in l:
            split.append(l.split("line", 1)[1].strip()[:160])
        elif "a list translated in pieces" in l:
            t = l.split("):", 1)[1]
            n = nums(t)
            pieces.append((n[2], n[0], n[1], t.strip()[:400]))
    print(f"== {spec}  ({log.rsplit('/',1)[-1]})")
    if mem:
        cols = list(zip(*[m[:9] for m in mem if len(m) >= 8]))
        def avg(i):
            return st.mean(cols[i]) if i < len(cols) else float("nan")
        def mx(i):
            return max(cols[i]) if i < len(cols) else float("nan")
        cleared = sum(cols[6]); frames = sum(cols[7])
        print(f"  ready/frame {avg(0):.0f}  wait {avg(1):.2f} ms (max line {mx(1):.1f})  hold {avg(2):.2f} ms (max line {mx(2):.1f})"
              f"  longest wait {mx(3):.1f} hold {mx(4):.1f}  bringup {avg(5):.1f}  refused cleared {cleared:.0f}/{frames:.0f}"
              + (f"  left-to-earlier {avg(8):.0f}/frame" if len(cols) > 8 else ""))
        # the 5 worst lines by wait
        worst = sorted(mem, key=lambda m: -m[1])[:5]
        print("  worst wait lines (calls, wait, hold, left):", "; ".join(f"{m[0]:.0f} {m[1]:.1f} {m[2]:.1f} {m[8] if len(m)>8 else 0:.0f}" for m in worst))
    if sub:
        s = sorted(sub, reverse=True)
        print(f"  submit->end longest per line: top {', '.join(f'{x:.0f}' for x in s[:8])} ms; median {st.median(sub):.1f}")
    if pieces:
        print(f"  pieces lines: {len(pieces)}; joined after split (ms): {', '.join(f'{p[0]:.0f}' for p in sorted(pieces, reverse=True)[:10])}")
        for p in sorted(pieces, reverse=True)[:3]:
            print("    ", p[3])
    for s_ in split[-2:]:
        print("  split:", s_)

# stages: second pass
print()
print("== stages (ms/frame summed over lines' average; most in one call)")
for line in open(sys.argv[1]):
    line = line.strip()
    if not line:
        continue
    spec, log = line.rsplit(" ", 1)
    tot, most, n = {}, {}, 0
    worst = (0, "")
    for l in open(log, errors="replace"):
        if "title memory by address held, ms per frame" in l:
            n += 1
            body = l.split("call):", 1)[1].strip()
            line_max = 0
            for part in body.split("; "):
                m = re.match(r"(.*) (\d+\.\d+) \((\d+\.\d+)\)$", part.strip())
                if not m:
                    continue
                name, a, b = m.group(1), float(m.group(2)), float(m.group(3))
                tot[name] = tot.get(name, 0) + a
                most[name] = max(most.get(name, 0), b)
                line_max = max(line_max, b)
            if line_max > worst[0]:
                worst = (line_max, body)
    if n:
        print(f"-- {spec}: {n} lines")
        for k in tot:
            print(f"   {k:40s} {tot[k]/n:7.2f} ms/frame   most in one call {most[k]:7.1f} ms")
        print("   line with the longest single stage:", worst[1][:600])

print()
print("== fine (per-frame averages over lines; the worst line by write-watch+committed ms)")
for line in open(sys.argv[1]):
    line = line.strip()
    if not line:
        continue
    spec, log = line.rsplit(" ", 1)
    rows = []
    for l in open(log, errors="replace"):
        if "pages asked whether the title's" in l:
            rows.append(nums(l.split("per frame:", 1)[1]))
    if rows:
        cols = list(zip(*rows))
        names = ["possible n", "committed ms", "watched ms", "bring q n", "bring q ms", "taken pages", "taken ms",
                 "arenas held n", "arenas held ms", "ahead n", "ahead ms"]
        print(f"-- {spec}: {len(rows)} lines")
        print("   avg: " + ", ".join(f"{n} {st.mean(c):.2f}" for n, c in zip(names, cols)))
        print("   max: " + ", ".join(f"{n} {max(c):.1f}" for n, c in zip(names, cols)))
