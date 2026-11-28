# Linux (Proton) launcher and benchmark tools

Snapshot of the tools used to run and measure the runtime under Proton Experimental
(vkd3d-proton 3.2, RADV). They expect the workspace layout they were written for:

    <workspace>/bench.sh, ab.sh, ab2.sh, *.py
    <workspace>/DexNomRuntime/port-linux.sh, linux.conf (written by setup-linux.sh), victory*.exe
    <workspace>/Game/game_scarlett_master.exe

- `port-linux.sh [fsr4k|ports|safe|noRT]`: runs `victory.exe run <exe> --execute` through umu-run.
  Defaults under Wine: native syscalls + PAGEMAP_SCAN (`VICTORY_LINUX_SYSCALLS/SCAN=1`),
  port 1 (`VICTORY_PORT_CONSTANTS=1`, needs c6af342f or later) and `VICTORY_WIDE_THREADS=5`.
- `bench.sh`: headless gamescope run from a save snapshot, presses A until the world shows.
- `ab2.sh <a> <b> [runs] [windows]`: alternating A/B on a fixed 40 s window after loading
  (time-based; the intro scene runs in real time, so frame-count A/Bs compare different content).

Measured 2026-11-27 (RX 9070 XT, 7800X3D, 4K FSR 4 Quality, RT on), ab2 3+3 median:
c2 build 150 ms/frame -> this branch with port 1 + 5 wide threads 120 ms/frame; loading 80-107 s -> 43 s.

2026-11-28: see `docs/LINUX-PERFORMANCE.md`. New here: `bg-run.sh` (one way to run every check),
`ab-phases.py`/`ab-sweep.sh` (in-run A/B), `prof/` (profiling without perf or root),
`userptr-shim/` (amdgpu userptr without ANONONLY), `hwbvh/` (Mesa + vkd3d-proton patches and
build script for the hardware ray-node test). `port-linux.sh` turns on GTT home, the GTT pool
(with a GTT limit of 20 GB or more) and hardware ray tracing (when built) by default.
