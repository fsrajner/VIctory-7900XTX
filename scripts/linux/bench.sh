#!/usr/bin/env bash
# Megismételhető mérés: mindig az intró elejéről (a bench-state pillanatképből) indul, a kezdő
# képernyőn magától megnyomja az A gombot, és az első N játékmenet-frame-et méri, utána azonnal
# leállítja a játékot. Nem kell a gép előtt ülni.
#
# Használat: ./bench.sh [N=10] [max_s=420]   (a játékmenet első 8 frame-je bemelegítés)
#   BENCH_AFTER_A=120: az első A-nyomás után ennyi s-mal leáll (a max_s mellett).
#   Környezet: VICTORY_* stb. átmegy (A/B mérésekhez, pl. VICTORY_VIEW_SKIP_WATCH=0 ./bench.sh)
#   Az első futáskor a mostani mentésekből készül a pillanatkép: DexNomRuntime/bench-state.
#
# A gombnyomás: a kezdő képernyő stabil 30 FPS kevés draw-val. Ha két 5 s-os ablak is ilyen,
# a script megnyomja az A-t (VICTORY_ENTER_ON_FILE: a jelzőfájl minden frissítése egy nyomás);
# ha a játék utána is ott áll, 5 s múlva újra (legfeljebb PRESS_MOST-szor). Amint az FPS
# leesik (betöltés), abbahagyja.
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RT="$ROOT/DexNomRuntime"
# A mentések mappája és az indító (a linux-belobug ághoz: BENCH_LAUNCHER="port-linux.sh fsr4k",
# BENCH_TITLE_DIR=<a data-port alatti címmappa>, BENCH_SNAP=<saját pillanatkép-mappa>).
TITLE="${BENCH_TITLE_DIR:-$RT/state/7952987A}"
SNAP="${BENCH_SNAP:-$RT/bench-state}"
read -r -a LAUNCH <<<"${BENCH_LAUNCHER:-dexnom-linux.sh fsr4k}"
N=${1:-10} MAX=${2:-420} STALL=90 PRESS_MOST=12
PRESS="$RT/bench-press"

if pgrep -f 'victory\.exe (run|warm)' >/dev/null; then
    echo "Már fut egy victory folyamat; előbb zárd be." >&2
    exit 1
fi

# Pillanatkép (egyszer), majd minden mérés előtt visszaállítás; ha még nincs mentésmappa, kimarad.
if [[ ! -d $TITLE ]]; then
    echo "Nincs mentésmappa ($TITLE): pillanatkép nélkül indul." >&2
else
    if [[ ! -d $SNAP ]]; then
        mkdir -p "$SNAP" && cp -a "$TITLE"/. "$SNAP/"
        echo "Pillanatkép készült: $SNAP"
    fi
    python3 -I - "$TITLE" "$SNAP" <<'PY2'
import shutil, sys, pathlib
title, snap = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
for part in snap.iterdir():
    target = title / part.name
    if target.is_dir() and not target.is_symlink():
        shutil.rmtree(target)
    elif target.exists():
        target.unlink()
    if part.is_dir():
        shutil.copytree(part, target, symlinks=True)
    else:
        shutil.copy2(part, target)
PY2
fi

# A jelzőfájl a Wine Z: meghajtóján át (Z: = /).
rm -f "$PRESS"
export VICTORY_ENTER_ON_FILE="Z:${PRESS//\//\\}"

# Fagyáskor: a szálak CPU-ideje 5 s alatt és hol várnak a kernelben (wchan, syscall).
stall_sample() {
    local pid out t
    pid=$(pgrep -f 'victory\.exe run' | head -1)
    [[ -z $pid ]] && return
    out="$RT/logs/bench-stall-$(date +%Y%m%d-%H%M%S).txt"
    sample() {
        for t in /proc/"$pid"/task/*; do
            local st rest
            st=$(cat "$t/stat" 2>/dev/null) || continue
            rest=${st##*) }
            set -- $rest
            printf '%s %s %s %s %s\n' "${t##*/}" "$(tr ' ' '_' <"$t/comm")" "$1" "$((${12} + ${13}))" \
                "$(cat "$t/wchan" 2>/dev/null || echo -)"
        done | sort
    }
    sample >"$out.a"; sleep 5; sample >"$out.b"
    {
        echo "szálak (CPU tick / 5 s, tid, név, állapot, wchan), $pid:"
        join "$out.a" "$out.b" | awk '{print $8-$4, $1, $2, $7, $9}' | sort -rn | head -25
        echo "állapotok:"; awk '{print $3}' "$out.b" | sort | uniq -c
    } >"$out"
    rm -f "$out.a" "$out.b"
    echo "Fagyás-minta: $out"; head -12 "$out"
    stall_backtraces "${out%.txt}"
}

