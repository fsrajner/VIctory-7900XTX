#!/usr/bin/env bash
# Váltakozó A/B/C/... mérés, IDŐ ALAPÚ mérőszámmal és a cél (25 fps) számaival:
#   ./abn.sh [-r futás=3] [-k ablak=8] <spec1> <spec2> [<spec3> ...]
#   spec: "név" vagy "név:ENV=érték,ENV2=érték" (mint az ab2.sh-ban; hwbvh* -> DexNomRuntime/<név>/victory.exe).
# Körönként minden változat egyszer fut, sorban (1,2,3,1,2,3,...); AB_SECS (alap 300) s-ig.
# A végén változatonként: a medián ms/frame (timed-summary.py), és a slow-windows.py célszámai
# összesítve (40 ms feletti másodpercek aránya, a legrosszabb 5 % határának mediánja, a legrosszabb),
# valamint a futások naplói (DexNomRuntime/logs/abn-last-logs.txt: "változat napló" soronként).
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RUNS=3 K=8
while getopts "r:k:" o; do case $o in r) RUNS=$OPTARG ;; k) K=$OPTARG ;; *) exit 2 ;; esac; done
shift $((OPTIND - 1))
SPECS=("$@")
SECS=${AB_SECS:-300}
# Alapból az első A-nyomás után 120 s-ig mér (AB_AFTER_A=0: csak az AB_SECS számít).
export BENCH_AFTER_A=${AB_AFTER_A:-120}
[[ $BENCH_AFTER_A == 0 ]] && unset BENCH_AFTER_A
SW="$ROOT/VIctory/scripts/linux/slow-windows.py"
export BENCH_TITLE_DIR="$ROOT/DexNomRuntime/data-port/7952987A" BENCH_SNAP="$ROOT/DexNomRuntime/bench-state-port"
LOGS="$ROOT/DexNomRuntime/logs/abn-last-logs.txt"
: >"$LOGS"
declare -A RES
one() { # spec
    local spec=$1 name=${1%%:*} envs="" L r
    [[ $spec == *:* ]] && envs=${spec#*:}
    (
        export VICTORY_EXE="$ROOT/DexNomRuntime/victory-$name.exe"
        [[ $name == hwbvh* ]] && export VICTORY_EXE="$ROOT/DexNomRuntime/$name/victory.exe"
        IFS=, read -r -a kv <<<"$envs"
        for e in "${kv[@]}"; do [[ -n $e ]] && export "$e"; done
        BENCH_LAUNCHER="port-linux.sh ${AB_PRESET:-fsr4k}" "$ROOT/bench.sh" 100000 "$SECS" 2>&1
    ) >"$ROOT/DexNomRuntime/logs/ab-last.txt"
    L=$(grep -oE '/home\S+run-\S+\.log' "$ROOT/DexNomRuntime/logs/ab-last.txt" | head -1)
    r=$(python3 "$ROOT/timed-summary.py" "$L" "$K")
    echo "$spec: ${r%% *} ms/frame ($(cut -d' ' -f2 <<<"$r") frame); $(python3 "$SW" "$L" 5 0.2 | grep '^goal' | cut -c25-)"
    echo "$spec $L" >>"$LOGS"
    RES[$spec]+="${r%% *} "
}
for ((i = 0; i < RUNS; i++)); do for s in "${SPECS[@]}"; do one "$s"; sleep 3; done; done
for s in "${SPECS[@]}"; do
    med=$(tr ' ' '\n' <<<"${RES[$s]}" | grep . | sort -n | awk '{v[NR]=$1} END{print v[int((NR+1)/2)]}')
    goal=$(grep -F "$s " "$LOGS" | awk '{print $NF}' | while read -r L; do python3 "$SW" "$L" 5 0.2 | grep '^goal'; done |
        python3 -c '
import re, statistics, sys
o = s = 0; p = []; w = []
for line in sys.stdin:
    m = re.search(r"(\d+) of (\d+) seconds.*from ([\d.]+) ms, worst ([\d.]+)", line)
    if m:
        o += int(m.group(1)); s += int(m.group(2)); p.append(float(m.group(3))); w.append(float(m.group(4)))
if s:
    print(f"{o}/{s} s over 40 ms ({100*o/s:.1f}%), worst 5% median {statistics.median(p):.1f} ms, worst {max(w):.1f} ms")
')
    echo "MEDIÁN $s: $med ms/frame  (mind: ${RES[$s]}) | cél: $goal"
done
