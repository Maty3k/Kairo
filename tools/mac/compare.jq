# SPDX-License-Identifier: GPL-3.0-or-later
# What a quick look came to (pc harness compare; docs/research/17-loadgen-bench/README.md section 4.13):
# {code, lines}, the exit code and the text for this terminal.
#
#   jq --slurpfile stats stats.json -f tools/mac/compare.jq harness.json
#
# harness.json is the job's report. stats.json is what remote/harness-compare.ps1 got from pm-stats.ps1
# and ab-stats.ps1 on the PC, or an empty file. The frame rates and losses are theirs; this file compares
# them with the limits below. tools/ci/test_compare.py tests it.
#
# Code 0: recording costs at most 5% of the average frame rate, PLAN's limit for the quick look (M2, SP1).
# 1: it costs more. 3: it can't be judged, and the lines say why: a doubt is never read as "fine".

def limit: 5;

# A run's length. A rehearsal with shorter ones, or with FFmpeg's own picture, never gives a verdict.
def full_length: 60;

# "About 60" new pictures a second: 95% of them.
def enough_pictures: 57;

def fixed: # two decimals, always
  (. * 100 | round) as $n
  | (if $n < 0 then "-" else "" end) + ($n | fabs / 100 | floor | tostring) + "."
    + ("0" + ($n | fabs | . % 100 | tostring) | .[-2:]);
def percent: "\(fixed)%";
def pad($width): . + " " * ($width - length);
def mean: add / length;
def spread: 100 * (max - min) / mean; # how far runs of one kind differ, in % of their mean

