# VIctory on Linux: an RX 9070 XT under Proton

A fork of [VIctory](https://github.com/Marvisak/VIctory), a compatibility layer
that runs an Xbox Series title natively on a PC from files the user supplies. This
fork (`fsrajner/VIctory-7900XTX`) grew out of avatarmanz's VIctory-7900XTX and
Belobug's VIctory-Belobug-AMD. It is about one thing: **running the title on Linux
under Proton, with ray tracing on and FSR 4 to 4K, smoothly.**

**This repository contains no game files, code or assets.** You need your own
copy of the game. It is not affiliated with or endorsed by the game's developer
or publisher. Logs, captures and anything else derived from the game stay out of
the repository ([docs/asset-policy.md](docs/asset-policy.md)).

## The goal

The Series X image, ray tracing on, FSR 4 Quality from 1440p to 3840x2160, on one
Linux PC:

- Ryzen 7 7800X3D (8 cores, SMT off), 30 GB RAM
- Radeon RX 9070 XT 16 GB (RDNA 4)
- CachyOS (kernel 7.3), Mesa 26.3 RADV
- Proton Experimental (Wine 11, vkd3d-proton 3.2)

Status:

- **Done:** the picture is right, and loaded scenes hold 30 fps most of the time.
- **Now:** the **slowest** frames. The target is that no second of play drops
  below 25 fps (40 ms a frame). The average frame rate is not the measure.
- **Also now:** on some runs, textures stay at a low level of detail (smooth,
  "soap-like" skin).

## Where it stands (2026-12-02)

How it was measured:

- `bench.sh` and `abn.sh` (see "How it is measured" below) run the game from the
  same save each time.
- The A press on the start screen is automatic. Measuring stops **120 s after
  the first A press**.
- The world appears about 50 s after launch, 30 s after the press.
- The figures are per 5-second window of play. The first 5 s of the world are
  left out.

| Build (`DexNomRuntime/hwbvhNN`) | Runs | Median ms a frame | Windows over 40 ms | Worst 5 % from | Worst |
|---|---|---|---|---|---|
| hwbvh17 (launcher default) | 3 | 38 | 35 % | 58 ms | 66 ms |
| hwbvh20 (+ stuck-slot fix, per-thread descriptor runs) | 3 | 37 | 35 % | 54 ms | 85 ms |
| hwbvh22 (+ present pacing) | 3 | 36 | 35 % | 78 ms | 99 ms |
| hwbvh22 with `VICTORY_ALLOC=mimalloc` | 3 | 38 | 31 % | 60 ms | 103 ms |
| hwbvh23 (+ stale-copy look) | 7 | 37 | 34-36 % | 62-85 ms | 122 ms |
| hwbvh23 with `VICTORY_HELD_LEVELS=0` | 3 | 47 | 80 % | 61 ms | 74 ms |

What this means:

- The game runs at **about 27 fps on average**.
- About a third of the 5-second windows are still slower than 40 ms a frame.
  Those are scene changes and fast camera turns, where the title streams.
- Today's changes make no difference to speed beyond the noise.
- Copying whole textures to the card (`VICTORY_HELD_LEVELS=0`) is much slower:
  the card goes over its 14.8 GB memory budget.

How it got here, in ms a frame in the same opening scene (measured with the
older 40 s method, `ab2.sh`):

| Step | ms a frame |
|---|---|
| Start, 2026-11-26 | about 3,000 |
| The renderer patches | 300 |
| The Wine fixes | 145 |
| The card's heaps at the title's addresses | 95 |
| Hardware ray tracing | 58 |
| The work on constants and indirect records | 39-45 |

The steps, with the runs behind each, are in
[docs/LINUX-PERFORMANCE.md](docs/LINUX-PERFORMANCE.md).

### What a slow second is made of

The timelines of the slowest frames (`VICTORY_TIMELINE`, 2026-12-02) show four
parts:

- **The card itself:** about 13 ms of the critical path.
- **Binding descriptor tables on the list threads:** about 9 ms. Most of it was
  waiting for the global view-table lock. Since d50757ee1 the records are read
  without that lock.
- **The submitting thread's refreshes:** 11-18 ms a frame. About 93 % of them
  find nothing to copy. This is the next large item.
- **Threads that were woken but not yet running:** about 4 ms.

### Textures

How placed textures reach the card:

- They are copied only from the first level a view shows (`VICTORY_HELD_LEVELS`,
  on).
- When the title later views a larger level, the copy is replaced by one with
  more levels.
- The slots that show the texture are then made again, after the new copy's
  upload.

Two kinds of slot could miss that last step and keep a blurred texture:

- **A slot that still shows the older view of its texture.** It sat in the
  texture queue and was never served. Since 2b9cd52c9 a once-a-second check finds
  such slots and makes them due again (`VICTORY_STUCK_VIEWS`, on). It heals 0-170
  slots a run.
- **A slot that shows the title's view, but of a replaced copy or of a copy
  without that level.** Since 5785b4935 the same check counts these too and makes
  them again. In the bench runs it found none that lasted a second. There is only
  one view heap.

The soap-like skin that sometimes appears on the second run in a row is
therefore still open. The held-levels summary in the log (every 5 s) carries both
counts.

## Running it on Linux

You need:

- A Vulkan driver with mesh shaders
- Proton Experimental
- Microsoft's 64-bit `d3dcompiler_47.dll` (Wine's own cannot compile the
  runtime's shaders)
- Rust with the `x86_64-pc-windows-msvc` target and
  [cargo-xwin](https://github.com/rust-cross/cargo-xwin)
- Your own dump of the title
- For hardware ray tracing: the Mesa and vkd3d-proton built by
  `scripts/linux/hwbvh/`

```sh
git clone -b linux-parallel-lists https://github.com/fsrajner/VIctory-7900XTX
cd VIctory-7900XTX
cargo xwin build --locked --release -p victory --features diagnostics --bin victory --target x86_64-pc-windows-msvc
```

The launcher and the tools are in [scripts/linux/](scripts/linux/README.md). They
expect a workspace with `DexNomRuntime/` (the launcher, `victory.exe`, the logs)
next to the repository:

```sh
cd DexNomRuntime
./port-linux.sh fsr4k                                   # RT + FSR 4 Quality to 4K (the default preset)
VICTORY_EXE=$PWD/hwbvh23/victory.exe ./port-linux.sh    # another build
```

Every `VICTORY_*` variable set before the launcher reaches the runtime.

### Seeing the frame rate while it runs

- **The runtime's own panel:** `VICTORY_PANEL=1 ./port-linux.sh fsr4k`.
  - A box in the upper left corner shows FPS, a live frame-time graph, GPU, VRAM
    and RAM use, and per-core CPU bars. It is redrawn four times a second.
  - **F3** shows and hides it while the game window has the focus.
  - It is off by default.
- **MangoHud** (installed here) hooks the Vulkan side:
  `MANGOHUD=1 ./port-linux.sh fsr4k`. It counts what vkd3d-proton presents. It
  has not been tried with this launcher yet.

### Switches that matter on Linux

| Switch | Default | What it does |
|---|---|---|
| `VICTORY_HELD_LEVELS` | on | Copies placed textures from the first level viewed. `0` copies them whole, which is much slower and goes over the VRAM budget. |
| `VICTORY_STUCK_VIEWS` | on | The once-a-second check heals slots left on an older view or an old copy. `0` only counts them. |
| `VICTORY_PRESENT_PACE` | on | A thread of its own holds back a frame that is ready early, by at most 0.6 of the mean frame time. `0` presents frames as they come. |
| `VICTORY_DYNAMIC_CHUNK` | 256 | Each list thread takes dynamic descriptor slots in runs of this many. `0` turns it off. |
| `VICTORY_ALLOC=mimalloc` | off | Uses mimalloc as the process's allocator. |
| `VICTORY_TEXTURE_MAX` | 1024 px | The largest side of a placed texture's copy: 1024 px, then 512 px above 92 % and 256 px above 97 % of the VRAM budget. `0` sets no limit. |
| `VICTORY_PANEL` | off | The panel above. |

The Wine-specific switches (`VICTORY_WINE_MAP`, the GTT home and pool,
`VICTORY_HW_BVH_WINE`, `VICTORY_PORT_CBV`, ...) are described in
[docs/LINUX-PERFORMANCE.md](docs/LINUX-PERFORMANCE.md) and
[docs/linux-wine.md](docs/linux-wine.md).

## How it is measured

Nothing is judged by eye or from one run.

- **`bench.sh [N] [max_s]`** starts the game headless (gamescope) from a save
  snapshot and presses A on the start screen by itself. It stops at whichever
  comes first:
  - N frames
  - `max_s` seconds
  - `BENCH_AFTER_A` seconds after the first A press
- **`abn.sh [-r rounds] <variant> <variant> ...`** runs the variants in turn
  (1, 2, 3, 1, 2, 3, ...).
  - A variant is a build name, optionally with switches
    (`hwbvh22:VICTORY_ALLOC=mimalloc`).
  - Each run stops 120 s after the A press (`AB_AFTER_A`; `0` turns this off).
  - It prints the median ms a frame and the goal figures for each variant.
- **`slow-windows.py <log>`** makes one row per window from every figure the
  runtime logs, and compares the slowest windows with the fastest. It prints the
  goal line: windows over 40 ms, where the worst 5 % start, and the worst.
- **`archive-runs.py`** keeps every measurement outside the repository
  (`meresek/`, with an index): its logs, tables and conclusion.
- The machine runs nothing else during a measurement.

## What is different from upstream

- **List calls are written down on the title's threads and translated by ours**
  (`VICTORY_THIN`, 4 threads under Wine). Descriptor tables are bound without the
  global view lock.
- **The card's heaps are the title's memory** (GTT home and pool). Constants are
  not copied, and the kernel does not walk the pages on every submission.
- **Hardware ray tracing for the title's ray walkers**, through a patched Mesa
  and vkd3d-proton. Ray tracing went from most of the card's time to about 1 ms.
- **Wine fixes:**
  - the wineserver's list of views
  - native syscalls and `PAGEMAP_SCAN` instead of the write watch
  - holes in the address space
- **Textures:** held levels, uploads on a copy queue of their own, and the
  stuck-slot and stale-copy healing above.
- The 7900 XTX fork's renderer patches (`VICTORY_PORT_*`) and its Windows
  launcher are still here. The Windows notes are in
  [docs/README-fxceless.md](docs/README-fxceless.md) and in this file's history.

## Credits

This is a tree of other people's work with more on top. The history is kept, and
commits taken from elsewhere name the commit and its author.

- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its
  contributors: the loader, the runtime services, the Direct3D 12 back end and
  the shader recompiler.
- **[fxceless/victory-fork](https://github.com/fxceless/victory-fork)**: the fork
  this one started from, and the people whose pull requests it carries.
- **[DexNom/VIctory](https://github.com/DexNom/VIctory)**: ray tracing fixes,
  cube gradients, sparse textures.
- **[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)**:
  the ambient light idea, pipeline workers, and work by romainhedouin.
- **[FQY55kai/ZJOU-VICTORY](https://github.com/FQY55kai/ZJOU-VICTORY)**.
- **[myokex/victory-amd](https://github.com/myokex/victory-amd)**: the guard over
  every view of a page (with Spexivus, joroyt and tightfall), and Joshua Odom's
  reads into title memory.
- **Geckomacabre** and **cxy0072019-sketch**: the texture read-back.
- **[XCL](https://github.com/ivall/xcl)** (GPL-2.0-only) was read for how the same
  title behaves under another layer; no code of it is here.
- **[SandBar-developer/VIctory-SandBar](https://github.com/SandBar-developer/VIctory-SandBar)**:
  dynamic descriptor slots taken in per-thread runs, and the present pacing thread.
- **[Jayopur/VIctory-LITE-IRON](https://github.com/Jayopur/VIctory-LITE-IRON)**: the
  opt-in mimalloc allocator.
- **[Darner](https://codefloe.com/TrustNo1/Darner)** and **[xcl-dev/xcl](https://github.com/xcl-dev/xcl)**
  were read for ideas only. No code from them is here.
- This fork's changes were made with [Claude Code](https://claude.com/claude-code).

## License

GPL-3.0-or-later, as VIctory. See [LICENSE](LICENSE); the one file that is not
covered is named in [docs/asset-policy.md](docs/asset-policy.md).

### Host-list reuse during thin replay

Materializing a thin replay takes an already completed and reset host list
from the existing idle pool before allocating a new one. This preserves its
command allocators and private indirect budget. `VICTORY_LIST_CREATE_POOL=0`
keeps the previous constructor behavior for comparison; the existing
`VICTORY_LIST_POOL=0` still disables recycling. Pool limits and completion
requirements are unchanged.
