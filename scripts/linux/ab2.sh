#!/usr/bin/env bash
# Váltakozó A/B, IDŐ ALAPÚ mérőszámmal: ./ab2.sh <a> <b> [futás=3] [ablak=8]
#   <a>, <b>: mint az ab.sh-ban ("név" vagy "név:ENV=érték,ENV2=érték"); AB_PRESET (alap: fsr4k).
#   AB_SIDE=<parancs> a specben: a bench mellett fut (pl. "p2:AB_SIDE=./renice-victory.sh").
# Minden futás AB_SECS (alap 125) másodpercig megy; a világ megjelenése után az első (betöltési)
# 5 s-os ablak kimarad, utána <ablak> darab 5 s-os ablak frame-jeiből jön a ms/frame
# (timed-summary.py). Az átvezető jelenet valós időben halad, így minden futás ugyanazt a
# tartalmat méri (a frame-szám alapú ab.sh-nál a gyorsabb beállítás más jelenetrészt mér).
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
A=$1 B=$2 RUNS=${3:-3} K=${4:-8} SECS=${AB_SECS:-125}
export BENCH_TITLE_DIR="$ROOT/DexNomRuntime/data-port/7952987A" BENCH_SNAP="$ROOT/DexNomRuntime/bench-state-port"
declare -A RES
one() { # spec
    local spec=$1 name=${1%%:*} envs="" L r
    [[ $spec == *:* ]] && envs=${spec#*:}
    (
        export VICTORY_EXE="$ROOT/DexNomRuntime/victory-$name.exe"
        [[ $name == hwbvh* ]] && export VICTORY_EXE="$ROOT/DexNomRuntime/$name/victory.exe"
        IFS=, read -r -a kv <<<"$envs"
        for e in "${kv[@]}"; do [[ -n $e ]] && export "$e"; done
        side=""
        [[ -n ${AB_SIDE:-} ]] && { $AB_SIDE & side=$!; }
        BENCH_LAUNCHER="port-linux.sh ${AB_PRESET:-fsr4k}" "$ROOT/bench.sh" 100000 "$SECS" 2>&1
        [[ -n $side ]] && kill "$side" 2>/dev/null
    ) >"$ROOT/DexNomRuntime/logs/ab-last.txt"
    L=$(grep -oE '/home\S+run-\S+\.log' "$ROOT/DexNomRuntime/logs/ab-last.txt" | head -1)
    r=$(python3 "$ROOT/timed-summary.py" "$L" "$K")
    echo "$spec: ${r%% *} ms/frame ($(cut -d' ' -f2 <<<"$r") frame $(cut -d' ' -f3 <<<"$r") s alatt, $(cut -d' ' -f4 <<<"$r") ablak)"
    RES[$spec]+="${r%% *} "
}
for ((i = 0; i < RUNS; i++)); do one "$A"; sleep 3; one "$B"; sleep 3; done
for s in "$A" "$B"; do
    med=$(tr ' ' '\n' <<<"${RES[$s]}" | grep . | sort -n | awk '{v[NR]=$1} END{print v[int((NR+1)/2)]}')
    echo "MEDIÁN $s: $med ms/frame  (mind: ${RES[$s]})"
done
