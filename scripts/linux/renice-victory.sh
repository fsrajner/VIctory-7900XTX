#!/usr/bin/env bash
# A futó victory folyamat szálainak nice-értéke név szerint (root nélkül -11-ig: ulimit -e = 31).
# Használat: renice-victory.sh [hi=-8] [lo=8]   — 2 s-onként újra, amíg fut a játék.
# Előre: victory-submit/relay/land/views/aside/wide/list, és a title szálai (title-main, victory-image-*).
# Hátra: victory-pipelin*, dstorage*, Bink*, victory XMA*, victory-caption.
HI=${1:--8} LO=${2:-8}
declare -A done
for _ in $(seq 600); do
    pid=$(pgrep -f 'victory[-a-z0-9]*\.exe run' | head -1)
    if [[ -n $pid ]]; then
        for t in /proc/$pid/task/*; do
            tid=${t##*/}; [[ -n ${done[$tid]:-} ]] && continue
            c=$(cat $t/comm 2>/dev/null) || continue
            case $c in
                victory-submit*|victory-relay*|victory-land*|victory-views*|victory-aside*|victory-wide*|victory-list*|title-main*|victory-image*) n=$HI ;;
                victory-pipelin*|dstorage*|Bink*|"victory XMA"*|victory-caption*) n=$LO ;;
                *) continue ;;
            esac
            renice -n "$n" -p "$tid" >/dev/null 2>&1 && done[$tid]=1
        done
    elif (( ${#done[@]} > 0 )); then
        break
    fi
    sleep 2
done
