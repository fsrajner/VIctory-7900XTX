#!/usr/bin/env python3
"""prof-slow.py <samples.txt> <run.log> <maps.txt> <victory.exe> [threads.txt] [share=0.2] [top=25]

Where the time goes in the seconds where the frame rate drops. `samples.txt` comes from
`sampler` run with SAMPLER_TIME=1 ("tid ip second"); `run.log` is the run's log, read by
../slow-windows.py into one row per second (written beside it as <log>.seconds.tsv). The
samples of the slowest `share` of the seconds and of the fastest are symbolized apart
(analyze.py) and compared function by function, per group of threads (by name in
threads.txt: victory-list-*, victory-submit, title-main, ...), in samples a second.
"""
import calendar
import collections
import os
import subprocess
import sys
import tempfile
import time

here = os.path.dirname(os.path.abspath(__file__))
samples, log, maps, exe = sys.argv[1:5]
threads = sys.argv[5] if len(sys.argv) > 5 else None
share = float(sys.argv[6]) if len(sys.argv) > 6 else 0.2
top = int(sys.argv[7]) if len(sys.argv) > 7 else 25

subprocess.run([sys.executable, "-I", os.path.join(os.path.dirname(here), "slow-windows.py"), log, "5", str(share)],
               capture_output=True, text=True)
rows = []
with open(log + ".seconds.tsv") as f:
    head = f.readline().rstrip("\n").split("\t")
    at = head.index("ms_frame")
    for line in f:
        p = line.rstrip("\n").split("\t")
        if p[at]:
            rows.append((calendar.timegm(time.strptime(p[0], "%Y-%m-%dT%H:%M:%S")), float(p[at])))
by_time = {}
for tid, ip, sec in (ln.split() for ln in open(samples) if ln.count(" ") == 2):
    by_time.setdefault(int(sec), []).append((tid, ip))
rows = [r for r in rows if r[0] in by_time]
if len(rows) < 10:
    sys.exit(f"only {len(rows)} seconds with samples")
rows.sort(key=lambda r: r[1])
n = max(2, int(len(rows) * share))
parts = {"fast": rows[:n], "slow": rows[-n:]}
names = {}
if threads:
    for ln in open(threads):
        p = ln.split(None, 1)
        if len(p) == 2:
            names[p[0]] = p[1].strip()


def group(tid):
    name = names.get(tid, "?")
    for prefix in ("victory-list", "victory-wide", "victory-submit", "victory-relay", "title-main"):
        if name.startswith(prefix):
            return prefix
    return "other"


def functions(lines):
    """Self samples by function (analyze.py's victory.exe table and module table)."""
    with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False) as t:
        t.write("".join(f"{tid} {ip}\n" for tid, ip in lines))
    out = subprocess.run([sys.executable, "-I", os.path.join(here, "analyze.py"), t.name, maps, exe, "400"],
                         capture_output=True, text=True).stdout
    os.unlink(t.name)
    counts, total, section = {}, len(lines), None
    for ln in out.splitlines():
        if ln.startswith("== "):
            section = ln
            continue
        p = ln.strip().split(None, 1)
        if len(p) == 2 and p[0].endswith("%") and section and ("functions" in section or "modules" in section):
            key = p[1] if "functions" in section else "[module] " + p[1]
            counts[key] = float(p[0][:-1]) * total / 100.0
    return counts


print(f"{len(rows)} seconds with samples; fastest {n}: {sum(r[1] for r in parts['fast']) / n:.1f} ms/frame, "
      f"slowest {n}: {sum(r[1] for r in parts['slow']) / n:.1f} ms/frame")
for g in ("victory-list", "victory-submit", "title-main", "victory-wide", "victory-relay", "other"):
    per = {}
    for part, secs in parts.items():
        lines = [x for s, _ in secs for x in by_time[s] if group(x[0]) == g]
        per[part] = (functions(lines) if lines else {}, len(lines) / len(secs))
    (fast, fn), (slow, sn) = per["fast"], per["slow"]
    if fn == 0 and sn == 0:
        continue
    print(f"\n== {g}: {fn:.0f} samples a second fast, {sn:.0f} slow ({sn - fn:+.0f})")
    keys = set(fast) | set(slow)
    grew = sorted(keys, key=lambda k: slow.get(k, 0) / len(parts["slow"]) - fast.get(k, 0) / len(parts["fast"]), reverse=True)
    for k in grew[:top]:
        a, b = fast.get(k, 0) / len(parts["fast"]), slow.get(k, 0) / len(parts["slow"])
        print(f"  {a:7.1f} {b:7.1f} {b - a:+7.1f}  {k[:110]}")
