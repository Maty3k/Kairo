#!/bin/bash
# A practice run of pc harness compare on GitHub's Windows machine, against that machine's own SSH
# server. Throwaway, like its branch. The game is Kairo's testbed under another name.
#
#   practice/practice.sh PHASE...
set -u
work=$(cygpath -u "$RUNNER_TEMP")/practice
mkdir -p "$work"
failed=0
game=''
old=''

check() { # check WHAT COMMAND...
    local what=$1
    shift
    if "$@" >/dev/null 2>&1; then echo "OK    $what"; else
        echo "::error::NOT OK $what"
        failed=1
    fi
}

running() { # running IMAGE: is a program of this name running?
    MSYS_NO_PATHCONV=1 tasklist /FI "IMAGENAME eq $1" /NH 2>/dev/null | grep -qi "^$1"
}

not() { ! "$@"; }

session() { # is Kairo's trace session there?
    MSYS_NO_PATHCONV=1 logman query KairoBench -ets >/dev/null 2>&1
}

screen() { /usr/bin/jq -r '.targets[0].device_path' .dogfood/pc/displays.json; }

start_game() { # start_game SECONDS
    local path
    path=$(screen)
    old=$(on_the_pc)
    rm -f "$work/game.log"
    cp -f /c/kairo/bin/current/testbed.exe "$work/PracticeGame.exe"
    (cd "$work" && exec ./PracticeGame.exe --monitor "$path" --mode borderless --activate --pace timer --fps 100 \
        --seconds "$1" --beep off --log game.log) >"$work/game.out" 2>&1 </dev/null &
    game=$!
    for _ in $(seq 1 240); do
        grep -q '^e ready' "$work/game.log" 2>/dev/null && break
        kill -0 "$game" 2>/dev/null || break
        sleep 1
    done
    echo "the game: $(grep '^e ' "$work/game.log" | tr '\n' ' ')"
}

stop_game() {
    MSYS_NO_PATHCONV=1 taskkill /F /IM PracticeGame.exe >/dev/null 2>&1
    wait "$game" 2>/dev/null
}

compare() { # compare ARGS...: pc harness compare, its output here and in $work/said.txt
    tools/mac/pc harness compare --game PracticeGame.exe --owner-present "$@" 2>&1 | tee "$work/said.txt"
    code=${PIPESTATUS[0]}
    echo "pc exited with $code"
}

on_the_pc() { ls -dt /c/kairo/logs/compare-*/ 2>/dev/null | head -1; }

on_the_mac() { ls -d .dogfood/harness/*/ | tail -1; }

show() { # what the last comparison left, on both sides
    local dir pc name
    dir=$(on_the_mac)
    pc=$(on_the_pc)
    echo "--- on the Mac: $dir"
    ls -l "$dir"
    [ ! -f "$dir/harness.json" ] || cat "$dir/harness.json"
    [ ! -f "$dir/stats.json" ] || /usr/bin/jq . "$dir/stats.json"
    echo "--- on the PC: $pc"
    ls -l "$pc"
    for name in "$pc"/*.csv; do
        [ -f "$name" ] || continue
        echo "== ${name##*/}: $(wc -l <"$name") lines"
        head -3 "$name"
        tail -1 "$name"
    done
    for name in "$pc"/*.pm.out "$pc"/*.pm.err "$pc"/session-*.err; do
        [ -s "$name" ] || continue
        echo "== ${name##*/}"
        iconv -f UTF-16LE -t UTF-8 "$name" || cat "$name"
    done
    for name in "$pc"/*.ffmpeg.log; do
        [ -s "$name" ] || continue
        echo "== ${name##*/}"
        cut -c1-400 "$name"
    done
    for name in "$pc"/*.progress; do
        [ -s "$name" ] || continue
        echo "== ${name##*/} (end)"
        tail -14 "$name"
    done
}

runs() { /usr/bin/jq -r '[.runs[] | "\(.n)\(.condition)\(.attempt):\(.outcome)"] | join(" ")' "$(on_the_mac)harness.json"; }

nothing_runs() {
    check "no FFmpeg runs on" not running ffmpeg.exe
    check "no PresentMon runs on" not running PresentMon-2.6.0-x64.exe
    check "nor the real one" not running real.exe
    check "no harness runs on" not running kairo-harness.exe
    check "no trace session is left" not session
}

wait_for() { # wait_for FILE SECONDS: in the folder of the comparison that started after $old
    local pc
    for _ in $(seq 1 "$2"); do
        pc=$(on_the_pc)
        [ "$pc" != "$old" ] && [ -s "$pc/$1" ] && return 0
        sleep 1
    done
    echo "::error::$1 never came"
    failed=1
}

phase_prepare() {
    tools/mac/pc harness displays --force
    /usr/bin/jq . .dogfood/pc/displays.json
    MSYS_NO_PATHCONV=1 /c/Windows/System32/whoami.exe /groups | grep -i 'performance\|mandatory\|administrators'
    ls -l /c/kairo/tools/presentmon /c/kairo/bin/current/
    local f=/c/kairo/tools/ffmpeg/bin/ffmpeg.exe what
    "$f" -hide_banner -version | head -1
    for what in filter=gfxcapture filter=scale_d3d11 filter=fps encoder=h264_mf encoder=h264_amf; do
        echo "--- $what"
        "$f" -hide_banner -h "$what"
    done
}

# PresentMon as it is: on this machine Windows reports no frame that reaches the screen.
phase_noframes() {
    start_game 300
    compare --encoder h264_mf --picture test --seconds 5
    stop_game
    show
    check "one run was enough" test "$(runs)" = '1a1:no_frames'
    check "it says so" grep -q "VERDICT: can't be judged: the job didn't finish: PresentMon saw no frame of the game" "$work/said.txt"
    check "no verdict" test "$code" = 3
    nothing_runs
}

