#!/usr/bin/env python3
"""Idő alapú mérőszám egy run-naplóhoz: az első >=500 draw-os 5 s-os ablakot (a betöltés vége)
kihagyja, utána K ablak (alap 8 = 40 s) frame-jeit és idejét összeadja -> ms/frame.
Az átvezető jelenet valós időben halad, így minden futás ugyanazt a tartalmat méri.
Használat: timed-summary.py <run.log> [K=8] [SKIP=1]   (SKIP: kihagyott ablakok a betöltés végétől)   Kimenet: "<ms/frame> <frame-ek> <s> <ablakok>"."""
import re, sys
from datetime import datetime
ANSI = re.compile(r"\x1b\[[0-9;]*m")
FPS = re.compile(r"^(\S+)Z\s+INFO victory_gpu::host: ([0-9.]+) fps, ([0-9.]+) ms/frame .*?, ([0-9]+) draws/frame")
K = int(sys.argv[2]) if len(sys.argv) > 2 else 8
SKIP = int(sys.argv[3]) if len(sys.argv) > 3 else 1
last = None; started = False; skipped = 0; frames = secs = 0.0; n = 0
for line in open(sys.argv[1], encoding="utf-8", errors="replace"):
    m = FPS.search(ANSI.sub("", line))
    if not m: continue
    t = datetime.fromisoformat(m.group(1)); dt = (t - last).total_seconds() if last else 5.0; last = t
    fps, draws = float(m.group(2)), int(m.group(4))
    if not started:
        if draws < 500: continue
        started = True
    if skipped < SKIP:
        skipped += 1; continue        # the loading transition (and what the caller skips)
    frames += fps * dt; secs += dt; n += 1
    if n >= K: break
print(f"{1000*secs/frames if frames else 0:.0f} {frames:.0f} {secs:.0f} {n}")
