#!/usr/bin/env bash
# Egységes háttérindító minden ellenőrzéshez és méréshez: a bench.sh-n át (headless gamescope, a kezdő
# képernyőn magától nyomja az A-t), a bench-state pillanatképből, alapból 120 másodpercig.
#
# Használat: ./bg-run.sh [-s mp=120] [-e exe-név=victory] [-p preset=fsr4k] [-a mp=20] [ENV=érték ...] [-- vizsgáló parancs]
#   -a: a vizsgáló parancs ennyi másodperccel a világ megjelenése után fut; $GAME_PID a játék
#       folyamata, $WINESERVER_PID a wineserveré, $RUN_LOG a run-napló. A kimenete a bg-run-kimenetbe megy.
#   A végén: a napló útja és az idő alapú mérőszám (timed-summary.py: ms/frame, frame, s, ablakok).
# Példa: ./bg-run.sh VICTORY_LINUX_USERPTR_SHIM=1 -- grep -c userptr_shim /proc/\$GAME_PID/maps
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RT=$ROOT/DexNomRuntime
secs=120 name=victory preset=fsr4k after=20 hook=()
while (($#)); do
    case $1 in
        -s) secs=$2; shift 2 ;;
        -e) name=$2; shift 2 ;;
        -p) preset=$2; shift 2 ;;
        -a) after=$2; shift 2 ;;
        --) shift; hook=("$@"); break ;;
        *=*) export "$1"; shift ;;
        *) echo "bg-run.sh: ismeretlen: $1" >&2; exit 2 ;;
    esac
done
exe=$RT/victory.exe
[[ $name != victory ]] && exe=$RT/victory-$name.exe
[[ $name == */* ]] && exe=$name
[[ -f $exe ]] || { echo "bg-run.sh: nincs ilyen bináris: $exe" >&2; exit 1; }
export VICTORY_EXE=$exe BENCH_TITLE_DIR=$RT/data-port/7952987A BENCH_SNAP=$RT/bench-state-port
out=$(mktemp "${TMPDIR:-/tmp}/bg-run.XXXXXX")
BENCH_LAUNCHER="port-linux.sh $preset" "$ROOT/bench.sh" 100000 "$secs" >"$out" 2>&1 &
bench=$!
if ((${#hook[@]})); then
    until grep -q 'A világ megjelent' "$out" 2>/dev/null; do
        kill -0 $bench 2>/dev/null || break
        sleep 1
    done
    if kill -0 $bench 2>/dev/null; then
        sleep "$after"
        GAME_PID=$(ps -eo pid,args | grep -E "[v]ictory[-a-z0-9]*\.exe\"? run" | grep -v cmd.exe | awk '{print $1}' | head -1)
        WINESERVER_PID=$(pgrep -x wineserver | head -1)
        RUN_LOG=$(ls -t "$RT"/logs/run-*-port.log | head -1)
        export GAME_PID WINESERVER_PID RUN_LOG
        echo "== vizsgálat (a világ után $after s, játék $GAME_PID):"
        bash -c "${hook[*]}" 2>&1
    fi
fi
wait $bench
grep -E 'világ megjelent|Leállítva|Nem jutott' "$out"
log=$(grep -oE '/home\S+run-\S+\.log' "$out" | head -1)
[[ -n $log ]] && echo "idő alapú: $(python3 "$ROOT/timed-summary.py" "$log") (ms/frame, frame, s, ablak)"
rm -f "$out"
