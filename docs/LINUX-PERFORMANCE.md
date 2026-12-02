# Fast on Linux: what this branch does under Proton, and how to run it

Branch `linux-belobug2`. On one PC the title went from **0.3 fps to about 26 fps in five
days**, with ray tracing on and FSR 4 Quality to 4K. The two biggest steps are possible
only on Linux: the card's own heaps mapped at the title's addresses, and the card's
ray-tracing hardware reached through a Mesa and a vkd3d-proton built for it.

Tested on one PC only: Ryzen 7 7800X3D (8 cores, SMT off), 30 GB RAM, Radeon RX 9070 XT
16 GB (RDNA 4), CachyOS (kernel 7.3), Mesa 26.3.1 RADV, Proton Experimental. The image is
the Series X one, `port-linux.sh fsr4k`: the title's ray tracing on, FSR 4 Quality
1440p to 4K.

## Results

All figures are ms a frame, measured with `scripts/linux/ab2.sh`: the same 40 s of the
opening scene after loading, median of 3-8 alternating pairs.

| Step | ms a frame | Notes |
|---|---|---|
| Start, 2026-11-26 evening | ~3,000 | 0.3 fps |
| The fork's renderer patches (`linux-belobug`) | ~300 | |
| Wine fixes: holes, native syscalls, `PAGEMAP_SCAN` | ~145 | see `findings-proton-2.md` |
| avatarmanz#440 `VICTORY_WINE_MAP` + port 1 under Wine | 150 → 120 | time to the world 80-107 s → 43 s |
| GTT home: the 32-bit graphics memory is the card's heap | 119 → 110 | the kernel's per-submission page walk gone |
| GTT pool: all physical pages are the card's heaps | 104.5 → 95.5 | 8 pairs |
| **Hardware ray-node test for the title's ray walkers** | **95 → 58** | walkers 60-80 ms → ~1 ms of card time |
| No copy-back of write-combined memory (`VICTORY_WC_NO_BACK`) | 56 → 50 | landed bytes 59 → 4.5 MB a frame; from fcompanies/victory-linux-rdna4 |
| 2 GB of windows in the card's memory, 4 list threads | 49 → 46 | `VICTORY_WINDOWS_BAR_MB=2048`, `VICTORY_THIN_THREADS=4`; from the same fork |
| The builder's size copies behind their list (`VICTORY_BVH_SIZE_COPY`) | 48 → 46 | a correctness fix from the MJ26 fork (VIctory-NVIDIA 1788f11) |
| **Constant buffers read where the title wrote them** (`VICTORY_PORT_CBV` + `VICTORY_LINUX_GTT_PRIVATE`) | **46 → 43** (all of today's defaults: 47 → 45) | the submitting thread's waits for the card 16.6 → 3 ms a frame |
| **In-place indirect records clamped once per run between the title's waits** (`VICTORY_PORT_CONSTANTS_ORDER_BATCH=sync`) | **51 → 39** | 3,600 clamps a frame, each between two full waits on the card, become ~185 batches |

At 43-45 ms a frame (about 23 fps) the CPU's preparing is still the largest part, but it
no longer waits on the card for constants (see below); what is left there is mostly finding
out what the title changed (about 10 ms of refreshes that copy nothing, 2-5 ms asking the
write watch), not moving bytes (0.5 MB a frame goes up). Before the hardware ray-node test,
ray tracing alone was most of the card's time.

Measured and not kept, on top of all this (ab2, 3 pairs each): a release build without
diagnostics (57 against 56 ms), `VICTORY_STORE_BESIDE` with `VICTORY_COPY_BESIDE` (50 against
51 ms), `VICTORY_LINUX_GTT_PRIVATE` (56 against 57 ms).

## What you need

- Linux, an AMD RDNA 2 or newer card (tested on RDNA 4 only), Mesa's RADV.
- Proton Experimental and `umu-run`. The launcher's setup is `setup-linux.sh` in the
  workspace this came from.
- **A larger GTT limit**, needed for the GTT pool, which is on by default if the limit
  allows it. These kernel parameters raise it to 24 GiB:

  ```
  amdgpu.gttsize=24576 ttm.pages_limit=6291456
  ```

  On Limine (CachyOS), add them to `KERNEL_CMDLINE[default]` in `/etc/default/limine`, run
  `sudo limine-update`, and reboot. `/sys/class/drm/card*/device/mem_info_gtt_total`
  then reads 24 GiB. The launcher turns the pool on only from 20 GB up; below that, the
  pool's heaps would exhaust TTM's limit and submissions would fail.
- **For hardware ray tracing**: `meson`, `ninja`, `mingw-w64-gcc`, `glslang`, `widl`, and
  Mesa's build dependencies.

## Building and running

1. **The runtime:** `cargo xwin build --locked --release -p victory --features diagnostics
   --bin victory --target x86_64-pc-windows-msvc`. Copy `victory.exe` to
   `DexNomRuntime/victory.exe`.
2. **Hardware ray tracing:** run `scripts/linux/hwbvh/build.sh`.
   - It builds Mesa 26.3.1's RADV with the patch in that folder into `<root>/mesa-victory`.
   - It builds vkd3d-proton (master) with the dxil-spirv patch into
     `DexNomRuntime/hwbvh/`.
   - Nothing of the system's is replaced.
   - Copy the same `victory.exe` to `DexNomRuntime/hwbvh/victory.exe`.
3. **Run** `DexNomRuntime/port-linux.sh fsr4k`. Defaults under Wine:
   - native syscalls and `PAGEMAP_SCAN`;
   - port 1;
   - `VICTORY_WIDE_THREADS=5`;
   - GTT home;
   - GTT pool and port buffers (with the larger GTT limit);
   - hardware ray tracing (when `hwbvh/` and `mesa-victory` are there).

   Each can be turned off with its variable set to 0: `VICTORY_HW_BVH=0`,
   `VICTORY_LINUX_GTT_POOL=0`, `VICTORY_LINUX_GTT_HOME=0`, and so on.

## What each piece does

### The wineserver's list of views (avatarmanz#440, `VICTORY_WINE_MAP`)

The title maps its 64 KiB physical pages a few thousand times a second. Wine's server
walks the process's whole list of views for every map and unmap (`is_valid_view_addr`,
`req_unmap_view`; Wine bug 60868). With 15,000 views, that took 97 % of a server that ran
at 85 % of a core, and the title's main thread waited on it 23-50 % of the time.
`VICTORY_WINE_MAP` maps the pages with the host's `mmap` instead, so the server drops to
13 %.

