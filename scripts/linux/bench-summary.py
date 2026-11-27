#!/usr/bin/env python3
"""Mérőjelenet-összesítő egy run-naplóhoz.

A világ első "nehéz" ablakától (legalább MIN_DRAWS draw/frame) kezdve összeadja a
játékmenet-frame-eket az 5 s-os FPS-sorokból; az első SKIP frame bemelegítés (betöltési
átmenet), az utána következő N frame-re kiszámolja az átlagos frame-időt és a bontását
(súlyozva a frame-ek számával).

Használat: bench-summary.py <run.log> [N=10] [--count | --last]
  --count: a bemelegítés után mért frame-ek száma
  --last:  "<ablakok száma> <fps> <draw/frame>" a legutóbbi 5 s-os ablakról (a bench.sh gombnyomásához)
"""
import re
import sys
from datetime import datetime

MIN_DRAWS = 500
SKIP = 8.0
ANSI = re.compile(r"\x1b\[[0-9;]*m")
FPS = re.compile(
    r"^(\S+)Z\s+INFO victory_gpu::host: ([0-9.]+) fps, ([0-9.]+) ms/frame \(([0-9.]+) preparing: "
    r"copies ([0-9.]+) ms [0-9.]+ MB, textures ([0-9.]+) ms [0-9.]+ MB; ([0-9.]+) on the GPU; "
    r"([0-9.]+) copying back [0-9.]+ MB\), ([0-9]+) draws/frame.*?heap buffers [0-9.]+ passes ([0-9.]+) ms"
)
GUARD = re.compile(r"guard path per frame: [0-9]+ guards ([0-9.]+) ms")
UNCOMMITTED = re.compile(r"uncommitted queries ([0-9.]+) ms")
FIELDS = ["ms/frame", "előkészítés", "másolás", "textúrák", "GPU", "visszaírás", "heap-passz", "guard", "uncommitted"]


def windows(path):
    last = None
    guard = uncommitted = 0.0
    for line in open(path, encoding="utf-8", errors="replace"):
        line = ANSI.sub("", line)
        if m := GUARD.search(line):
            guard = float(m.group(1))
            u = UNCOMMITTED.search(line)
            uncommitted = float(u.group(1)) if u else 0.0
            continue
        m = FPS.search(line)
        if not m:
            continue
        t = datetime.fromisoformat(m.group(1))
        fps = float(m.group(2))
        dt = (t - last).total_seconds() if last else 5.0
        last = t
        vals = [float(m.group(i)) for i in (3, 4, 5, 6, 7, 8)] + [float(m.group(10)), guard, uncommitted]
        yield fps * dt, int(m.group(9)), vals
        guard = uncommitted = 0.0


def summary(path, n):
    """(frames counted after the warm-up, frames seen since the heavy start, averages)."""
    frames = seen = 0.0
    sums = [0.0] * len(FIELDS)
    started = False
    for count, draws, vals in windows(path):
        if not started:
            if draws < MIN_DRAWS:
                continue
            started = True
        warm = max(0.0, min(count, SKIP - seen))
        seen += count
        take = min(count - warm, n - frames)
        if take <= 0:
            if frames >= n:
                break
            continue
        frames += take
        for i, v in enumerate(vals):
            sums[i] += v * take
    return frames, seen, [s / frames if frames else 0.0 for s in sums]


def last_window(path):
    count, fps, draws = 0, 0.0, 0
    for line in open(path, encoding="utf-8", errors="replace"):
        if "fps," not in line:
            continue
        if m := FPS.search(ANSI.sub("", line)):
            count, fps, draws = count + 1, float(m.group(2)), int(m.group(9))
    return count, fps, draws


def main():
    path = sys.argv[1]
    if "--last" in sys.argv:
        print(*last_window(path))
        return
    n = float(sys.argv[2]) if len(sys.argv) > 2 and not sys.argv[2].startswith("--") else 10.0
    frames, seen, avg = summary(path, n)
    if "--count" in sys.argv:
        print(f"{frames:.1f}")
        return
    if frames == 0:
        print("Nem jutott el a játékmenetig (nincs legalább 500 draw-os frame).")
        return
    print(f"Mérőjelenet: {frames:.1f} játékmenet-frame (cél: {n:.0f}) az első {SKIP:.0f} bemelegítő frame után")
    print(f"  átlag frame-idő: {avg[0]:.0f} ms  ({1000 / avg[0]:.2f} FPS)" if avg[0] else "")
    for name, v in zip(FIELDS[1:], avg[1:]):
        print(f"  {name:<13} {v:8.0f} ms/frame")


if __name__ == "__main__":
    main()
