#!/usr/bin/env bash
# Builds the two pieces VICTORY_HW_BVH needs under Proton (the card's ray-node test for the
# title's ray walkers), next to the game, without touching the system's:
#   - Mesa 26.3.1's RADV with the VICTORY.amd_bvh SPIR-V instructions -> <root>/mesa-victory
#     (used with VK_DRIVER_FILES=<root>/mesa-victory/share/vulkan/icd.d/radeon_icd.x86_64.json)
#   - vkd3d-proton (master) whose dxil-spirv lowers AGS IntersectBvhNode to them
#     -> d3d12.dll and d3d12core.dll in <root>/DexNomRuntime/hwbvh/, beside a copy of victory.exe
# Needs: git, meson, ninja, mingw-w64-gcc, glslang, widl, a C/C++ compiler, Mesa's build deps.
# Usage: scripts/linux/hwbvh/build.sh [root=~/Games/Leonidas]
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT=${1:-$HOME/Games/Leonidas}
SRC=$ROOT/src
mkdir -p "$SRC" "$ROOT/DexNomRuntime/hwbvh"
if [[ ! -d $SRC/mesa-26.3 ]]; then
    git clone --depth 1 --branch mesa-26.3.1 https://gitlab.freedesktop.org/mesa/mesa.git "$SRC/mesa-26.3"
    git -C "$SRC/mesa-26.3" apply "$HERE/mesa-26.3.1-victory-amd-bvh.patch"
fi
if [[ ! -d $SRC/mesa-26.3/build ]]; then
    meson setup "$SRC/mesa-26.3/build" "$SRC/mesa-26.3" --prefix="$ROOT/mesa-victory" --buildtype=release \
        -Dvulkan-drivers=amd -Dgallium-drivers= -Dplatforms=x11,wayland -Dopengl=false -Dgles1=disabled \
        -Dgles2=disabled -Degl=disabled -Dglx=disabled -Dgbm=disabled -Dllvm=disabled -Dvideo-codecs= \
        -Dvulkan-layers= -Dtools= -Dbuild-tests=false
fi
ninja -C "$SRC/mesa-26.3/build" install
if [[ ! -d $SRC/vkd3d-proton ]]; then
    git clone --recurse-submodules --shallow-submodules --depth 1 https://github.com/HansKristian-Work/vkd3d-proton.git "$SRC/vkd3d-proton"
    git -C "$SRC/vkd3d-proton/subprojects/dxil-spirv" apply "$HERE/dxil-spirv-ags-intersect-bvh-node.patch"
fi
if [[ ! -d $SRC/vkd3d-proton/build64 ]]; then
    (cd "$SRC/vkd3d-proton" && meson setup --cross-file build-win64.txt --buildtype release -Denable_tests=false build64)
fi
ninja -C "$SRC/vkd3d-proton/build64"
cp "$SRC/vkd3d-proton/build64/libs/d3d12/d3d12.dll" "$SRC/vkd3d-proton/build64/libs/d3d12core/d3d12core.dll" "$ROOT/DexNomRuntime/hwbvh/"
echo "Done. Copy a victory.exe built with this branch to $ROOT/DexNomRuntime/hwbvh/ and run with"
echo "  VICTORY_HW_BVH=1 VICTORY_HW_BVH_WINE=1 VK_DRIVER_FILES=$ROOT/mesa-victory/share/vulkan/icd.d/radeon_icd.x86_64.json"