Other Linux forks build a wineserver that keeps the views in a tree; both work.

### Port 1 under Wine (`c6af342f`)

A one-time probe of the section-view coherence in `port.rs` always failed under Wine. It
ran before #440's Wine paths, so port 1 (`VICTORY_PORT_CONSTANTS`) never engaged. Under
Wine it is skipped now.

### The card's heaps as the title's memory (`VICTORY_LINUX_GTT_HOME`, `_POOL`, `_PRIVATE`)

vkd3d-proton opens a heap on memory by importing it as amdgpu userptr. That has two
problems:

1. libdrm always asks for `AMDGPU_GEM_USERPTR_ANONONLY`, so Wine's memfd sections are
   refused and vkd3d silently gives the heap memory of its own. `scripts/linux/userptr-shim`
   shows the import itself works without that flag.
2. Worse, the kernel walks every page of a userptr buffer again at every submission that
   lists it: 0.9 ms for 185 MB, some 30 times a frame. `vkd3d_queue` spent 26 % of a core
   in the kernel.

So it goes the other way round:

- The runtime makes a heap of the card's in system memory (`CUSTOM`, `WRITE_BACK`, `L0`)
  and maps it for the CPU.
- It finds that mapping's place in the graphics driver's file (`/proc/<pid>/maps`) and
  the descriptor of that file (`fdinfo`), and maps the same place again at the title's
  address (`MAP_SHARED|MAP_FIXED`).
