#!/usr/bin/env python3
"""archive-runs.py <name> <what was measured> <run.log>... [--note "conclusion"] [--skip 5] [--dir ~/Games/Leonidas/meresek]

Keeps a measurement for later: a directory <dir>/<date>-<name>/ with each run's log
(zstd), its per-second table, the slow-windows.py summary and a README.md with what was
measured (name the build and the switches there), each run's summary and the goal
figures (seconds over 40 ms a frame, the worst 5 %, the worst). A line goes into
<dir>/INDEX.md. Logs stay outside the repository (they name the title's memory).
"""
import argparse
import datetime
import json
import os
import re
import shutil
import subprocess
import sys

here = os.path.dirname(os.path.abspath(__file__))
ap = argparse.ArgumentParser()
ap.add_argument("name")
ap.add_argument("what")
ap.add_argument("logs", nargs="+")
ap.add_argument("--note", default="")
ap.add_argument("--skip", default="5")
ap.add_argument("--dir", default=os.path.expanduser("~/Games/Leonidas/meresek"))
a = ap.parse_args()

day = datetime.date.today().isoformat()
out = os.path.join(a.dir, f"{day}-{a.name}")
os.makedirs(out, exist_ok=True)
ANSI = re.compile(r"\x1b\[[0-9;]*m")
rows = []
for log in a.logs:
    base = os.path.basename(log)
    summary = subprocess.run([sys.executable, "-I", os.path.join(here, "slow-windows.py"), log, a.skip, "0.2",
                              os.path.join(out, base + ".json")], capture_output=True, text=True).stdout
    with open(os.path.join(out, base + ".summary.txt"), "w") as f:
        f.write(summary)
    if os.path.exists(log + ".seconds.tsv"):
        shutil.copy(log + ".seconds.tsv", out)
    subprocess.run(["zstd", "-q", "-f", "-19", log, "-o", os.path.join(out, base + ".zst")])
    exe, env = "?", []
    with open(log, errors="replace") as f:
        for i, line in enumerate(f):
            line = ANSI.sub("", line)
            m = re.search(r"VICTORY_EXE=(\S+)", line)
            if m:
                exe = m.group(1)
            env += re.findall(r"\b(VICTORY_[A-Z0-9_]+=\S+)", line)
            if i > 400:
                break
    g = {}
    try:
        g = json.load(open(os.path.join(out, base + ".json")))
    except (OSError, ValueError):
        pass
    head = summary.splitlines()[0] if summary else "(no summary)"
    rows.append((base, exe, sorted(set(env)), head, g))

with open(os.path.join(out, "README.md"), "a") as f:
    f.write(f"# {a.name} ({day})\n\n{a.what}\n\n")
    for base, exe, env, head, g in rows:
        f.write(f"## {base}\n- {head}\n")
        if g:
            f.write(f"- goal: {g.get('over_40')} of {g.get('seconds')} seconds over 40 ms/frame, "
                    f"worst 5% from {g.get('p95', 0):.1f} ms, worst {g.get('worst', 0):.1f} ms\n")
        f.write("\n")
    if a.note:
        f.write(f"## Conclusion\n{a.note}\n\n")
index = os.path.join(a.dir, "INDEX.md")
new = not os.path.exists(index)
with open(index, "a") as f:
    if new:
        f.write("# Measurements\n\n| date | name | what | runs | conclusion |\n|---|---|---|---|---|\n")
    f.write(f"| {day} | [{a.name}]({day}-{a.name}/README.md) | {a.what} | {len(rows)} | {a.note} |\n")
print(out)
