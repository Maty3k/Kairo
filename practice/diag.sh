#!/bin/bash
# What PresentMon and FFmpeg's graphics-card chains do on a machine without a graphics card. Throwaway.
set -u
W=$(cygpath -u "$RUNNER_TEMP")/diag
mkdir -p "$W" /c/kairo/logs
cd "$W" || exit 1
H=$(cygpath -u "$GITHUB_WORKSPACE")/target/release
PM=$(cygpath -u "$PRESENTMON")
FF=$(cygpath -u "$FFMPEG_DIR")/bin/ffmpeg.exe
"$H/kairo-harness.exe" displays --out displays.json
screen=$(jq -r '.targets[0].device_path' displays.json | tr -d '\r')
/c/Windows/System32/whoami.exe /groups | grep -i 'performance\|mandatory\|S-1-5-32-544'
"$PM" --help >help.out 2>&1
iconv -f UTF-16LE -t UTF-8 help.out 2>/dev/null | head -80

game() { # game ARGS...: the testbed, until it shows its window
    rm -f game.log ready.json
    "$H/testbed.exe" --monitor "$screen" --beep off --seconds 200 --log game.log --ready ready.json "$@" >game.out 2>&1 </dev/null &
    for _ in $(seq 1 230); do
        grep -q '^e ready' game.log 2>/dev/null && break
        kill -0 $! 2>/dev/null || break
        sleep 1
    done
    pid=$(MSYS_NO_PATHCONV=1 tasklist /FI "IMAGENAME eq testbed.exe" /NH /FO CSV | head -1 | cut -d'"' -f4)
    echo "##### testbed $*: pid $pid, $(grep '^e ' game.log | tr '\n\r' '  ') $(tr -d '\r\n' <ready.json 2>/dev/null)"
}
over() { MSYS_NO_PATHCONV=1 taskkill /F /IM testbed.exe >/dev/null 2>&1; wait; }

mon() { # mon NAME ARGS...: five seconds of PresentMon
    local name=$1
    shift
    rm -f "$name".*
    "$PM" --session_name KairoBench --stop_existing_session --delay 1 --timed 5 --terminate_after_timed \
        --no_console_stats --qpc_time --output_file "$name.csv" "$@" >"$name.out" 2>"$name.err"
    echo "== $name ($*): exit $?, $([ -f "$name.csv" ] && wc -l <"$name.csv" || echo no) lines; $(iconv -f UTF-16LE -t UTF-8 "$name.err" 2>/dev/null | tr '\r\n' '  ')"
    [ ! -f "$name.csv" ] || awk -F, 'NR == 1 { for (i = 1; i <= NF; i++) h[$i] = i; next }
        { n[$h["Application"] " " $h["PresentRuntime"] " " $h["PresentMode"]]++ }
        END { for (k in n) print "   " n[k] " rows: " k }' "$name.csv"
}

for mode in "--mode borderless --activate --pace timer --fps 100" "--mode borderless --activate --pace vsync" \
    "--mode windowed --activate --pace timer --fps 100" "--mode exclusive --pace vsync"; do
    # shellcheck disable=SC2086
    game $mode
    mon all
    mon ours --process_id "$pid" --track_frame_type --track_gpu_video --no_track_input
    head -2 ours.csv 2>/dev/null
    mon plain --process_id "$pid"
    mon nodisplay --process_id "$pid" --no_track_gpu --no_track_display --no_track_input
    head -3 nodisplay.csv 2>/dev/null
    over
done

ff() { # ff NAME ARGS...
    local name=$1
    shift
    timeout 40 "$FF" -hide_banner -nostdin -loglevel verbose -nostats "$@" -f null - >"$name.log" 2>&1
    echo "== $name: exit $?"
    cut -c1-300 "$name.log"
}
game --mode borderless --activate --pace timer --fps 100
hwnd=$(jq -r '.hwnd' ready.json | tr -d '\r')
params=setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv
source="gfxcapture=hwnd=$hwnd:max_framerate=10000000/78125:capture_cursor=0:display_border=0"
ff device -init_hw_device d3d11va=kd:0 -f lavfi -i "color=size=64x64:rate=60:duration=1"
ff chain-mf -init_hw_device d3d11va=kd:0 -filter_hw_device kd -filter_complex \
    "$source,fps=60,scale_d3d11=width=1920:height=1080:format=nv12,$params[v]" -map "[v]" -t 3 -fps_mode cfr -r 60 \
    -pix_fmt d3d11 -c:v h264_mf -hw_encoding 1 -rate_control pc_vbr -scenario camera_record -b:v 25M -maxrate 40M -bufsize 40M -g 60 -bf 0 -profile:v 100
ff chain-amf -init_hw_device d3d11va=kd:0 -filter_hw_device kd -filter_complex \
    "$source,fps=60,scale_d3d11=width=1920:height=1080:format=nv12,$params[v]" -map "[v]" -t 3 -fps_mode cfr -r 60 \
    -pix_fmt d3d11 -c:v h264_amf -usage transcoding -b:v 25M
ff capture-own-device -filter_complex "$source,fps=60,hwdownload,format=bgra,scale=1920:1080,format=nv12[v]" -map "[v]" -t 3 \
    -c:v h264_mf -hw_encoding 0 -b:v 25M
ff capture-scaled-no-encoder -filter_complex "$source,fps=60,scale_d3d11=width=1920:height=1080:format=nv12,hwdownload,format=nv12[v]" -map "[v]" -t 3 \
    -c:v h264_mf -hw_encoding 0 -b:v 25M
over
