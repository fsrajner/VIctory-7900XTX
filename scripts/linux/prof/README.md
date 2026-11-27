# Linux profiling without perf or root

Tools used for the Proton measurements of 2026-11-27 (CachyOS, `perf_event_paranoid=2`, no
`perf`, no sudo). `perf_event_paranoid=2` still allows user-space sampling of your own
processes, which is all these need.

- `sampler.c` — samples every thread of a pid with `perf_event_open` (task clock, user only,
  fixed period); prints `tid ip`. Build: `clang -O2 -o sampler sampler.c`.
  Ring buffers are 8 pages: larger ones run out of `RLIMIT_MEMLOCK` past ~50 threads.
- `profile-run.sh <tag> <preset> <exe-name> <seconds> [ENV=V ...]` — runs `bench.sh`, and
  15 s after the world shows samples victory and the wineserver, snapshots per-thread
  user/sys time (`statsnap.sh`, `statdiff.py`) and thread states/wchan (`offcpu.py`).
- `analyze.py` (victory.exe by its PDB), `pesym.py` (PE images by their exports, e.g. the
  title image, `vcruntime140`, Wine's PE DLLs), `unixsym.py` (ELF: libc, `ntdll.so`,
  `wineserver`; `/run/host/` paths of pressure-vessel mapped back to `/`).
- `gpurun.sh` — `gpu_busy_percent`, clock and power at 20 Hz while the world runs. Note
  `VICTORY_CARD_AWAKE=1` keeps a compute wave spinning, so busy reads ~96 % with it.

What they found is summarized in `docs/linux-wine.md` / the commit messages of this branch.