- The title and the card then use one memory, as on the console, and nothing is walked.

Three steps use this:

- **Home** (on by default): the 185 MB of 32-bit graphics memory port 1 uses.
- **Pool** (on by default with the larger GTT limit):
  - every section of physical pages is made of 1 GiB heaps;
  - the title's 64 KiB views are pieces of them. The driver maps a buffer only from its
    first byte, so the whole heap is mapped and the piece moved with `mremap`;
  - port 1 places buffers in them (`Region::base`), and buffers over scattered pages get
    reserved buffers whose tiles map the pages (`UpdateTileMappings`).
- **Private** (`VICTORY_LINUX_GTT_PRIVATE=1`, on with the larger GTT limit): the title's private GPU memory
  (`XMemVirtualAlloc` with the GPU read-write bit) too.
  - 3,784 more buffers are in place, big ones included: a copy of such memory in the
    card's memory would have nothing to watch it by and would be copied whole.
  - Alone it measured even (56 against 57 ms); with renderer port 5 it is what lets the
    card read the title's constants in place (below), so it is on by default.

### Constants read where the title wrote them (`VICTORY_PORT_CBV`, `VICTORY_LINUX_GTT_PRIVATE`)

`VICTORY_PREDICT_STATS=1` (diagnostics builds) measured the CPU's fills of constant
buffers at the opening: about 10,500 a frame (6 MB), 83 % read again at the same place in
the same frame, 91 % with the same bytes as the time before, 75-80 % back at the same place
one frame later: constants that stand still, not a moving ring. The 16 ms a frame the
submitting thread waited for the card came from three small blocks (0x120, 0x220 and 0xb0
bytes): the card writes them, and the title's CPU writes them again after sending, which a
console allows because its card reads memory when it gets there.

With `VICTORY_LINUX_GTT_PRIVATE=1` the title's private GPU memory is the card's heaps too,
and those blocks are title buffers in place: the card writes title memory itself. Renderer
port 5 (`VICTORY_PORT_CBV=1`, already in the runtime) then has shaders read constant
buffers as raw bytes (16-byte aligned, so the 256-byte rule of constant buffer views does
not matter) where the title has them. The card reads them in order when it runs, as on the
console: no copy and no wait. The waits went from 16.6 to about 3 ms a frame, the fills
and copies from 4 to 0.5 ms; ab2 46 → 43 ms. The picture is clean.

Both are on by default with the larger GTT limit. The first run translates the shaders
again (the switch is part of the shader cache's key).

### Indirect records clamped per run (`VICTORY_PORT_CONSTANTS_ORDER_BATCH=sync`)

`VICTORY_GPU_STAMPS=1` (stamps around draws too) and `VICTORY_CARD_SPANS=1` showed the card
working 38-44 ms a frame on our submissions, but only ~15 ms of it in draws and dispatches.
Most of the rest was some 8,100 full waits on the card a frame: renderer port 1 clamps each
of ~3,600 indirect executions whose records lie in title memory in place right before it,
between two waits for every earlier shader write.

A record the card writes can only be relied on by the title after a wait for the work that
writes it, on the console too, which it records as a barrier. So `=sync` keeps a run of
such executions in one batch across draws and dispatches and ends it only at the title's
waits (barriers, pipeline syncs), copies, clears, resolves and value writes or waits. The
earlier try that kept batches across draws also kept them across barriers, and palms came
and went in a cutscene. ~185 batches a frame; ab2 51 → 39 ms (with the order off entirely
46 → 39), picture clean. The boat cutscene where palms once flickered has not been checked.

Taken from other forks on 2 December: fcompanies' `VICTORY_THIN_BAKE` (decoration bakes
translated in order, against coloured noise on clothes and faces; on by default, ab2 41 against
42 ms, picture clean) and MJ26's `VICTORY_BVH_KEEP_REPLACED` (off: 39 against 42 ms here, where
the ray walk is hardware and ~1 ms).

