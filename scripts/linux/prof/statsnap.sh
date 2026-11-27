#!/usr/bin/env bash
# statsnap.sh <pid>: "tid utime stime comm" per thread (clock ticks)
for t in /proc/$1/task/*; do s=$(cat $t/stat 2>/dev/null) || continue; r=${s##*) }; set -- $r; echo "${t##*/} ${12} ${13} $(cat $t/comm)"; done
