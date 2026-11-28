# Running on Linux

> **Faster setup (2026-11-28):** see [LINUX-PERFORMANCE.md](LINUX-PERFORMANCE.md) for the
> `linux-belobug2` branch under Proton: about 17 fps with ray tracing and FSR 4 to 4K on an RX 9070 XT
> (the card's heaps as the title's memory, hardware ray-node tests through a Mesa and vkd3d-proton
> built for it). This page describes an earlier setup.

The title runs on Linux through Wine with **vkd3d-proton** (D3D12 → Vulkan) and
**DXVK** (DXGI). There is no native Vulkan backend; the D3D12 layer is unchanged.

Tested on: CachyOS, Wine 11.22, RX 7700 XT (RADV, RDNA3), 32 GB RAM. The title
reaches the world and plays (a few fps; the layer is CPU-bound, the GPU sits at
~30 %).

## Requirements

- Wine 11.x
- vkd3d-proton **built from source** (see below — the 3.2.0 release has a
  dxil-spirv bug that leaves six compute pipelines stuck)
- DXVK (for `dxgi.dll`; `d3d11.dll` not used by this title)
- `d3dcompiler_47` (via winetricks)

## The vkd3d-proton dxil-spirv fix (important)

vkd3d-proton 3.2.0 ships a dxil-spirv that never finishes six of the title's
compute pipelines. Every frame then spends its whole 500 ms pipeline-wait
budget: `dropped … (6 being made)` in the frame line, and ~285 ms a frame
instead of ~130 ms. The fix landed upstream on 2026-11-24/25, after 3.2.0, so
build from `master`:

```bash
sudo pacman -S --needed meson mingw-w64-gcc vulkan-headers spirv-headers
git clone --recursive --depth 1 https://github.com/HansKristian-Work/vkd3d-proton.git
cd vkd3d-proton
meson setup --cross-file build-win64.txt build-win64
meson compile -C build-win64
x86_64-w64-mingw32-strip \
  build-win64/libs/d3d12core/d3d12core.dll \
  build-win64/libs/d3d12/d3d12.dll
```

Copy the two built DLLs into the prefix's `drive_c/windows/system32/`
(replacing the ones that came with the release). After this the frame line
shows `(0 being made)`.

## Prefix

```bash
WINEPREFIX="$HOME/.wine-victory" winetricks -q d3dcompiler_47
# DXVK: copy dxgi.dll into drive_c/windows/system32/
# vkd3d-proton: copy d3d12.dll + d3d12core.dll (built above) into system32/
```

Set the overrides so the native (built) DLLs win:

```bash
export WINEDLLOVERRIDES='d3d12=n,b;d3d12core=n,b;dxgi=n,b;d3dcompiler_47=n,b'
```

## Empty pipeline library: null blob

vkd3d-proton reads the blob pointer before the size, and refuses a non-null
pointer to zero bytes. The title opens an empty pipeline library at startup,
so the library is created with a null blob. This fork carries the fix in
`crates/victory-gpu/src/pipeline/library.rs` (`open`, the `make` closure).

## Run

A switch set that reaches the world and plays:

```bash
export VICTORY_TEXTURE_NO_WAIT=1 VICTORY_RELAY=2 VICTORY_WIDE_BACK=1
export VICTORY_CARD_REHASH_RUNS=1 VICTORY_JOIN_COPIES=1 VICTORY_INDIRECT_WINDOW=1
export VICTORY_RELAY_COPY=1 VICTORY_CARD_STEPS=2 VICTORY_INDIRECT_BATCH=2
export VICTORY_MAP_THREADS=1 VICTORY_CARD_AWAKE=1 VICTORY_SHOW_AFTER=1
export VICTORY_AMBIENT=0.8 VICTORY_THIN=1 VICTORY_JOIN_PARTS=8
export VICTORY_UPLOAD_AHEAD=1 VICTORY_PIPELINE_BOOK=1
export VICTORY_PORT_CBV=1 VICTORY_PORT_GUARD=1 VICTORY_PORT_JOURNAL=1
export VICTORY_RESIDENCY=1 VICTORY_FALLBACK_HEAPS=1 VICTORY_CARD_BUFFERS_MIN_KB=64

wine victory.exe run game_scarlett_master.exe --execute
```

The CPU ports (`PORT_CBV`, `PORT_GUARD`, `PORT_JOURNAL`) are off by default and
each move a slice of the prepare/replay work off the submitting thread; enable
them one at a time and keep the ones that help on your machine.

## Known issues

- **Series S (`--console series-s`) can hit a GPU device-removed**
  (`0x887A0005`). The title's FidelityFX FSR4 passes call
  `DeserializeComputePipelineStateX` (not implemented → `E_NOTIMPL`), fall back
  to recompiling, and the recompiled FSR4 shaders hang the GPU.
  `VICTORY_UPSCALER=6` uses the title's own upscaler instead and avoids FSR4.
- **Texture/model pop-in** with `VICTORY_RESIDENCY`/`VICTORY_LEVELS_ON_DEMAND`:
  the residency evicts aggressively to stay under the RAM budget, so streaming
  in is visible. Drop those two switches if you have RAM to spare.
- The shader cache and pipeline book are per build; a rebuilt binary starts cold
  (first run is slower while it re-translates).

## Input

With no gamepad, the keyboard is a pad while the window has focus:
W/A/S/D (left stick), arrows (D-pad), Enter (A), Backspace (B).
