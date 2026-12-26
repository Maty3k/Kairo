// SPDX-License-Identifier: GPL-3.0-or-later
//! `corpus check --ffprobe` (docs/research/16-verify-testbed/README.md §6.1): the PC's
//! cross-check of Kairo's own MP4 parser against FFmpeg's demuxer. For each clip ffprobe lists
//! every packet's pts, dts and key flag and each stream's fields, and they are compared with
//! what the parser read from the sample tables and the H.264 headers. A difference is a warning
//! in the corpus report, never a failure: the checks judge the clips by the parser alone
//! (README §2 item 3), and this only asks whether FFmpeg reads the same file.
//!
//! ffprobe is spawned, never linked, and only a `dev-tools` build has the flag, so it never
//! ships (M1:70); on the PC it is the pinned build's `ffprobe.exe`. It runs in the clip's folder
//! on `file:<name>` with only the `file` protocol, so neither its JSON nor its messages name a
//! folder, and the last message line it prints is kept with any path taken out.
//!
//! What FFmpeg's demuxer does that is expected here, as ffprobe n9.0.2, the pinned version, shows
//! on the Mac's VideoToolbox corpus: it ignores the edit lists when asked to (`-ignore_editlist
//! 1`, as the parser's timing does); it moves a stream's dts down by its most negative composition
//! offset, so that no pts comes before its dts; a stream's `duration_ts` is the smaller of
//! `mdhd`'s duration and the sum of `stts`; its `default` disposition is the track's enabled flag;
//! and its colour is `colr`'s before the SPS VUI's (`colour`). ffprobe gives every field compared
//! here on every clip of that corpus, so one it leaves out is a difference like any other.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Serialize;
use serde_json::Value;

use crate::Clip;
use crate::h264;
use crate::mp4::tracks::{Colr, SampleEntry, Track};

/// The most of ffprobe's JSON read: a 30 s clip's packets take about a megabyte.
const OUTPUT_MAX: u64 = 256 << 20;

/// The differences listed per clip; the rest are only counted.
pub const MAX_LISTED: usize = 20;

/// What ffprobe is asked for: the stream fields compared here and every packet's stream, pts,
/// dts and flags. Nothing that names a folder (no `format` section).
pub const ENTRIES: &str = "stream=index,id,codec_type,codec_name,profile,level,width,height,\
pix_fmt,color_range,color_space,color_transfer,color_primaries,time_base,nb_frames,duration_ts,\
sample_rate,channels:stream_disposition=default:stream_tags=handler_name:\
packet=stream_index,pts,dts,flags";

/// ffprobe's arguments for the clip `name`, in the folder it runs in.
pub fn args(name: &str) -> Vec<String> {
    let mut args: Vec<String> = [
        "-v",
        "error",
        "-hide_banner",
        "-protocol_whitelist",
        "file",
        "-ignore_editlist",
        "1",
        "-show_entries",
        ENTRIES,
        "-of",
        "json",
    ]
    .map(String::from)
    .to_vec();
    // `file:` so that a name like `take:2.mp4` isn't read as a protocol.
    args.push(format!("file:{name}"));
    args
}

/// The ffprobe to spawn: a relative path with a folder in it is taken from the caller's folder,
/// not the clip's, where ffprobe runs; a bare name is looked up on the `PATH`.
pub fn program(ffprobe: &Path) -> PathBuf {
    if ffprobe.is_relative() && ffprobe.components().count() > 1 {
        std::path::absolute(ffprobe).unwrap_or_else(|_| ffprobe.to_path_buf())
    } else {
        ffprobe.to_path_buf()
    }
}

/// The version `ffprobe -version` names: `ffprobe version 8.0.1 Copyright …` gives `8.0.1`. An
/// ffprobe that doesn't start, or doesn't say, is an error.
pub fn version(ffprobe: &Path) -> Result<String, String> {
    let output = super::no_window(Command::new(program(ffprobe)).arg("-version"))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| format!("ffprobe didn't start: {e}"))?;
    if !output.status.success() {
        return Err(format!("ffprobe -version ended with {}", output.status));
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .and_then(parse_version)
        .ok_or_else(|| "ffprobe -version named no version".to_owned())
}

