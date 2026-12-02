#!/usr/bin/env python3
"""slow-windows.py <run.log> [skip_s=60] [share=0.2] [out.json]

What grows in the seconds where the frame rate drops. The runtime writes a set of lines
about once a second (the frame line, the card's clock, preparing, waits, list threads,
asking about title memory, ...). This reads them into one row per second, leaves out the
first `skip_s` seconds after the first line with 500+ draws a frame (loading), and
compares the slowest `share` of the seconds with the fastest: each figure's mean in both,
and the difference, sorted by how much it grew. A table of every second goes beside the
log as <log>.seconds.tsv. With `out.json`, the means of every figure in the fastest and
slowest seconds and over all of them are written there too (for ab-slow.py).

Figures are ms (or counts) a frame, as the lines give them.
"""
import re
import statistics
import sys

ANSI = re.compile(r"\x1b\[[0-9;]*m")
STAMP = re.compile(r"^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)\.\d+Z")

# (name, line must contain, regex with one group per figure, names of the figures)
PATTERNS = [
    ("frame", "ms/frame (", r"([\d.]+) fps, ([\d.]+) ms/frame \(([\d.]+) preparing: copies ([\d.]+) ms [\d.]+ MB, textures ([\d.]+) ms [\d.]+ MB; ([\d.]+) on the GPU; ([\d.]+) copying back.*?(\d+) draws/frame",
     ["fps", "ms_frame", "preparing", "prep_copies", "prep_textures", "gpu", "copy_back", "draws"]),
    ("spans", "the card's own stamps per frame", r"([\d.]+) submissions, working ([\d.]+) ms, idle between them ([\d.]+) ms, the longest ([\d.]+)",
     ["card_submissions", "card_working", "card_idle_between", "card_longest"]),
    ("clock", "the card's clock per frame", r"nothing of ours queued ([\d.]+) ms .*?, ([\d.]+) ms of that while the submitting thread was working .*?, ([\d.]+) ms while the line of submissions stood at lists still being translated.*?stood waiting for the card ([\d.]+) ms",
     ["card_nothing_queued", "card_idle_behind_submit", "card_idle_lists_translated", "submit_waiting_card"]),
    ("prep", "preparing per frame, the submitting thread", r"([\d.]+) ms asking the write watch .*?, ([\d.]+) putting the title's bytes .*?, ([\d.]+) in the lists' steps \(refreshes ([\d.]+) in [\d.]+ flushes of ([\d.]+), ([\d.]+) of them known to copy nothing.*?copies and fills ([\d.]+).*?\), ([\d.]+) snapshots.*?ahead of these ([\d.]+) waiting for the submission lock, ([\d.]+) planning steps done on the card, ([\d.]+) waiting for flights",
     ["sub_ask_watch", "sub_bytes_under_flights", "sub_list_steps", "sub_refreshes", "sub_refresh_count", "sub_refresh_nothing", "sub_copies_fills", "sub_snapshots", "sub_lock", "sub_plan_card", "sub_wait_flights"]),
    ("behind", "submissions prepared by a thread of ours", r"([\d.]+) in [\d.]+ presents, ([\d.]+) in the line when one was added.*?that thread worked ([\d.]+) ms; threads of the title waited ([\d.]+) ms for room in the line, ([\d.]+) ms at presents",
     ["submissions", "line_depth", "submit_thread_worked", "title_wait_room", "title_wait_present"]),
    ("thin", "list calls translated by threads of ours", r"([\d.]+) in ([\d.]+) ms \(all threads\), ([\d.]+) lists",
     ["list_calls", "list_threads_ms", "lists"]),
    ("asking", "asking about title memory per frame", r"([\d.]+) kernel askings over ([\d.]+) MB \(([\d.]+) ms.*?([\d.]+) blocks made read-only, ([\d.]+) opened by ourselves; ([\d.]+) ms waiting for the guards, ([\d.]+) ms changing protections",
     ["kernel_askings", "kernel_asked_mb", "kernel_ask_ms", "blocks_read_only", "blocks_opened", "guard_wait_ms", "protect_ms"]),
    ("tex", "texture refreshes per frame, all threads", r"([\d.]+) ms, of them ([\d.]+) ms waiting for a texture.*?([\d.]+) ms asking the write watch",
     ["tex_refresh_ms", "tex_wait_other", "tex_ask_ms"]),
    ("heap", "the pass over the heap's views per frame", r"([\d.]+) ms looking at slots, ([\d.]+) their copies.*?, ([\d.]+) textures;.*?([\d.]+) ms waited for at the lists' close",
     ["heap_slots_ms", "heap_spans_ms", "heap_textures_ms", "heap_wait_close"]),
    ("relay", "the relay per frame", r"([\d.]+) flights landed.*?waited ([\d.]+) ms for the card with nothing to land.*?was ([\d.]+) ms landing",
     ["flights", "relay_wait_card", "relay_landing"]),
    ("account", "frame account per frame", r"after a present ([\d.]+) ms until the first list call and ([\d.]+) ms until the first submission; ([\d.]+) ms from the last submission to the present call; lists reset in ([\d.]+) ms; the process ran ([\d.]+) ms user \+ ([\d.]+) ms kernel",
     ["present_to_first_call", "present_to_first_submit", "last_submit_to_present", "lists_reset", "cpu_user_all", "cpu_kernel_all"]),
    ("locks", "waits for the write trackers' locks per frame", r"ranges held [\d.]+ ([\d.]+) ms, journal read [\d.]+ ([\d.]+) ms, journal noted in [\d.]+ ([\d.]+) ms, guards [\d.]+ ([\d.]+) ms",
     ["lock_ranges", "lock_journal_read", "lock_journal_noted", "lock_guards"]),
]
PATTERNS += [
    ("copies", "copystat: copies per frame:", r"([\d.]+) submissions; ([\d.]+) title copies ([\d.]+) MB; ([\d.]+) refreshes ([\d.]+) MB.*?moves ([\d.]+) ms, ([\d.]+) MB unmapped; ([\d.]+) page faults; ([\d.]+) watches ([\d.]+) ms.*?([\d.]+) fallbacks; ([\d.]+) guard faults; textures ([\d.]+) MB watched and changed, ([\d.]+) MB hashed, ([\d.]+) MB of them changed",
     ["cs_submissions", "title_copies", "title_copies_mb", "cs_refreshes", "cs_refresh_mb", "moves_ms", "unmapped_mb", "page_faults", "watches", "watches_ms", "fallbacks", "guard_faults", "tex_watched_changed_mb", "tex_hashed_mb", "tex_changed_mb"]),
    ("behind", "writes behind the guards, since the start", r"([\d.]+) DirectStorage writes into physical pages at addresses the\s+title had mapped \(([\d.]+) MB\); ([\d.]+) guarded 64 KiB blocks",
     ["ds_writes_total", "ds_mb_total", "ds_guarded_blocks_total"]),
]
PATTERNS += [
    ("ahead", "textures uploaded ahead of the lists", r"since the start: ([\d.]+), ([\d.]+) MB",
     ["tex_uploads_total", "tex_upload_mb_total"]),
    ("nowait", "texture refreshes that did not wait for title memory", r"per frame \(VICTORY_TEXTURE_NO_WAIT=1\): ([\d.]+) read through the kernel",
     ["tex_kernel_reads"]),
]
PATTERNS += [
    ("longest", "the longest list translated since the last line", r"([\d.]+) ms busy in (\d+) calls; the longest from a list's submission to the end of its translation ([\d.]+) ms; per frame ([\d.]+) lists over 5 ms, ([\d.]+) over 10",
     ["longest_list_ms", "longest_list_calls", "longest_submit_to_done_ms", "lists_over_5ms", "lists_over_10ms"]),
]
PATTERNS += [
    ("madecopies", "texture host copies made per frame", r"([\d.]+) in ([\d.]+) ms; on list threads ([\d.]+) in ([\d.]+) ms",
     ["tex_copies_made", "tex_copies_made_ms", "tex_copies_made_list", "tex_copies_made_list_ms"]),
]
PATTERNS += [
    ("longestlong", "the longest list translated since the last line", r"of the longest ([\d.]+) ms in (\d+) calls of a millisecond",
     ["longest_list_long_ms", "longest_list_long_calls"]),
    ("longcalls", "long list calls per frame", r"([\d.]+) of a millisecond or more, ([\d.]+) ms, ([\d.]+) ms of it in spans",
     ["long_calls", "long_calls_ms", "long_calls_spans_ms"]),
]
COMPILED = [(n, key, re.compile(rx), names) for n, key, rx, names in PATTERNS]
WAITED = re.compile(r"waited for flights, per frame: ([\d.]+) ms in [\d.]+ waits for (.+?) \+0x")