# The share of the time that the graphics card was busy with the game's own frames, or null.
def busy: if (.gpu_busy_ms // 0) > 0 then .gpu_busy_ms * .avg_fps / 1000 else null end;

# Why a run's recording of $seconds can't be used, if so (the bench's rules, section 4.7).
def unusable($seconds):
  if .stats == null then .error // "it has no statistics"
  elif .stats.bad_rows > 0 then "\(.stats.bad_rows) lines of its recording are broken"
  elif (.stats.duration_s - $seconds | fabs) > 1 then "its recording holds \(.stats.duration_s | fixed) s of frames, not \($seconds)"
  elif (.stats.frame_types // {} | keys - ["Application"]) != [] then "some frames aren't the game's own (\(.stats.frame_types | keys - ["Application"] | join(", "))): turn frame generation off"
  else empty end;

# Why the runs of the game alone ($hz: the screen's refresh rate) don't show its full speed, if so. Something
# held the game back, so recording could use time that the game leaves free, and the loss would look small.
# - The graphics card must have been the limit: busy with the game's frames for at least 90% of the time, busy
#   ms per frame x frames per second / 1000, the bench's own line (section 4.7). Under a frame cap, VSync
#   or AMD's Chill the card waits, and with a slow CPU too.
# - The frame rate must not sit at the refresh rate, within 1%.
# - A game that lowers its resolution to hold a cap keeps the card busy. But then all three averages are that
#   cap, within 0.3%: a game that runs free doesn't meet the same round number three times.
def held_back($hz):
  map(.stats) as $alone
  | (if any($alone[]; busy == null) then "PresentMon couldn't tell how busy the graphics card was, so a frame cap would go unseen"
     elif any($alone[]; busy < 0.9) then "the graphics card was busy only \($alone | map(busy) | min * 100 | percent) of the time without recording: a frame cap, VSync or the CPU held the game back"
     else empty end),
    (if $hz != null and any($alone[]; .avg_fps / $hz - 1 | fabs <= 0.01) then "the game ran at the screen's refresh rate, \($hz | fixed) Hz: VSync or a frame cap is still on"
     else first((30, 60, 90, 120, 144, 165, 240) as $cap
       | select(all($alone[]; .avg_fps / $cap - 1 | fabs <= 0.003))
       | "the game ran at \($cap) fps in every run without recording: that looks like a frame cap") // empty end);

# How often each present mode was used, over a kind's three runs together: {mode: share}.
def modes:
  reduce (.[].stats.present_modes | to_entries[]) as $m ({}; .[$m.key] += $m.value)
  | add as $all | map_values(. / $all);
def main_mode: to_entries | max_by(.value);

# Whether recording changed how the game reaches the screen (section 5.2's rule): another main mode, the same
# one in at least 1 point less of the frames, or a new one in 1% or more.
def mode_line($alone; $recorded):
  ($alone | modes) as $a | ($recorded | modes) as $b
  | ($a | main_mode) as $was | ($b | main_mode) as $is
  | if $was.key != $is.key or $is.value < $was.value - 0.01
      or any($b | to_entries[]; .value >= 0.01 and ($a[.key] == null))
    then "present mode: CHANGED by recording: \($was.key) in \($was.value * 100 | percent) of the frames without, \($is.key) in \($is.value * 100 | percent) with"
    else "present mode: the same without and with recording" end;

. as $report
| ($stats[0] // {}) as $s
| .request as $asked
| [.runs[] | select(.outcome == "ok") | .files as $files
    | . + ([$s.runs // [] | .[] | select(.run == $files)][0] // {error: "its recording wasn't read"})] as $runs
| ($runs | map({key: "\(.n)", value: .}) | from_entries) as $by
| [.plan.pairs[] | map($by["\(.)"])] as $pairs
| (.scene.refresh_mhz // null | if . == null then null else . / 1000 end) as $hz

# What can't be used, then what the whole can't show.
| [ (if .exit_code != 0 then "the job didn't finish: \(.reason)" else empty end),
    (if $asked.picture != "game" or $asked.seconds != full_length then "this was a rehearsal: a real one records the game, \(full_length) s a run" else empty end),
    ($runs[] | .n as $n | unusable($asked.seconds) | "run \($n) can't be used: \(.)") ] as $first
| ($pairs | all(all(. != null)) and length == 3) as $whole
| ($first + if $first == [] and ($whole | not) then ["a pair of runs is missing"] else [] end) as $first
| ($pairs | map(.[0])) as $alone
| ($pairs | map(.[1])) as $recorded
| ($whole and all($runs[]; .stats != null)) as $numbers
| (if $numbers then [($alone | map(.stats.avg_fps) | spread), ($recorded | map(.stats.avg_fps) | spread)] | max else null end) as $noise
| $s.ab.loss_pct as $loss
| [ if $numbers then
      ($alone | held_back($hz)),
      ($recorded[] | select((.capture.delivery.new_per_second // 0) < enough_pictures or (.capture.encoded_per_second // 0) < enough_pictures)
        | "run \(.n)'s recording got \([.capture.delivery.new_per_second // 0, .capture.encoded_per_second // 0] | min | fixed) new pictures a second, not 60"
          + if .stats.avg_fps < 60 then ": the game itself drew \(.stats.avg_fps | fixed), so lower its settings" else "" end),
      (if $loss == null then "ab-stats gave no result: \($s.error // "no reason")"
       elif ([$loss, 0] | max) - limit | fabs < $noise then "runs of the same kind differ by \($noise | percent), and the loss is no further than that from the \(limit)% line: stand still where nothing moves, or use a benchmark loop"
       else empty end)
    else empty end ] as $second
| ($first + $second) as $why
| (if $why != [] then 3 elif $loss <= limit then 0 else 1 end) as $code
| {code: $code,
   lines: [
     ($runs[] | . as $run
       | "run \(.n) \(if .condition == "a" then "without" else "with   " end)  "
         + if .stats == null then "no numbers: \(.error // "it has no statistics")"
           else "\(.stats.avg_fps | fixed | pad(7)) fps  1% low \(.stats.low1_fps | fixed | pad(7))"
             + "  card busy \(.stats | busy | if . == null then "?" else . * 100 | round | "\(.)%" end | pad(4))"
             + "  \(.stats.present_modes | if . == null or . == {} then "?" else main_mode.key end)"
             + (if (.stats.long_frames // 0) > 0 then "  frames over 250 ms: \(.stats.long_frames)" else "" end) end),
     (if $numbers then
       "loss of each pair: " + ($report.plan.pairs | to_entries | map("\(.value[0])-\(.value[1]) "
         + ($pairs[.key] | 100 * (.[0].stats.avg_fps - .[1].stats.avg_fps) / .[0].stats.avg_fps | percent)) | join(", ")),
       (if $loss != null then
         "recording costs \($loss | percent) of the average frame rate"
           + (if $s.low1_loss_pct != null then ", and \($s.low1_loss_pct | percent) of the 1% lows" else "" end)
           + ". Three pairs can show a large loss, but they can't prove a small one (95% interval of the first: \($s.ab.ci_lo | fixed) to \($s.ab.ci_hi | percent))",
         (if $code == 0 and $noise > ([$loss, 0] | max) then "runs of the same kind differ by \($noise | percent), more than this loss: read it as small, not as an exact number" else empty end)
        else empty end),
       mode_line($alone; $recorded)
      else empty end),
     ($runs | map(.capture.delivery // empty) | if . == [] then empty else
       "the recordings got \(map(.new_per_second | fixed) | join(", ")) new pictures a second: Windows delivered \(map(.delivered) | add), of which \(map(.dropped) | add) weren't needed, and \(map(.duplicated) | add) of the \(map(.encoded) | add) encoded are repeats" end),
     (if .repeats > 0 then "done again: " + ([.runs[] | select(.outcome != "ok") | "run \(.n) (\(.outcome | gsub("_"; " ")))"] | join(", ")) else empty end),
     (if .scene.hdr // false then "note: that screen is in HDR. The engine will also turn each picture into SDR on the card, which isn't in this number" else empty end),
     (if any(.runs[]; .capture.border // false) then "note: Windows kept its yellow border around the game while it was recorded" else empty end),
     (if .tones != [] and all(.tones[]; . != 0) then "note: no beep could be played" else empty end),
     ($why[1:][] | "also: \(.)"),
     (if $code == 0 then "VERDICT: at most \(limit)%: fine for a quick look"
      elif $code == 1 then "VERDICT: more than \(limit)%: too much. Next, the other --target (this was the \($asked.target)); then it is the owner's decision (PLAN, SP1)"
      else "VERDICT: can't be judged: \($why[0])" end)
     | gsub("[[:cntrl:]]"; " ")]}