/// The version in `ffprobe -version`'s first line.
pub(crate) fn parse_version(first_line: &str) -> Option<String> {
    first_line
        .strip_prefix("ffprobe version ")?
        .split_whitespace()
        .next()
        .map(str::to_owned)
}

/// A message line with the clip's folder, the program's path and any other path taken out,
/// `file:` URLs' included.
pub(crate) fn sanitize(line: &str, paths: &[&Path]) -> String {
    let mut text: String = line
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(300)
        .collect();
    for path in paths {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        if let Some(path) = path.to_str().filter(|p| p.len() > 1) {
            text = text.replace(path, "…");
        }
    }
    text.split(' ')
        .map(|word| {
            let bare = word.strip_prefix("file:").unwrap_or(word);
            if crate::decode::cli::looks_like_path(bare) {
                "…"
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// ffprobe's JSON for `clip`, run in the clip's folder; or why there is none, with ffprobe's
/// last message line, paths taken out.
pub fn probe(ffprobe: &Path, clip: &Path) -> Result<String, String> {
    let name = clip
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("the clip's name isn't UTF-8")?;
    let folder = clip
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let program = program(ffprobe);
    let mut child = super::no_window(Command::new(&program).current_dir(&folder))
        .args(args(name))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ffprobe didn't start: {e}"))?;
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("ffprobe's pipes".to_owned());
    };
    // Its messages are drained on their own thread, keeping the last line, so a full stderr
    // pipe can't stall it.
    let messages = std::thread::spawn(move || {
        let mut last = String::new();
        for line in BufReader::new(stderr).split(b'\n') {
            let Ok(line) = line else { break };
            let text = String::from_utf8_lossy(&line);
            if !text.trim().is_empty() {
                last = text.into_owned();
            }
        }
        last
    });
    let mut json = Vec::new();
    let read = stdout.take(OUTPUT_MAX + 1).read_to_end(&mut json);
    let too_big = json.len() as u64 > OUTPUT_MAX;
    if too_big || read.is_err() {
        let _ = child.kill();
    }
    let status = child.wait();
    let last = sanitize(
        &messages.join().unwrap_or_default(),
        &[folder.as_path(), program.as_path()],
    );
    let said = if last.is_empty() {
        String::new()
    } else {
        format!(": {last}")
    };
    if too_big {
        return Err("ffprobe's output is larger than 256 MiB".to_owned());
    }
    read.map_err(|e| format!("ffprobe's output: {e}"))?;
    match status {
        Ok(status) if status.success() => Ok(String::from_utf8_lossy(&json).into_owned()),
        Ok(status) => Err(format!("ffprobe ended with {status}{said}")),
        Err(e) => Err(format!("ffprobe: {e}")),
    }
}

/// How one clip's parse compares with ffprobe's.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CrossCheck {
    /// The clip's file name.
    pub file: String,
    /// The streams ffprobe listed.
    pub streams: usize,
    /// The packets ffprobe listed.
    pub packets: usize,
    /// The first [`MAX_LISTED`] differences.
    pub differences: Vec<String>,
    /// How many differences there were in all.
    pub differences_total: usize,
    /// Why nothing could be compared: ffprobe failed, or its output didn't read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CrossCheck {
    /// A clip that couldn't be compared, and why.
    pub fn failed(file: &str, why: String) -> CrossCheck {
        CrossCheck {
            file: file.to_owned(),
            streams: 0,
            packets: 0,
            differences: Vec::new(),
            differences_total: 0,
            error: Some(why),
        }
    }

    /// Whether ffprobe read the clip as the parser did.
    pub fn agrees(&self) -> bool {
        self.error.is_none() && self.differences_total == 0
    }

    fn differ(&mut self, text: String) {
        self.differences_total += 1;
        if self.differences.len() < MAX_LISTED {
            self.differences.push(text);
        }
    }
}

/// A number that ffprobe's JSON gives as a number or as a string of one.
fn number(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// FFmpeg's name for H.264 profile `idc` with `constraints`, where it is certain.
fn profile_name(idc: u8, constraints: u8) -> Option<&'static str> {
    Some(match idc {
        66 if constraints & 0x40 != 0 => "Constrained Baseline",
        66 => "Baseline",
        77 => "Main",
        88 => "Extended",
        100 => "High",
        _ => return None,
    })
}

/// FFmpeg's names for colour primaries, transfer and matrix code points (H.273).
fn colour_names(primaries: u16, transfer: u16, matrix: u16) -> [Option<&'static str>; 3] {
    let primaries = match primaries {
        1 => Some("bt709"),
        5 => Some("bt470bg"),
        6 => Some("smpte170m"),
        7 => Some("smpte240m"),
        9 => Some("bt2020"),
        _ => None,
    };
    let transfer = match transfer {
        1 => Some("bt709"),
        6 => Some("smpte170m"),
        7 => Some("smpte240m"),
        8 => Some("linear"),
        13 => Some("iec61966-2-1"),
        14 => Some("bt2020-10"),
        15 => Some("bt2020-12"),
        16 => Some("smpte2084"),
        18 => Some("arib-std-b67"),
        _ => None,
    };
    let matrix = match matrix {
        0 => Some("gbr"),
        1 => Some("bt709"),
        5 => Some("bt470bg"),
        6 => Some("smpte170m"),
        7 => Some("smpte240m"),
        9 => Some("bt2020nc"),
        10 => Some("bt2020c"),
        _ => None,
    };
    [primaries, transfer, matrix]
}

/// The colour FFmpeg 9 gives an H.264 track: the code points of its primaries, transfer and
/// matrix, and whether its range is full, `None` where neither `colr` nor the SPS VUI says.
///
/// `parameters_from_context` in its `libavformat/demux.c` puts the container's values back over
/// those the decoder took from the SPS:
/// 1. `colr`'s three codes together, if any of them is specified (not 2);
/// 2. its range flag, which an `nclx` box always has, whatever its codes;
/// 3. the VUI's for what `colr` leaves open.
///
/// So a clip whose `colr` says 6/6/6 over a VUI of 1/1/1 (`colr.mp4`) reads smpte170m. ffprobe
/// 8.0.1 had it the other way round, bt709 from the VUI, and disagrees with this on that clip.
fn colour(vui: &h264::Vui, colr: &[Colr]) -> (Option<[u16; 3]>, Option<bool>) {
    let nclx = colr.iter().rev().find_map(|c| match *c {
        Colr::Nclx {
            primaries,
            transfer,
            matrix,
            full_range,
            ..
        } => Some(([primaries, transfer, matrix], full_range)),
        Colr::Other(_) => None,
    });
    let codes = nclx
        .map(|(codes, _)| codes)
        .filter(|codes| codes.iter().any(|&c| c != 2))
        .or(vui.colour.map(|(p, t, m)| [p, t, m].map(u16::from)));
    (codes, nclx.map(|(_, full)| full).or(vui.full_range))
}

/// What the parser read of one track, in ffprobe's terms.
#[derive(Debug, Default)]
struct Want {
    fields: Vec<(&'static str, String)>,
}

impl Want {
    fn set(&mut self, field: &'static str, value: impl ToString) {
        self.fields.push((field, value.to_string()));
    }
}

/// The stream fields the parser read for `track`, the clip's `index`th.
fn stream_fields(clip: &Clip, index: usize, track: &Track) -> Want {
    let mut want = Want::default();
    let handler = track.handler().map(|h| h.0);
    match handler {
        Some(kind) if kind == *b"vide" => want.set("codec_type", "video"),
        Some(kind) if kind == *b"soun" => want.set("codec_type", "audio"),
        _ => {}
    }
    if let Some(tkhd) = track.tkhd {
        want.set("id", format!("0x{:x}", tkhd.track_id));
        want.set("disposition.default", tkhd.flags & 1);
    }
    if let Some(mdhd) = track.mdhd {
        want.set("time_base", format!("1/{}", mdhd.timescale));
        want.set("duration_ts", mdhd.duration.min(track.stts_duration()));
    }
    want.set("nb_frames", track.sizes.len());
    if let Some(name) = track.hdlr.as_ref().map(|h| h.name.as_str()) {
        want.set("tags.handler_name", name);
    }
    match track.entries.first() {
        Some(SampleEntry::Visual { kind, colr, .. }) if kind.0 == *b"avc1" => {
            want.set("codec_name", "h264");
            // The H.264 fields are the clip's video track's: its avcC SPS.
            let sps = (clip.video == Some(index))
                .then(|| clip.avcc.as_ref()?.sps.first())
                .flatten()
                .and_then(|n| h264::parse_sps(n));
            if let Some(sps) = sps {
                want.set("width", sps.width);
                want.set("height", sps.height);
                want.set("level", sps.level_idc);
                if let Some(name) = profile_name(sps.profile_idc, sps.constraint_flags) {
                    want.set("profile", name);
                }
                if sps.chroma_format_idc == 1
                    && !sps.separate_colour_plane
                    && (sps.bit_depth_luma, sps.bit_depth_chroma) == (8, 8)
                {
                    want.set("pix_fmt", "yuv420p");
                }
                let (codes, full_range) = colour(&sps.vui.unwrap_or_default(), colr);
                if let Some([p, t, m]) = codes {
                    let [p, t, m] = colour_names(p, t, m);
                    for (field, name) in [
                        ("color_primaries", p),
                        ("color_transfer", t),
                        ("color_space", m),
                    ] {
                        if let Some(name) = name {
                            want.set(field, name);
                        }
                    }
                }
                if let Some(full) = full_range {
                    want.set("color_range", if full { "pc" } else { "tv" });
                }
            }
        }
        Some(SampleEntry::Audio {
            kind,
            channels,
            sample_rate,
            ..
        }) if kind.0 == *b"mp4a" => {
            want.set("codec_name", "aac");
            want.set("sample_rate", sample_rate);
            want.set("channels", channels);
        }
        _ => {}
    }
    want
}

/// ffprobe's value for `field`: `a.b` reaches into the object `a`.
fn got(stream: &Value, field: &str) -> Option<String> {
    let value = match field.split_once('.') {
        Some((outer, inner)) => stream.get(outer)?.get(inner)?,
        None => stream.get(field)?,
    };
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// One packet as the parser lays it out: decode time, presentation time and whether it is a
/// sync sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Packet {
    dts: i64,
    pts: i64,
    key: bool,
}

/// The parser's packets of `track`, and the dts shift FFmpeg applies to them: its most negative
/// composition offset, so no pts comes before its dts. `None` where the tables overflow.
fn packets(track: &Track) -> Option<(Vec<Packet>, i64)> {
    let offsets: Vec<i64> = match &track.ctts {
        Some(runs) => runs
            .iter()
            .flat_map(|&(count, offset)| std::iter::repeat_n(offset, count as usize))
            .collect(),
        None => Vec::new(),
    };
    let shift = offsets
        .iter()
        .copied()
        .min()
        .unwrap_or(0)
        .min(0)
        .checked_neg()?;
    let sync: Option<BTreeSet<u32>> = track.stss.as_ref().map(|s| s.iter().copied().collect());
    let mut dts: i64 = 0;
    let mut out = Vec::with_capacity(track.sizes.len());
    for (i, delta) in track.deltas().enumerate() {
        let offset = offsets.get(i).copied().unwrap_or(0);
        let number = u32::try_from(i + 1).ok()?;
        out.push(Packet {
            dts,
            pts: dts.checked_add(offset)?,
            key: sync.as_ref().is_none_or(|s| s.contains(&number)),
        });
        dts = dts.checked_add(i64::from(delta))?;
    }
    Some((out, shift))
}

/// One kind of packet field that differs: how many packets, and the first.
#[derive(Default)]
struct Mismatch {
    count: usize,
    first: Option<(usize, String, String)>,
}

impl Mismatch {
    fn note(&mut self, packet: usize, ours: impl ToString, theirs: impl ToString) {
        self.count += 1;
        if self.first.is_none() {
            self.first = Some((packet, ours.to_string(), theirs.to_string()));
        }
    }
}

/// Compares the packets of stream `index` (`theirs`, ffprobe's, in file order) with the
/// parser's for `track`.
fn compare_packets(index: usize, track: &Track, theirs: &[&Value], out: &mut CrossCheck) {
    let Some((ours, shift)) = packets(track) else {
        out.differ(format!("stream {index}: the parser's timestamps overflow"));
        return;
    };
    if ours.len() != theirs.len() {
        out.differ(format!(
            "stream {index}: ffprobe lists {} packets, the parser {}",
            theirs.len(),
            ours.len()
        ));
    }
    let (mut pts, mut dts, mut key) = (
        Mismatch::default(),
        Mismatch::default(),
        Mismatch::default(),
    );
    for (i, (p, value)) in ours.iter().zip(theirs).enumerate() {
        let their_pts = number(value.get("pts"));
        let their_dts = number(value.get("dts"));
        if their_pts != Some(p.pts) {
            pts.note(
                i,
                p.pts,
                their_pts.map_or("none".to_owned(), |v| v.to_string()),
            );
        }
        let want_dts = p.dts - shift;
        if their_dts != Some(want_dts) {
            dts.note(
                i,
                want_dts,
                their_dts.map_or("none".to_owned(), |v| v.to_string()),
            );
        }
        let their_key = value
            .get("flags")
            .and_then(Value::as_str)
            .map(|f| f.starts_with('K'));
        if their_key != Some(p.key) {
            key.note(
                i,
                p.key,
                their_key.map_or("none".to_owned(), |v| v.to_string()),
            );
        }
    }
    let compared = ours.len().min(theirs.len());
    let shown = if shift > 0 {
        format!(" (after the {shift}-tick shift)")
    } else {
        String::new()
    };
    for (name, mismatch, extra) in [
        ("pts", pts, String::new()),
        ("dts", dts, shown),
        ("key flag", key, String::new()),
    ] {
        if let Some((at, ours, theirs)) = mismatch.first {
            out.differ(format!(
                "stream {index}: the {name} of {} of {compared} packets differs, first packet {at}: the parser's {ours}{extra}, ffprobe's {theirs}",
                mismatch.count,
            ));
        }
    }
}

/// Compares `clip`'s parse with ffprobe's JSON for it, `json`.
pub fn compare(file: &str, clip: &Clip, json: &str) -> CrossCheck {
    let doc: Value = match serde_json::from_str(json) {
        Ok(doc) => doc,
        Err(e) => return CrossCheck::failed(file, format!("ffprobe's output isn't JSON: {e}")),
    };
    let (Some(streams), Some(packets)) = (
        doc.get("streams").and_then(Value::as_array),
        doc.get("packets").and_then(Value::as_array),
    ) else {
        return CrossCheck::failed(
            file,
            "ffprobe's JSON lists no streams or packets".to_owned(),
        );
    };
    let Some(movie) = clip.movie.as_ref() else {
        return CrossCheck::failed(file, "the parser read no movie".to_owned());
    };
    let mut out = CrossCheck {
        file: file.to_owned(),
        streams: streams.len(),
        packets: packets.len(),
        differences: Vec::new(),
        differences_total: 0,
        error: None,
    };
    if streams.len() != movie.tracks.len() {
        out.differ(format!(
            "ffprobe lists {} streams, the parser {} tracks",
            streams.len(),
            movie.tracks.len()
        ));
    }
    let mut by_stream: BTreeMap<i64, Vec<&Value>> = BTreeMap::new();
    for packet in packets {
        match number(packet.get("stream_index")) {
            Some(index) => by_stream.entry(index).or_default().push(packet),
            None => out.differ("ffprobe lists a packet without a stream".to_owned()),
        }
    }
    for (index, track) in movie.tracks.iter().enumerate() {
        let position = i64::try_from(index).unwrap_or(i64::MAX);
        let Some(stream) = streams
            .iter()
            .find(|s| number(s.get("index")) == Some(position))
        else {
            out.differ(format!("stream {index}: not in ffprobe's list"));
            continue;
        };
        for (field, ours) in stream_fields(clip, index, track).fields {
            match got(stream, field) {
                Some(theirs) if theirs == ours => {}
                Some(theirs) => out.differ(format!(
                    "stream {index}: {field} is {ours} to the parser, {theirs} to ffprobe"
                )),
                None => out.differ(format!(
                    "stream {index}: {field} is {ours} to the parser, ffprobe gives none"
                )),
            }
        }
        let theirs = by_stream.get(&position).map_or(&[][..], Vec::as_slice);
        compare_packets(index, track, theirs, &mut out);
    }
    for index in by_stream.keys() {
        if !usize::try_from(*index).is_ok_and(|i| i < movie.tracks.len()) {
            out.differ(format!(
                "ffprobe lists packets of stream {index}, which the parser hasn't"
            ));
        }
    }
    out
}