def main():
    path = sys.argv[1]
    skip = float(sys.argv[2]) if len(sys.argv) > 2 else 60.0
    share = float(sys.argv[3]) if len(sys.argv) > 3 else 0.2
    seconds = {}
    order = []
    with open(path, errors="replace") as f:
        for raw in f:
            line = ANSI.sub("", raw)
            m = STAMP.match(line)
            if not m:
                continue
            sec = m.group(1)
            for name, key, rx, names in COMPILED:
                if key in line:
                    g = rx.search(line)
                    if g:
                        row = seconds.setdefault(sec, {})
                        if sec not in order:
                            order.append(sec)
                        for k, v in zip(names, g.groups()):
                            row[k] = float(v)
            if "waited for flights, per frame" in line:
                g = WAITED.search(line)
                if g:
                    row = seconds.setdefault(sec, {})
                    row["waits_for_flights"] = row.get("waits_for_flights", 0.0) + float(g.group(1))
    # From the first second of the world (500+ draws a frame), then `skip` seconds on.
    world = next((i for i, s in enumerate(order) if seconds[s].get("draws", 0) >= 500), None)
    if world is None:
        sys.exit("no second with 500+ draws a frame")
    # Counters "since the start" (`*_total`) become the change since the second before.
    last = {}
    for sec in order:
        row = seconds[sec]
        for k in [k for k in row if k.endswith("_total")]:
            v = row.pop(k)
            if k in last:
                row[k[: -len("_total")] + "_per_s"] = v - last[k]
            last[k] = v
    rows = [(s, seconds[s]) for s in order[world + int(skip):] if "ms_frame" in seconds[s]]
    keys = []
    for _, r in rows:
        for k in r:
            if k not in keys:
                keys.append(k)
    with open(path + ".seconds.tsv", "w") as out:
        out.write("second\t" + "\t".join(keys) + "\n")
        for s, r in rows:
            out.write(s + "\t" + "\t".join(f"{r.get(k, '')}" for k in keys) + "\n")
    if len(rows) < 10:
        sys.exit(f"only {len(rows)} seconds after the skip")
    ranked = sorted(rows, key=lambda x: x[1]["ms_frame"])
    n = max(2, int(len(ranked) * share))
    fast, slow = ranked[:n], ranked[-n:]
    mean = lambda part, k: statistics.mean(r.get(k, 0.0) for _, r in part)
    print(f"{len(rows)} seconds (world + {skip:.0f} s on); fastest {n}: {mean(fast, 'ms_frame'):.1f} ms/frame, "
          f"slowest {n}: {mean(slow, 'ms_frame'):.1f} ms/frame, median {statistics.median(r['ms_frame'] for _, r in rows):.1f}")
    print(f"slowest seconds: {', '.join(s[11:] + f' ({r['ms_frame']:.0f})' for s, r in sorted(slow, key=lambda x: x[0]))}")
    # The goal: no second of play below 25 fps (40 ms a frame).
    ms = sorted(r["ms_frame"] for _, r in rows)
    p95 = ms[min(len(ms) - 1, int(len(ms) * 0.95))]
    over = sum(1 for m in ms if m > 40.0)
    print(f"goal (25 fps at worst): {over} of {len(ms)} seconds over 40 ms/frame ({100.0 * over / len(ms):.0f}%), "
          f"worst 5% from {p95:.1f} ms, worst {ms[-1]:.1f} ms")
    print()
    if len(sys.argv) > 4:
        import json
        with open(sys.argv[4], "w") as out:
            json.dump({"over_40": over, "p95": p95, "worst": ms[-1],
                       "fast": {k: mean(fast, k) for k in keys}, "slow": {k: mean(slow, k) for k in keys},
                       "all": {k: mean(rows, k) for k in keys}, "seconds": len(rows)}, out)
    print(f"{'figure':32} {'fast':>9} {'slow':>9} {'grew':>9}")
    diffs = [(k, mean(fast, k), mean(slow, k)) for k in keys if k not in ("fps",)]
    diffs.sort(key=lambda d: d[2] - d[1], reverse=True)
    for k, a, b in diffs:
        print(f"{k:32} {a:9.1f} {b:9.1f} {b - a:+9.1f}")


if __name__ == "__main__":
    main()
