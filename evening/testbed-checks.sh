#!/bin/bash
# The test window's checks on the 180 Hz monitor (research 16 §4.12; M1's "The testbed on the 180 Hz
# monitor" and the fullscreen test among the "Checks found only in code comments").
#
#   testbed-checks.sh [row ...]      all rows, or the named ones (rows: see below)
#
# Only with the owner's "go": it shows moving test patterns on the 180 Hz monitor, beeps quietly
# every second, and any touch of mouse or keyboard stops the running job. About 5 minutes, and up
# to 4 more when the last input is recent (the front rows wait 205 s after it).
#
# The last three lines name the rows that passed, failed and couldn't be judged at all; exit 0 only
# when every row passed.
#
# KAIRO_REPO: the checkout whose tools/mac/pc and .dogfood/ to use (default: this one's).
set -u
repo=${KAIRO_REPO:-$(cd "$(dirname "$0")/../.." && pwd)}
cd "$repo" || exit 1
pc=tools/mac/pc jq=/usr/bin/jq
displays=.dogfood/pc/displays.json monitors=.dogfood/pc/monitors.json
path=$($jq -r '.aliases["180hz"] // empty' "$monitors") || exit 1
oled=$($jq -r '.aliases.oled // empty' "$monitors") || exit 1
if [ -z "$path" ] || [ -z "$oled" ] || [ "$path" = "$oled" ]; then
    echo "monitors.json needs a 180hz and an oled alias, two different displays" >&2
    exit 2
fi
hz=$($jq -r --arg p "$path" '.targets[] | select(.device_path == $p) | .refresh | (.numerator / .denominator + 0.5) | floor' "$displays")
case "$hz" in '' | *[!0-9]*) echo "the 180hz display isn't in displays.json" >&2 && exit 2 ;; esac
stamp=$(date -u +%Y%m%d-%H%M%S)
out=.dogfood/evening/testbed-$stamp
mkdir -p "$out" || exit 1
bin='C:\kairo\bin\current'

# job NAME MAX_SECONDS PROGRAM ARG...: writes $out/NAME.json, id tb-<stamp>-NAME
job() {
    local name=$1 max=$2 program=$3
    shift 3
    $jq -cn --arg id "tb-$stamp-$name" --argjson max "$max" --arg program "$bin\\$program" \
        '{id: $id, cmd: ([$program] + $ARGS.positional), cwd: "C:\\kairo\\logs", max_seconds: $max,
          abort_on_input: true, window: "hidden"}' --args -- "$@" >"$out/$name.json"
}

# Runs row NAME with the testbed's ARGs, then has kairo-verify judge its log.
row() {
    local name=$1 max=60 log rc judged
    shift
    case " $only " in "  " | *" $name "*) ;; *) return 0 ;; esac
    # Up to 205 s after the last input before Windows gives a window the front, and 10 s of asking.
    case "$name" in front-* | exclusive-*) max=290 ;; esac
    log="tb-$stamp-$name.testbed.log"
    job "$name" "$max" testbed.exe --monitor "$path" --seconds 20 --log "$log" "$@"
    $pc run "$out/$name.json" --force >"$out/$name.txt" 2>&1
    rc=$?
    job "$name-judge" 20 kairo-verify.exe log "$log"
    $pc run "$out/$name-judge.json" --force >"$out/$name-judge.txt" 2>&1
    judged=$(sed -n 's/^ *"exit_code": \([0-9]*\).*/\1/p' "$out/$name-judge.txt" | head -1)
    case "$judged" in
    0) passed="$passed $name" judged=PASS ;;
    1) failed="$failed $name" judged=FAIL ;;
    *) unjudged="$unjudged $name" judged="NOT JUDGED (${judged:-no result})" ;;
    esac
    printf '\n== %s: %s (pc run %s)\n' "$name" "$judged" "$rc"
    grep -hE '^ *(ok|FAIL|testbed)|^error|^ *"reason"|stopped' "$out/$name.txt" "$out/$name-judge.txt" |
        grep -v '"exited"' | cut -c1-200 | head -12
}

only="$*" passed='' failed='' unjudged=''
echo "180hz alias: $hz Hz; results in $out"
[ $((hz % 3)) -ne 0 ] || row vsync-third --mode borderless --topmost --fps $((hz / 3))
[ $((hz % 2)) -ne 0 ] || row vsync-half --mode borderless --topmost --fps $((hz / 2))
row vsync-full --mode borderless --topmost --fps "$hz"
[ $((hz % 3)) -ne 0 ] || row windowed-third --mode windowed --size 1280x720 --topmost --fps $((hz / 3))
row windowed-full --mode windowed --size 1280x720 --topmost --fps "$hz"
row timer-240 --mode borderless --topmost --pace timer --fps 240
row timer-360 --mode borderless --topmost --pace timer --fps 360
# These two need the foreground, which Windows grants a background program only some minutes after
# the last input; so they come last.
row front-borderless --mode borderless --activate --fps "$hz"
row exclusive-full --mode exclusive --fps "$hz"
printf '\npassed:%s\nfailed:%s\nnot judged:%s\n' "$passed" "$failed" "$unjudged"
[ -z "$failed$unjudged" ]