Measured and not kept the same day: six list threads (no gain), windows above 4 GiB in
place (`VICTORY_PORT_WINDOWS=1`, worse: 46 → 54 ms).

### Hardware ray tracing (`VICTORY_HW_BVH_WINE`, `scripts/linux/hwbvh`)

The title's ray tracing is console code that walks the structures with
`image_bvh_intersect_ray`. The translator emulated that in software, and the walkers took
60-80 ms of the card's time a frame. The runtime already had a path to AMD's
`IntersectBvhNode` intrinsic through AMD's D3D12 driver extension, which Proton has no
driver for. On Linux the whole chain can be built:

- **dxil-spirv** (in vkd3d-proton): AGS `IntersectBvhNode`, in the encoding the runtime
  uses (14 inputs in phase 0, 4 outputs in phase 1), becomes the extended instruction
  `VICTORY.amd_bvh` 1.
- **Mesa** (`vtn_amd.c`): that instruction becomes `nir_bvh64_intersect_ray_amd`, and ACO
  emits `image_bvh64_intersect_ray`.
  - The descriptor covers all memory from 0, with box sort and barycentrics.
  - The GFX11+ pointer flags stay off: the console's nodes and pointers are RDNA 2's.
  - RADV's own `RADV_DEBUG=bvh4` shows that RDNA 4 still runs BVH4 nodes.
- **The runtime:** `VICTORY_HW_BVH_WINE=1` takes the intrinsic as there under Wine.

Result: the walkers dropped from 60-80 ms to about 1 ms, and frames from 95 to 58 ms. The
picture is clean, without the "no hit" artifacts of running without ray tracing.

**One open point:** RDNA 2 and RDNA 4 BVH4 nodes may differ in fine details. Reports of
odd shadows or reflections are welcome.

### Also fxceless's ray walker loads (`VICTORY_MEMORY_NEAR`, from f299fba1)

Kept, but no clear gain on RDNA 4.

## How it was measured (to repeat or to go further)

- **`scripts/linux/bg-run.sh`:** every check runs through `bench.sh` (headless gamescope,
  the start screen's A pressed by itself), 120 s, with an optional command run in the
  world against the game's process.
- **`scripts/linux/ab2.sh`:** time-based A/B; the opening scene runs in real time, so
  fixed frame counts compare different shots.
- **`scripts/linux/ab-phases.py` with `VICTORY_AB`:** an in-run A/B for switches the
  runtime can change while running.
- **`scripts/linux/prof/`:** profiling without `perf` or root (`perf_event_paranoid=2`
  allows sampling your own processes): a `perf_event_open` sampler, PE/ELF symbolizers,
  per-thread CPU time, off-CPU states, GPU telemetry.
- **The runtime's own tools:**
  - `VICTORY_TIMELINE`: the frame's critical chain;
  - `VICTORY_RT_STAMPS=1`: the card's time by dispatch kind;
  - `VICTORY_CAPTURE` with `VICTORY_CAPTURE_WORLD=1`: pictures.

The measurement notes, with what did not help, are in `findings-proton-2.md`.

## Known limits

- `noRT` gives many artifacts: the title's ray queries answer "no hit".
- Only measured on one RDNA 4 card. RDNA 2 and RDNA 3 should run the same paths, but
  have not been tried.

## Thanks

- The VIctory runtime: Marvisak and DexNom.
- The renderer ports: avatarmanz's VIctory-7900XTX and Belobug's AMD fork.
- The Linux/Wine work: borntofrag34 (#440).
- The ray walker work: fxceless.
- The Linux forks whose notes pointed the way: BrayanOfficiel, kroeeee, bordersky, kcdev1.