# From here on PresentMon doesn't follow frames to the screen (practice/presentmon.rs).
phase_standin() {
    rustc -O -o "$work/standin.exe" practice/presentmon.rs || failed=1
    mv /c/kairo/tools/presentmon/PresentMon-2.6.0-x64.exe /c/kairo/tools/presentmon/real.exe
    cp "$work/standin.exe" /c/kairo/tools/presentmon/PresentMon-2.6.0-x64.exe
    ls -l /c/kairo/tools/presentmon
}

phase_full() {
    start_game 900
    compare --encoder h264_mf --picture test
    stop_game
    show
    check "a rehearsal is never a verdict" test "$code" = 3
    check "six runs in order" test "$(runs)" = '1a1:ok 2b1:ok 3b1:ok 4a1:ok 5a1:ok 6b1:ok'
    check "the job went well" /usr/bin/jq -e '.exit_code == 0' "$(on_the_mac)harness.json"
    check "all six have numbers near 100 fps" /usr/bin/jq -e '[.runs[].stats | select(.avg_fps > 90 and .avg_fps < 110 and .bad_rows == 0 and (.duration_s - 60 | fabs) <= 1)] | length == 6' "$(on_the_mac)stats.json"
    check "ab-stats paired them" /usr/bin/jq -e '.ab.n == 3 and .error == null and .ab.loss_pct != null' "$(on_the_mac)stats.json"
    check "every recording got 60 pictures a second" /usr/bin/jq -e '[.runs[] | select(.condition == "b") | .capture.delivery.new_per_second] | length == 3 and all(. >= 59)' "$(on_the_mac)harness.json"
    nothing_runs
}

# The chain for the owner's card, and the one with Windows' encoder: both take the pictures on the graphics
# card. Where this machine's software graphics refuse them, the log says it.
phase_chains() {
    start_game 400
    local encoder
    for encoder in h264_mf h264_amf; do
        echo "--- $encoder, the game's own picture"
        compare --encoder "$encoder" --seconds 5
        show
        check "$encoder: no verdict" test "$code" = 3
        check "$encoder: run 1 was measured, run 2 got no pictures" test "$(runs)" = '1a1:ok 2b1:no_capture'
        check "$encoder: it says so" grep -q "VERDICT: can't be judged: the job didn't finish: FFmpeg delivered no pictures" "$work/said.txt"
        check "$encoder: its log, on the Mac, says why" grep -q 'Failed to create Direct3D device (887a0004)' "$(on_the_mac)run2b-1.ffmpeg.log"
        nothing_runs
    done
    stop_game
}

# Another window takes the front while run 1 is measured, and goes again.
phase_void() {
    start_game 700
    compare --encoder h264_mf --picture test --seconds 20 &
    local pid=$! path
    path=$(screen)
    wait_for run1a-1.pm.out 120
    sleep 6
    echo "another window comes to the front"
    (cd "$work" && exec /c/kairo/bin/current/testbed.exe --monitor "$path" --mode windowed \
        --size 640x360 --activate --pace timer --fps 60 --seconds 6 --beep off) >"$work/other.out" 2>&1 </dev/null
    echo "it has gone (exit $?)"
    cat "$work/other.out"
    wait "$pid"
    stop_game
    show
    check "one run was done again" test "$(runs)" = '1a1:not_in_front 1a2:ok 2b1:ok 3b1:ok 4a1:ok 5a1:ok 6b1:ok'
    nothing_runs
}

# The owner closes the game while FFmpeg records it.
phase_ends() {
    start_game 400
    compare --encoder h264_mf --picture test --seconds 20 &
    local pid=$!
    wait_for run2b-1.pm.out 120
    sleep 5
    echo "the game ends"
    stop_game
    wait "$pid"
    show
    check "it says so" grep -q "VERDICT: can't be judged: the job didn't finish: the game ended during the comparison" "$work/said.txt"
    check "in run 2" test "$(runs)" = '1a1:ok 2b1:game_ended'
    nothing_runs
}

# The whole job is stopped while FFmpeg and PresentMon record.
phase_killed() {
    start_game 400
    compare --encoder h264_mf --picture test --seconds 20 &
    local pid=$!
    wait_for run2b-1.pm.out 120
    sleep 5
    check "FFmpeg records" running ffmpeg.exe
    check "PresentMon records" running PresentMon-2.6.0-x64.exe
    check "its trace session is there" session
    echo "the job is stopped"
    powershell -NoProfile -Command "Stop-ScheduledTask -TaskPath '\\Kairo\\' -TaskName Run"
    sleep 2
    check "FFmpeg went with the job" not running ffmpeg.exe
    check "PresentMon went with the job" not running PresentMon-2.6.0-x64.exe
    session && echo "its trace session outlived it"
    wait "$pid"
    stop_game
    show
    check "pc stopped the session" grep -q 'stopped the trace session KairoBench' "$work/said.txt"
    check "it says so" grep -q "VERDICT: can't be judged: the job left no report" "$work/said.txt"
    nothing_runs
}

# Nobody started the game.
phase_absent() {
    compare --encoder h264_mf --picture test --seconds 20
    show
    check "it says so" grep -q "VERDICT: can't be judged: the job didn't finish: no program with the game's file name is running" "$work/said.txt"
    nothing_runs
}

for phase in "$@"; do
    echo "=== $phase"
    "phase_$phase"
done
[ "$failed" = 0 ]
