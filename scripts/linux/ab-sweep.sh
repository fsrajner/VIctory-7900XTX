#!/usr/bin/env bash
# Kapcsolónként egy futás VICTORY_AB-vel (futáson belüli A/B), eredmény: ab-phases.py.
# Használat: ab-sweep.sh <kimenet> <exe-név> <kapcsoló>...   (AB_PHASE_S=4, AB_SECS=170)
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
out=$1 name=$2; shift 2
export BENCH_TITLE_DIR="$ROOT/DexNomRuntime/data-port/7952987A" BENCH_SNAP="$ROOT/DexNomRuntime/bench-state-port"
for s in "$@"; do
    ( export VICTORY_EXE="$ROOT/DexNomRuntime/victory-$name.exe" VICTORY_AB="${AB_PHASE_S:-4},$s"
      BENCH_LAUNCHER="port-linux.sh ${AB_PRESET:-fsr4k}" "$ROOT/bench.sh" 100000 "${AB_SECS:-170}" >/dev/null 2>&1 )
    L=$(ls -t "$ROOT"/DexNomRuntime/logs/run-*-port.log | head -1)
    { echo "== $s ($L)"; python3 "$ROOT/ab-phases.py" "$L"; } >>"$out" 2>&1
    sleep 3
done
