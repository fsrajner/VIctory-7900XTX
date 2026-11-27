#!/usr/bin/env bash
# gpurun.sh <tag> <preset> <exe-name> [ENV=V ...]: bench N=150; 15 s after the world, 20 s of GPU telemetry at 20 Hz.
set -uo pipefail
P="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"; ROOT=${LEONIDAS_ROOT:-/home/ferencs/Games/Leonidas} RT=$ROOT/DexNomRuntime
tag=$1 preset=$2 name=$3; shift 3; out=$P/$tag; mkdir -p "$out"
for e in "$@"; do export "$e"; done
export VICTORY_EXE=$RT/$name.exe BENCH_TITLE_DIR=$RT/data-port/7952987A BENCH_SNAP=$RT/bench-state-port
BENCH_LAUNCHER="port-linux.sh $preset" "$ROOT/bench.sh" 600 600 >"$out/bench.txt" 2>&1 & B=$!
until grep -q 'A világ megjelent' "$out/bench.txt" 2>/dev/null; do kill -0 $B 2>/dev/null || exit 1; sleep 1; done
sleep 15
D=/sys/class/drm/card1/device H=$(echo $D/hwmon/hwmon*)
for i in $(seq 400); do echo "$(cat $D/gpu_busy_percent) $(cat $H/freq1_input) $(cat $H/power1_average) $(cat $D/mem_busy_percent 2>/dev/null || echo -)"; sleep 0.05; done >"$out/gpu.txt"
pkill -f "victory[-a-z0-9]*\.exe run"; wait $B
awk '{b+=$1; f+=$2; p+=$3; if($1>=95) hi++; if($1<=5) lo++; n++} END{printf "GPU busy avg %.0f%%, >=95%%: %.0f%% of samples, <=5%%: %.0f%%; sclk avg %.0f MHz; power avg %.0f W\n", b/n, 100*hi/n, 100*lo/n, f/n/1e6, p/n/1e6}' "$out/gpu.txt"
grep -E 'frame-idő' "$out/bench.txt"
