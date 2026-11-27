#!/usr/bin/env bash
# Váltakozó A/B mérés a linux-belobug ághoz: ./ab.sh <a> <b> [futás=3] [N=40]
#   <a>, <b>: DexNomRuntime/victory-<név>.exe binárisok, vagy "név:ENV=érték,ENV2=érték" alakban
#   ugyanaz a bináris más kapcsolókkal (pl. b23:VICTORY_ASK_NORESET=1).
#   AB_PRESET=fsr4k: a port-linux.sh preset (alap: ports).
# Futásonként: ms/frame, előkészítés, lyuk-kérdések, kernel askings; a végén medián.
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
A=$1 B=$2 RUNS=${3:-3} N=${4:-40}
export BENCH_TITLE_DIR="$ROOT/DexNomRuntime/data-port/7952987A" BENCH_SNAP="$ROOT/DexNomRuntime/bench-state-port"
declare -A RES
one() { # spec
    local spec=$1 name=${1%%:*} envs="" out L ms prep holes asks
    [[ $spec == *:* ]] && envs=${spec#*:}
    (
        export VICTORY_EXE="$ROOT/DexNomRuntime/victory-$name.exe"
        IFS=, read -r -a kv <<<"$envs"
        for e in "${kv[@]}"; do [[ -n $e ]] && export "$e"; done
        BENCH_LAUNCHER="port-linux.sh ${AB_PRESET:-ports}" "$ROOT/bench.sh" "$N" 600 2>&1
    ) >"$ROOT/DexNomRuntime/logs/ab-last.txt"
    out=$(cat "$ROOT/DexNomRuntime/logs/ab-last.txt")
    L=$(grep -oE '/home\S+run-\S+\.log' <<<"$out" | head -1)
    ms=$(grep -oE 'átlag frame-idő: [0-9]+' <<<"$out" | grep -oE '[0-9]+$')
    prep=$(grep -E 'előkészítés' <<<"$out" | grep -oE '[0-9]+' | head -1)
    holes=$(sed 's/\x1b\[[0-9;]*m//g' "$L" | grep -oE '[0-9]+ questions about holes' | tail -8 | awk '{s+=$1;n++} END{if(n) printf "%.0f", s/n}')
    asks=$(sed 's/\x1b\[[0-9;]*m//g' "$L" | grep -oE '[0-9]+ kernel askings over [0-9]+ MB \([0-9.]+ ms' | tail -8 | awk '{a+=$1; gsub(/\(/,"",$6); t+=$6; n++} END{if(n) printf "%.0f/%.1fms", a/n, t/n}')
    echo "$spec: ${ms:-?} ms/frame, előkészítés ${prep:-?} ms, lyuk ${holes:-?}, kernel ${asks:-?}"
    RES[$spec]+="${ms:-99999} "
}
for ((i = 0; i < RUNS; i++)); do one "$A"; sleep 3; one "$B"; sleep 3; done
for s in "$A" "$B"; do
    med=$(tr ' ' '\n' <<<"${RES[$s]}" | grep . | sort -n | awk '{v[NR]=$1} END{print v[int((NR+1)/2)]}')
    echo "MEDIÁN $s: $med ms/frame"
done