# Fagyáskor: minden szál hívási lánca winedbg-vel, ugyanabban a prefixben (PROTON_VERB=run).
# A futó victory.exe Windows-os pid-jét az "info process" adja.
stall_backtraces() {
    local base=$1 win="Z:${1//\//\\}" wpid
    winedbg_bat() { # parancs, kimenet, [pid], [időkorlát s]
        printf '@echo off\r\nwinedbg --command "%s" %s > %s 2>&1\r\n' "$1" "${3:-}" "$2" >"$base.bat"
        WINEPREFIX="$RT/prefix" GAMEID=0 PROTONFIXES_DISABLE=1 PROTON_VERB=run \
            PROTONPATH="$HOME/.local/share/Steam/steamapps/common/Proton - Experimental" \
            timeout "${4:-60}" umu-run cmd.exe /c "${win}.bat" >/dev/null 2>&1
    }
    # Az umu a futó prefixben nem lép ki magától: az időkorlát zárja le (a lista másodpercek alatt kész).
    winedbg_bat "info process" "${win}-procs.txt" "" 25
    wpid=$(awk "/'victory\\.exe'/ {print \$1; exit}" "$base-procs.txt" 2>/dev/null)
    if [[ -z $wpid ]]; then
        echo "winedbg: nem találom a victory.exe-t (lásd $base-procs.txt)"; return
    fi
    winedbg_bat "bt all" "${win}-bt.txt" "0x$wpid" 75
    rm -f "$base.bat"
    echo "Hívási láncok: $base-bt.txt ($(grep -c 'Backtracing for thread' "$base-bt.txt" 2>/dev/null) szál, pid 0x$wpid)"
}

before=$(ls -t "$RT"/logs/run-*.log 2>/dev/null | head -1)
# Alapból láthatatlanul (gamescope headless: saját, kép nélküli kompozitor 4K-ban, nem veszi el a
# fókuszt); BENCH_VISIBLE=1: rendes ablakban.
if [[ ${BENCH_VISIBLE:-0} != 1 ]] && command -v gamescope >/dev/null; then
    # shellcheck disable=SC2086 # BENCH_GAMESCOPE_ARGS: további kapcsolók (pl. "-r 144").
    gamescope --backend headless -w 3840 -h 2160 -W 3840 -H 2160 ${BENCH_GAMESCOPE_ARGS:-} -- "$RT/${LAUNCH[0]}" "${LAUNCH[@]:1}" >/dev/null 2>&1 &
else
    "$RT/${LAUNCH[0]}" "${LAUNCH[@]:1}" >/dev/null 2>&1 &
fi
launcher=$!
start=$(date +%s) log="" why="időkorlát"
seen=0 steady=0 presses=0 first_press="" accepted=""
while kill -0 "$launcher" 2>/dev/null; do
    sleep 5
    now=$(date +%s)
    if [[ -z $log ]]; then
        log=$(ls -t "$RT"/logs/run-*.log 2>/dev/null | head -1)
        [[ $log == "$before" ]] && log=""
        continue
    fi
    # Gombnyomás a kezdő képernyőn (minden új 5 s-os ablaknál egy döntés): két egymás utáni
    # stabil ablak (>= 29 FPS, <= 30 draw) után nyom, és utána minden stabil ablaknál újra.
    # Csak a világ első ablaka (>= 100 draw) állítja le; egy-egy képernyőváltás FPS-esése nem.
    if [[ -z $accepted ]]; then
        read -r windows fps draws < <(python3 -I "$ROOT/bench-summary.py" "$log" --last)
        if (( windows > seen )); then
            seen=$windows
            waiting=$(python3 -I -c "import sys; print(int(float(sys.argv[1]) >= 29 and int(sys.argv[2]) <= 30))" "$fps" "$draws")
            if (( draws >= 100 )); then
                accepted=$(( now - start ))
                echo "A világ megjelent ($accepted s, $draws draw), a gombnyomás kész."
            elif [[ $waiting == 1 ]] && (( presses >= PRESS_MOST )); then
                why="$PRESS_MOST gombnyomás után is a kezdőképernyőn áll"; break
            elif [[ $waiting == 1 ]]; then
                steady=$(( steady + 1 ))
                if (( steady >= 2 )); then
                    touch "$PRESS"; presses=$(( presses + 1 ))
                    [[ -z $first_press ]] && first_press=$(( now - start ))
                    echo "A gomb megnyomva (${presses}.), $(( now - start )) s, $fps FPS, $draws draw."
                fi
            else
                steady=0
                (( presses > 0 )) && echo "Betöltésnek látszik ($(( now - start )) s, $fps FPS, $draws draw)."
            fi
        fi
    fi
    frames=$(python3 -I "$ROOT/bench-summary.py" "$log" "$N" --count)
    if python3 -I -c "import sys; sys.exit(0 if float(sys.argv[1]) >= float(sys.argv[2]) else 1)" "$frames" "$N"; then
        why="megvan a $N frame"; break
    fi
    if (( now - $(stat -c %Y "$log") >= STALL && now - start > 120 )); then
        why="a napló $STALL s óta nem halad"
        stall_sample; break
    fi
    (( now - start >= MAX )) && break
    if [[ -n $first_press && -n ${BENCH_AFTER_A:-} ]] && (( now - start >= first_press + BENCH_AFTER_A )); then
        why="$BENCH_AFTER_A s telt el az első A-nyomás óta"; break
    fi
done
pkill -f 'victory\.exe run' 2>/dev/null; sleep 3
kill "$launcher" 2>/dev/null; wait "$launcher" 2>/dev/null
pkill -f 'victory-play\.exe' 2>/dev/null
rm -f "$PRESS"

echo "Leállítva: $why, $(( $(date +%s) - start )) s után. Napló: $log"
echo "A gomb: $presses nyomás${first_press:+, az első $first_press s-nál}${accepted:+, a világ $accepted s-nál}."
[[ -n $log ]] && python3 -I "$ROOT/bench-summary.py" "$log" "$N"
