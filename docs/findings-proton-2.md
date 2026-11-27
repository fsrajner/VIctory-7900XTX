# Proton, second round: where the frame went after Wine's memory calls (2026-11-27)

One PC: Ryzen 7 7800X3D (8 cores, SMT off), 30 GB, Radeon RX 9070 XT 16 GB, CachyOS,
Proton Experimental (Wine 11, vkd3d-proton 3.2, ntsync), Mesa 26.3 RADV. Series X image,
`scripts/linux/port-linux.sh fsr4k` (RT, FSR 4 Quality 1440p to 4K), diagnostics builds,
branch `linux-belobug2`. Earlier round: `findings-proton.md`.

## How it was measured

- **In-run A/B: `VICTORY_AB=<s>,<switch>`** with `scripts/linux/ab-phases.py` (and
  `ab-sweep.sh`, one switch a run). Neighbouring phases see the same shot, so the
  median on/off ratio over 30 or so pairs settles a few percent. Use it for every switch
  `crate::ab::pick` reads.
- **Frame times across builds: `scripts/linux/ab2.sh`**, alternating A/B, 3-4 pairs, median. Each run is
  the same 40 s right after the loading window (`timed-summary.py`: 8 windows of 5 s).
  - The opening cutscene runs in real time, so a fixed *number* of frames (the older
    `ab.sh`) covers different shots in a fast and a slow run. Its spread was 108-244 ms
    for one setting; `ab2.sh` stays within about ±15 %.
  - For effects under 10 %, use the in-run A/B instead (`VICTORY_AB`, `crate::ab`).
- **CPU without `perf` or root: `scripts/linux/prof/`.** `perf_event_paranoid=2` still
  allows sampling your own processes.
  - A `perf_event_open` sampler per thread, run on both victory and the wineserver.
  - Per-thread user/sys time, plus thread state/wchan at 50 Hz.
  - Symbolizers for PE images (by exports), ELF and the PDB.
- **The frame's chain: `VICTORY_TIMELINE`** (20 frames in each window).
- **The card:** `gpu_busy_percent`, clocks and power from sysfs (`prof/gpurun.sh`), plus
  `VICTORY_RT_STAMPS=1`.

## What was found, in order of size

1. **The wineserver was the wall.** It used 85 % of a core, and 97 % of that went into
   `is_valid_view_addr` and `req_unmap_view`. The server walks the process's list of views,
   14,800 `memfd:wine-mapping` views here, for every map and unmap.
   - The title's main thread waited on server replies 23-50 % of the time
     (`anon_pipe_read`).
   - avatarmanz#440's `VICTORY_WINE_MAP` (pages shown by the host's `mmap`) takes the server
     out:
     - the server drops to 13 %;
     - the submitting thread's preparing drops by about 40 ms a frame;
     - **time to the world drops from 79-107 s to 42-44 s.**
2. **Port 1 never engaged under Wine** (commit `c6af342f`). Belobug's one-time
   section-view coherence probe (`port.rs` `place_for`) always fails under Wine, and it ran
   before #440's Wine paths (`open_at_home`).
   - With the probe skipped under Wine, the 185 MB constants region is used in place and
     the picture is unchanged (captures compared).
   - The per-frame flight wait on the constants heap, 45-135 ms, is gone.
3. **Overall, `c2` (the first Linux branch) against this branch** with `PORT_CONSTANTS=1`
   and `WIDE_THREADS=5`: 150 → 120 ms a frame (ab2, 3 pairs, every pair faster).
4. **What did not matter.** Measured with ab2:
   - `VICTORY_CARD_AWAKE=0`: none. Under Linux the card already stays at the `high` dpm
     level. Note that its spinning wave makes `gpu_busy_percent` read about 96 %; without
     it, the card is 64 % busy at about 91 W.
   - `VICTORY_LAND_THREADS=5`: none.
   - `VICTORY_SUBMIT_FRAMES=2`: inside the spread.
   - `VICTORY_PORT_RT=1`: 15 % *slower* (in-run A/B, `VICTORY_AB=4,VICTORY_PORT_RT`: on/off
     median ratio 1.150 over 31 neighbouring phases).
   - Raising the chain's threads with `renice` (`renice-victory.sh`, -8 / +8): slower,
     118 against 103 ms. Wine already maps the title's `SetThreadPriority` to nice values
     (-11 to +11 seen), and the runtime sets its own; leave them.
   - `VICTORY_WIDE_THREADS=5` (commit `d023afd2`): 0-4 %, inside the spread. It is kept as
     a switch.
   - ntsync: Proton Experimental already uses it.

## Where a frame goes now

**The title's thread spins on a fence.** The hottest title code (RVA `0x4fb0bda`) is a
`MONITORX`/`MWAITX` loop on a 64-bit value that reaches the expected count, with a yield in
between.
- The runtime writes that value only after the card is done *and* the landing has put every
  byte the card wrote into title memory (`Host::relay_land`, "title memory is complete
  before the title is told anything").
- So the chain of a frame is: card, then landing (about 25 ms; merging 14.5 ms on 2
  threads), then fence, then the title's CPU work, then preparing and the next submission.
- The CPU and the card do not overlap.

**The card.** `VICTORY_RT_STAMPS=1` in the city part of the opening scene (the stamps put
the dispatches in a row, so these are upper bounds):

| Dispatches | ms a frame |
|---|---|
| programs that walk the ray-tracing structures | 61-78 (one dispatch alone ~30) |
| the structure builder | 4-36 |
| all others | 30-35 |

The traversal programs are the title's `image_bvh_intersect_ray` turned into a walk in
software. That is the biggest single cost on the card.

**The hazard that keeps them in a row.** Every frame, one fill of upload memory waits for
every flight in the air (`waited for flights ... a fill reads a place the title was found
writing after sending`).
- The fills are small root constant buffers: `0xdaa60fe60+0xb0`, `0xe0568d200+0x120`,
  `0xdd8082b00+0x220`, `0xe05676d80+0xf0`.
- The title writes them with its CPU between sending and landing. On the console the card
  reads them when the draw runs (`card_steps.rs`, `mod late`).
- The runtime learns those pages and waits: about 100 ms a frame. Taking one away
  (port 1 for the constants heap, `PORT_RT` for the `0xb0` one) only moves the wait to the
  next.

## Next steps

1. **Read late-written root constant buffers on the card when the draw runs, not at
   submission.**
   - Use them in place, as port 1 does below 4 GiB.
   - Or copy them on the card from a host copy that a refresh step brings up to date just
     before the list. The refresh is after the title has written them, because the title
     writes them before it waits on the fence.
   - That takes the wait away for every learned page at once.
   - Correctness: skinned characters and the boat throw vertices off when these bytes are
     old (`mod late`). Check moving scenes over minutes, not single captures.
2. **The traversal programs on the card**, for example with ray queries where the title's
   BVH nodes can be mapped to the host's. This is a shader translator change.
3. **Scheduling.** `renice` lost (above). `sched_ext` (`scx_lavd`) is still to try; it needs
   root.
4. **Measure small switches with `VICTORY_AB`** in one run, not across runs.
