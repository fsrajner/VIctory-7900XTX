#!/usr/bin/env bash
# profile-run.sh <tag> <preset> [exe-name=victory] [sample_s=25] [extra ENV=V ...]
# PROF_FRAMES (500): frames bench.sh runs for; PROF_OUT: where <tag>/ goes (here).
# Runs bench.sh and, once the world is shown + 15 s, samples victory.exe for sample_s.
set -uo pipefail
P="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT=${LEONIDAS_ROOT:-/home/ferencs/Games/Leonidas} RT=$ROOT/DexNomRuntime
tag=$1 preset=$2 name=${3:-victory} secs=${4:-25}; shift 4 2>/dev/null || shift $#
out=${PROF_OUT:-$P}/$tag; mkdir -p "$out"
for e in "$@"; do export "$e"; done
export VICTORY_EXE=$RT/$name.exe BENCH_TITLE_DIR=$RT/data-port/7952987A BENCH_SNAP=$RT/bench-state-port
BENCH_LAUNCHER="port-linux.sh $preset" "$ROOT/bench.sh" ${PROF_FRAMES:-500} 900 >"$out/bench.txt" 2>&1 &
B=$!
until grep -q 'A világ megjelent' "$out/bench.txt" 2>/dev/null; do
    kill -0 $B 2>/dev/null || { echo "bench ended before world"; exit 1; }; sleep 2
done
sleep 15
pid=$(pgrep -f 'victory[-a-z0-9]*\.exe run' | head -1)
cp /proc/$pid/maps "$out/maps.txt"
for t in /proc/$pid/task/*; do echo "${t##*/} $(cat $t/comm)"; done >"$out/threads.txt"
ws=$(pgrep -x wineserver | head -1)
"$P/statsnap.sh" $pid >"$out/stat0.txt"; "$P/statsnap.sh" $ws >"$out/wstat0.txt"
"$P/sampler" "$ws" "$secs" 999 >"$out/wsamples.txt" 2>"$out/wsampler.err" &
W1=$!
python3 "$P/offcpu.py" $pid "$secs" "$out/offcpu.txt" &
W2=$!
"$P/sampler" "$pid" "$secs" 999 >"$out/samples.txt" 2>"$out/sampler.err"
"$P/statsnap.sh" $pid >"$out/stat1.txt"; "$P/statsnap.sh" $ws >"$out/wstat1.txt"
cp /proc/$ws/maps "$out/wmaps.txt"; wait $W1 $W2
cp /proc/$pid/maps "$out/maps2.txt" 2>/dev/null
pkill -f "victory[-a-z0-9]*\.exe run" ; wait $B
python3 "$P/analyze.py" "$out/samples.txt" "$out/maps.txt" "$VICTORY_EXE" 70 "$out/threads.txt" >"$out/report.txt"
{ echo "== CPU (victory)"; python3 "$P/statdiff.py" "$out/stat0.txt" "$out/stat1.txt" "$secs"; echo "== CPU (wineserver)"; python3 "$P/statdiff.py" "$out/wstat0.txt" "$out/wstat1.txt" "$secs"; } >>"$out/report.txt"
tail -25 "$out/bench.txt" | grep -E 'frame-idő|előkészítés|másolás|GPU|visszaírás|Napló'
cat "$out/sampler.err"
