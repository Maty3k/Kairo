# kairo-verify, the testbed and the voice-tone process: design (M1), final

> **About this folder.** M1's instruments are built from this design (docs/milestones/M1.md). It was written on 2026-10-24 by four research notes, a synthesis and three critiques; the notes are kept beside it (`requirements.md`, `container.md`, `signals.md`, `architecture.md`). The experiments behind the **[Mac]** labels, their clips and the critiques' scripts ran in the Mac's scratch folder and are **not** in the repo: paths such as `signals/…`, `container/…`, `exp-…/`, `design-scripts/…` or `critique-…/` name those files. Line numbers cite the repo as it was at 21f0770.

*2026-10-24 · Written against `main` at 21f0770. Nothing in the repo was changed. This merges four research notes in this folder (`requirements.md`, `container.md`, `signals.md`, `architecture.md`), settles where they disagree, and applies three critiques (feasibility, completeness, rules). "Changes after critique" at the end lists each issue and what changed. Claude implements from it; the owner can skim §1, §2 and §11.*

**Citation keys.**

| Key | File |
|---|---|
| `CL:n` | CLAUDE.md |
| `PLAN:n` | docs/PLAN.md |
| `M0:n`, `M1:n` | docs/milestones/M0.md, M1.md |
| `CB:n` | docs/research/15-implementation-cookbook.md |
| `R06`, `R08`, `R09`, `R10`, `R12`, `R13` `:n` | docs/research/NN-*.md |
| `core/x.rs:n` | crates/kairo-core/src/x.rs |
| `devrun/x.rs:n` | crates/kairo-devrun/src/x.rs |
| `ci:n`, `deny:n`, `Cargo:n` | .github/workflows/ci.yml, deny.toml, the workspace Cargo.toml |
| `ff:` | FFmpeg n9.0.2 source (the PC runs BtbN n9.0.2-17), read at github.com/FFmpeg/FFmpeg tag n9.0.2 |
| `MS` | Microsoft Learn: `SetForegroundWindow`, `IDXGISwapChain::SetFullscreenState` and `::Present` (read 2026-10-24) |
| `crit` | the critiques' scripts and clips (Mac scratch, not in the repo) |

**Evidence labels.**
- **[Mac]**: measured on the Mac with Homebrew FFmpeg 8.0.1, using only `h264_videotoolbox`, native `aac` and LGPL filters. These are stand-ins for AMF; details are in the four research notes and `crit`.
- **[Unverified]**: not yet checked. §12 says how each one gets settled.
- **[proposed]**: a threshold Claude chose, to confirm with PC data.
- **[Estimate]**: a planning number, not a measurement.

---

## 1. Goal and scope

**M1 needs these now.**
- **`kairo-verify`** with the plan's full check list (M1:12, PLAN:351). It does all its own analysis without `ffprobe.exe` (M1:56).
- **`testbed.exe`** and the **voice-tone process** (M1:11).
- **Gate 1's good and bad clips** (M1:26).
- **The `pc harness` flow behind gate 2**: testbed, FFmpeg CLI capture, then `kairo-verify`, with a report in under 5 minutes (M1:18, M1:27).
- The testbed is also gate 3's moving content, started together with `wgc-probe` by `kairo-harness probe` (M1:28), SP2's in `kairo-harness sweep` (§8.7), and the target of M0's carried-over fullscreen test (M1:159).
- All of this is instrument work, outside the exit-rule clock (M1:7, M1:104). §10 lists the two edges the owner can veto.

**Later milestones reuse it unchanged.**

| When | Reuse |
|---|---|
| Every media PR | The harness smoke (CL:34, M1:194; §8.7) |
| M2 | SP2 cadence at 360 fps on both monitors (PLAN:428): barcodes on the 180 Hz monitor; on the OLED only the motion pattern runs, so its cadence comes from `wgc-probe` traces and pacer stats. Those traces are `pc harness sweep`'s, on both monitors at each one's own rate (§8.7). SP3 curve levels ±2 codes (PLAN:430); SP8 labels its edit-list clip (PLAN:434) |
| M3 | Task 4 (testbed at 360 fps, 10 min; on the OLED, motion pattern and pacer stats), task 8 (include-tree on the testbed's PID), task 9 (flash vs beep), and the timed gate's "20/20 pass `kairo-verify`" through `--gate m3` (CB:1188–1194, PLAN:446) |
| M4 | "Valid files" checks on real game clips, structure only (PLAN:461) |
| M5 | Harness 500/500, voices absent while voice chat is off, forced DDA (PLAN:473–477) |
| M6 | "Test my setup", which links the library on friends' PCs (PLAN:271); its cadence rules hold at any refresh rate (§2 items 11–12) |
| M7 | `--profile reels`, no voice tone unless ticked, Discord size, "Precise trim ±1 frame" through `export.trim` (PLAN:496) |
| M8 | Soak saves; the crash-dump byte search for barcode bytes and tone samples (PLAN:503) |
| M11 | Win10: no voice tone or cue in T1/T5 before consent (PLAN:523) |
| M13 | Recordings of 5–60 min (PLAN:544) |

**Out of scope here.**
- HEVC and AV1 rules (SP7): `hvc1` and `av01` exit 3 ("cannot evaluate") until then.
- Screenshot checks (M5 G7).
- The real cue sound (M4). A placeholder tests the detector until then.
- The Reinhard variant (SP3).
- What "Test my setup" records (M6).
- `kairo-devrun`'s safety stops (their own M1 item, M1:97, M1:129; a dependency, §10).
- `wgc-probe`, which is on the clock.

---

## 2. Decisions

Each item gives the decision, then the reason and its sources. **Conflict** marks a place where the research notes disagree; it says which one this design follows and why.

### Code and tooling

1. **Six code homes.**
   - **`kairo-core`** gains three pure modules. `testsig` is "pattern v1": layout, barcode codec, bars, ramp, flash, patches, load texture, tone schedule, burst samples, BT.709, PQ and BT.2390. `testbed_log` is the log format. `cadence::steps` is a per-step iterator with `cadence()`'s exact integer rounding (core/cadence.rs:60–111). It takes content in any integer unit per second (100 ns, or testbed frames at the nominal source rate) and any integer output rate, because `FrameRate` has only 30, 60 and 120 (core/timeline.rs:21–28) while exports run at 23–60 fps. A non-integer rate reports `skip`.
     - Why: one source of truth for the testbed, the clip generator and the verifier.
     - Clock: `testsig` and `testbed_log` are instrument code. `cadence.rs` arrived with skeleton PR #10 (343d799), and M1:104 counts "all of the `kairo-core` skeleton's maths". So `steps` lands in PR 1, before the first `wgc-probe` commit, and later edits to it count (§10).
   - **`kairo-verify`**: a library plus a CLI, `#![forbid(unsafe_code)]`.
   - **`kairo-testbed`**: `testbed.exe` and `kairo-tone.exe`.
   - **`kairo-display`**: a Windows library for "monitor by device path, adapter by LUID", shared by the testbed, the harness, loadgen and `wgc-probe` (M1:54, M1:63).
   - **`kairo-harness`**: `kairo-harness.exe`, the PC-side orchestrator (verbs `run`, `corpus`, `probe`, `sweep`, `displays`).
   - **Conflict:** requirements put the harness inside `kairo-testbed`. It gets its own crate because it grows an engine mode in M3 and must not depend on testbed internals.
   - Each new name goes into M1's contract tables, and into PLAN:296–297, in the PR that adds it (M1:50).
2. **The voice-tone process is `kairo-tone.exe`, a second binary of `kairo-testbed`.** It shares the testbed's audio module.
   - **Conflict:** the notes propose `voicetone.exe`, `voice-tone.exe` and `kairo-tone.exe`. The `kairo-` prefix matches the other tools.
   - A mode argument (`beeps`) lets `audio-soak` add `soak` instead of writing `soak-tone.exe`. That is a recommendation only; days on that mode count (M1:59, M1:104).
3. **Decoding.** Every structural check uses Kairo's own pure-Rust MP4, H.264-header and AAC-config parser. Pixels and samples come from linked LGPL FFmpeg (`ffmpeg-next` =9.0.0 and `ffmpeg-sys-next` =9.0.1, safe API only) on Windows. There is also a dev-only CLI-pipe backend (the Mac) and a synthetic backend (tests). Timing always comes from Kairo's own sample tables.
   - The CLI backend and the corpus builder's `ffmpeg` spawner build only with the default `dev-tools` feature, which M6's shipping build turns off, so the shipped tool can't start an arbitrary `ffmpeg`.
   - Audio is decoded at its native channel count, and shared Rust code downmixes (L+R)/2. Both backends then read a −30 dBFS stereo tone as −30; swresample's `-ac 1` read it as −27 [crit].
   - **Conflict:** requirements wanted an `ffmpeg.exe` subprocess only, so nothing is linked in M1. Linking wins for four reasons:
     - CB:1181 lists "Mac `cargo xwin check` of the workspace with `ffmpeg-sys-next` passes" as an M3 prerequisite *outside* the clock, and M1:181 settles "when a workspace crate first links FFmpeg". Linking in an instrument crate keeps that plumbing off M3's 7 counted days.
     - "Test my setup" runs in-process against the app's own DLLs (PLAN:271, PLAN:555).
     - M13's 60-minute files need zero-copy streaming.
     - A pipe re-times frames: a default rawvideo decode duplicates the held first frame [Mac].
   - Why not ffprobe:
     - It reports colour from the SPS VUI even when no `colr` box exists [Mac].
     - It can't see box order, edit lists as written, `alternate_group`, or IDR vs non-IDR I (container.md §8).
     - Its `start_time` is 0 for good, edit-list and misaligned clips alike [Mac].
4. **Own MP4 parser, no crate.** `mp4` 0.14.0 and `re_mp4` lack `colr`. `mp4-atom` 0.16.2 drops duplicate or unknown boxes and had four breaking releases in three months. `mp4parse` is MPL-2.0, which deny:18–28 doesn't allow. A verifier must see the file as written (container.md §3). The parser is about 600–800 lines with zero dependencies.
5. **Three rules apply to every FFmpeg CLI encode** (golden clips, the gate-2 capture). Colour is tagged on the *frames* with `setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv`. AMF gets `-pix_fmt nv12` explicitly. The mux uses `-movflags +faststart -use_editlist 0`.
   - FFmpeg 9.0.2's CLI copies the encoder's colour from each frame (ff: fftools/ffmpeg_enc.c:265–270, `enc_ctx->color_primaries = frame->color_primaries`). `-color_primaries` and `-color_trc` as output options therefore never reach the encoder; on the Mac they wrote VUI 2/2/1 and no `colr` [Mac].
   - `h264_amf` also accepts BGR0, RGB0, BGRA, ARGB and RGBA and converts them inside AMF (ff: amfenc.c:55–72): the DCC-corruption path the NV12-only rule exists to avoid (CB:1054, CL:31).
   - Without `use_editlist 0` the muxer writes an `elst` in every track [Mac; movenc.c].
   - **Conflict:** the architecture note's commands used `-color_*` options and would have failed `video.colr`.

### Signals

6. **Pattern v1 geometry and signals follow signals.md**, the most-measured design. The unit is `u` = client height / 1080.
   - Barcode: two 16×4 copies of 24 u cells (cells of 12–32 px).
   - Moving bars with soft edges, a ramp, a scrolling load band, a centred flash and a drifting patch row (§4.5).
   - **Conflict:** the other two layouts were 14×4 at H/45 (requirements) and 8×6 at H/27 (architecture). Signals' layout read 0 unreadable frames and accepted 0 false CRCs in 11,100 frames (540p–1440p, 0.7–35 Mbps). Cells of 6 px or more never failed; cells of 4.5 px or less failed only under starvation [Mac].
7. **Barcode payload: 48 bits.** 24-bit frame number, 1-bit HDR flag, 7-bit run tag, CRC-16/CCITT-FALSE.
   - Two OLED-care changes to the measured layout: the reference row's phase flips every frame, and 40 of the 48 bits are XOR-whitened by the frame number's low byte (§4.6). No cell keeps a level for more than 128 frames (CL:26, M1:39). Cell size and the black/white levels are unchanged, so the robustness measurement still applies.
   - **Conflict:** CRC-8 (architecture) lets about 1 in 256 random misreads through; CRC-16 doesn't.
   - The nominal fps isn't encoded (requirements wanted 9 bits): it comes from the log header, or log-free from the barcode line's slope.
8. **Flash and tone timing.** The flash is lit while `N mod F < round(0.1·F)`, where F is the nominal fps. The 1 kHz game beep is aimed at the flash frame's predicted display time. The 2 kHz voice beep plays on the absolute QPC grid at whole seconds + 0.5 s.
   - Both are anchored because frame 0 is the first vblank at or after a whole QPC second.
   - With F = 180 on a real 179.96 Hz panel the grids drift 0.22 ms/s, so the beeps first overlap after about 30 min. The detectors tolerate an overlap (signals.md §3.1), and a real clip's voice windows come from detections or the voice log, never from the flash schedule (§6.3).
   - Log-free A/V then knows each flash's exact frame number (N_f = F·m); a QPC-grid flash wouldn't.
   - Beeps last 100 ms (80 ms of steady tone for SNR).
   - **One beep in ten is left out:** the game's in every second whose number ends in 3 (flash m = 3, 13, …, though the flash still shows), the voice's in every QPC second whose number ends in 2 (`testsig::Tone::plays`). Beeps all sound alike, so with one in every second, sound that was whole seconds late or early passed. The pattern repeats after 10 s, so a shift by 10 s or a multiple of it still does.
   - **Conflict:** the architecture note used 50 ms bursts and a corner flash that a 9:16 crop removes.
9. **The QPC log is UTF-8 text in `trace.rs`'s style**: a version line, then one record per line, each written in one piece (core/trace.rs:1–23, M1:83). Times are absolute QPC in 100 ns (core/timeline.rs:88), so the testbed and `kairo-tone` share a clock without IPC.
   - **Conflict:** requirements and architecture proposed JSON Lines. Text is about 2.5× smaller at 360 fps and reuses the trace parser pattern.
   - The log is optional: every check runs without it.

### Checks

10. **Profiles.** Thresholds live per profile (M1:189): `test` (gate 1's synthetic clips), `capture` (CLI captures of the testbed: gate 2, later SP2), `smoke` (`capture` that forgives small stalls: the media-PR smoke, §8.7), `engine` (M3+ saves; structure only when a clip has no testbed pattern), and the exports `share`, `discord`, `whatsapp`, `reels`, `original`.
    - `selftest` (M6) is `engine` with a 5 s length; M6 completes it.
    - `--gate m3` narrows `engine`'s verdict to §6.5's list: PLAN:446's, and what makes a save worthless whatever its container says.
    - **Conflict:** the four notes used four naming schemes; these names say what the clip is.
11. **Drops and duplicates.** `test`: 0 repeats, 0 skips, 0 backward steps, every event listed by frame (M1:188). `capture` and `engine`: (repeats + skipped)/steps, minus the same share in item 12's ideal delivery, ≤0.5% [proposed] (PLAN:351, PLAN:428), and no backward step.
    - The ideal is 0 at 60, 120, 180 and 360 Hz, but 25% at 75 Hz and 16.7% at 50 Hz (`design-scripts/judder_rule.py`), so a friend's panel isn't blamed for its refresh rate.
    - One drop in a 30 s clip is 0.06% (M1:188). Research 13's 1% (R13:732) is a duplicate-tick target for capture tuning, not a clip rule.
12. **Judder rule.** Steps are counted in testbed frames: ΔN between consecutive readable output frames, against a tick of F_s/fps frames (F_s = the nominal source rate). A *judder step* rounds to exactly one tick but is more than ¼ tick away: |4·(ΔN·fps − F_s)| > F_s, in exact integers. A step exactly on the boundary (1.25 ticks at 144 Hz) can't then flip with timestamp jitter. The *excess* is the clip's judder-step share minus the share of an ideal every-vblank delivery, replayed through `kairo-core`'s pacer (core/trace.rs:259) over 7 phases (worst case) at the refresh rate measured from the barcode line, and classified the same way. It fails when the excess is above 0 (`test`) or above 5 percentage points [proposed] (`capture`, `engine`). p99 \|step − tick\| is reported for SP2's own metric (PLAN:428).
    - Computed results (`design-scripts/judder_rule.py`, the method of core/trace.rs:406–413, exact fractions):

      | Delivery | Judder-step share | Ideal | Result |
      |---|---|---|---|
      | 90/s at 180 Hz | 100% | 0% | fail |
      | 87.5/s at 175 Hz | 100% | 8.3% | fail |
      | 82.5/s at 165 Hz | 100% | 25% | fail |
      | Every vblank at 175 / 170 / 165 Hz | 8.3% / 16.7% / 25% | the same | pass |
      | Every vblank at 144 Hz | 0% (ΔN 3 is exactly ¼ tick off, not more) | 0% | pass |
      | Every vblank at 75 / 50 Hz | 0%; drops + dups 25.1% / 16.7% | the same | pass (item 11) |
      | 72/s at 360 Hz | 0% | — | the drop check fails it (19.9% skips) |
    - **Conflict:**
      - SP2's "p99 ≤ one refresh period" sits exactly on the 90/s case (M1:189).
      - Requirements' p99 excess rule misses 87.5/s at 175 Hz.
      - Architecture's flat "≤1% judder steps" fails every 165–175 Hz panel, so "Test my setup" would false-alarm on friends' PCs.
      - Comparing logged display times against a nominal tick read +6 to +25 pp of false judder at 144 Hz [crit: judder_144_log.py]; whole-frame steps remove that.
13. **A/V offset.**
    - **Method: the barcode line** (signals.md §3.4). Fit clip time against barcode frame number; for each flash, take the local freshest-frame line α_m; then offset = audio onset − (α_m + β·N_f).
    - Why: the plan's "beep vs first lit frame" method under-reads by up to one output frame. On a clip that was really +41.6 ms late it read +27 to +31 ms, so it would pass a +50 ms bad clip under 40 ms [Mac]. The barcode line was accurate to 0.2–0.4 ms.
    - **Thresholds:**
      - Every event on every track: ≤40 ms (PLAN:351, PLAN:446) in `test`, `engine` and the exports. `capture` has no audio in M1, so it skips this check.
      - `engine` adds `av.offset_tight` for M3 task 9: median ≤10 ms and maximum ≤21.3 ms (CB:1193). It is a warning by default and required with `--av-tight`.
      - The verifier's own precision is asserted by tests instead: golden clips must measure \|offset\| ≤1 ms, and `av50` +50 ± 1 ms.
    - **Conflict:** signals proposed 21.3 ms for gate 1. 40 ms keeps a one-tick shift from a drop/duplicate bad clip from failing A/V as collateral.
    - Research 09's "<22 ms" `start_time` test (R09:978–979; M1:189) is blind [Mac]. `av.start_alignment` replaces it (§6.2).
14. **Bars.** The analytic reference is regenerated from the frame number at the clip's pixel centres. Three rules apply:
    - **PSNR:** min(Y, Cb, Cr) ≥40 dB on every frame (PLAN:351), unreadable frames included (§6.3). Clean frames measured ≥46.0 dB (Light) and ≥49.3 dB (Recommended, High); corrupted ones 6.9–32.6 dB [Mac].
    - **Relative colour test:** fail if a BT.601, full-range or Cb↔Cr-swapped reference fits ≥6 dB [proposed] better. It works at any bitrate.
    - **Row/column line error** on Y, for DCC-style gridlines (PLAN:163, R13:113): in `test`, fail above 4 codes [proposed] on the Mac and CI corpora, while the PC corpus sets its own limit, 2 × its clean AMF value but at least 4 and at most 8 codes (§7.4). Elsewhere it is a warning until AMF data calibrates it.
      - Why it's needed: a +24-code gridline every 64 px scored 40.9 dB and passed PSNR, but its line error was 14.3 codes [Mac].
      - **Conflict:** requirements wanted a hard gate of ≤3 codes. Signals saw starved encodes reach 9–22 codes, so it gates only where the bitrate is known.
    - Exports: PSNR ≥30 dB [proposed], plus the relative test. The ramp's chroma (128 ± 2) only warns there: at export bitrates its first chroma rows next to the coloured bars stray 2.5–5 codes from grey [Mac, PR 4b's review].
    - HDR-sourced `engine` clips: the bars rules are warnings until SP3's ADR fixes how the curve treats colour (signals.md:354).
    - **The rest of the picture** (`content.picture`): the black around the elements, up to all four edges, within 24 codes, and the load texture within 25 codes of its own frame's, both [proposed]. A strip of wrong rows at an edge or a band of the wrong colour passed before.
      - The limits are far looser than the bars', since the texture is where an encoder saves its bits. VideoToolbox left the black 2.0–4.2 codes off and the texture 2.8–11.1 at Kairo's bitrates, and 8.0 and 13.7 when starved (1080p60 `churn` at 4.6 Mbps). Two unwritten rows along an edge read 32 or more, a texture without its colour 39 and another frame's 61 [Mac].
      - AMF isn't measured yet, so the check fails a clip only in `test`, `engine` and `original`, by that wide margin, and warns in `capture`, `smoke`, the share exports and HDR-sourced clips.
15. **Tone SNR.** ≥35 dB [proposed], frequency ±1 Hz [proposed], on every beep of single-source tracks; and between a track's beeps, no 10 ms louder than that leaves under them, −68 dBFS RMS. Report-only on Mix and Mic when a mic feeds them: a room is louder.
    - Clean AAC measured 41.0–52.2 dB; crackle measured 33.6 dB [Mac].
    - **Conflict:** architecture proposed 30 dB. Research 10's −50 dB alarm judges raw PCM at −20 dBFS (R10:821, M1:190) and stays with `audio-soak`.
16. **Routing is a per-configuration expectation matrix**, read from `--expect` or a profile. Each tone's narrowband level is measured per track in 80 ms windows:
    - present: every beep due, on the left and on the right, within 3 dB [proposed] of the level it was played at, so −33 to −27 dBFS. A voice beep may read down to −36 in the mix: Kairo plays voice chat 3 dB down there by default (`kairo_core::mix`), a synthetic clip doesn't. AAC moves a level by 0.3 dB at most [Mac], a channel lost or counted twice by 6;
    - absent: ≤−70 dBFS [proposed] in every window, the silent seconds included.
    - Mic is report-only in real clips: a room mic hears the speakers (R10:762). But a 3 kHz marker at its own level in a save's Mix or Mic was played for the test, so it must be on both.
    - **A save's Mix holds the room too**, so it is held against what its own tracks add up to. A tone it shouldn't carry may be as loud there as the Mic track explains: 3 dB over that track's level in the same window, or 20 dB under all of its sound from 40 ms before to 40 ms after, which is AAC's own noise beside a loud sound. A beep it should carry may also read within 3 dB of what it does with the Mic track's sound on it. All [proposed].
      - Why: on the owner's PC the Mix was as loud at 2 kHz as the Mic track, to 0.3 dB, in 21 of 21 clips, up to −43.9 dBFS, and 19 of them failed for it with nobody's voice chat in them [PC, 2026-12-29].
      - Measured with made-up talk, typing, music and hiss from −70 to −20 dBFS through FFmpeg's AAC at the recorder's bitrates [Mac]: the encoder's noise stayed 26 dB or more under the room in 124,000 windows, and none of 540 good clips failed. Of 800 clips with a fault in the Mix (beeps lost, 45 ms off, 6 dB off, a voice that leaks) 4 passed, all beside a room at −20 dBFS, far louder than the beeps: a single lost beep, and three voices at −50 dBFS.
    - The first rule was ≥−60 dBFS in ≥90% of windows, on (L+R)/2: it passed voices that stopped halfway, a dead right channel and sound 28 dB too quiet.
    - **Conflict:** the plan's "voice tone only on T4" (M1:12) collides with voices in the mix (PLAN:193), plan B's T5 and Win10 (PLAN:188); the matrix holds all of them. Architecture's SNR-based presence thresholds were not measured; these were (present −30 dBFS, absent ≤−93 dBFS) [Mac].
17. **Container checks are container.md's C0–C14**, renamed to dotted IDs (§6.2).
    - `colr` ≠ VUI **fails**: players read one or the other.
    - A VUI with no colour description fails in `test` and `capture` and warns elsewhere: `h264_mf` writes none (CB:478), and "Test my setup" must not fail on fallback PCs.
    - **Conflict:** architecture made `colr` ≠ VUI a warning.
18. **Nothing GPL linked** (M1:12).
    - On Windows, where the binary imports avutil, avcodec and avformat whichever decoder runs, their licence strings (ffmpeg-next 9.0.0's safe `util::license()`, `codec::license()`, `format::license()`) must start with "LGPL", else exit 3 before analysis; `corpus build` and `corpus check` refuse the same way.
    - The CLI backend is spawned, never linked. It records its licence as information (Homebrew's build is GPL v3, which is why it is only ever spawned), and `build.lgpl` judges linked code only; on Windows it reports the spawned licence beside the linked one.
    - The corpus builder accepts only `h264_amf`, `h264_mf`, `h264_videotoolbox`, I_PCM copy and `aac`, always named explicitly (Homebrew's `mp4` muxer defaults to libx264), and passes only LGPL filters and bitstream filters.
    - `test` fails a clip carrying x264 or x265 SEI.

### Gates

19. **Gate 1's clips are synthetic.** `kairo-verify synth` renders pattern v1 (NV12 plus one WAV per track); an encoder then encodes it. There are three corpora:
    - **Mac:** `h264_videotoolbox`. This is the formal gate-1 run, since M1:119 lists gate 1 under "Mac only".
    - **PC:** `h264_amf` through the pinned `ffmpeg.exe`. A confirmation run in the first attended AMF session (M1:130).
    - **Windows CI:** lossless I_PCM on every PR. Regression only.

    M1 closes only when the Mac and PC corpora are both green.
    - Real captures are *not* gate-1 clips: `gfxcapture` is unstable (M1:27, R08:386), and SP2 owns that question.
    - **Conflict:** architecture made the PC corpus formal and required 3 real captures to pass.
20. **How defects are made.** Content defects (drop, duplicate, judder, 50 ms A/V, corrupted bars, swapped content) are injected in `synth`. B-frames come from an encoder setting. Container defects (no faststart, edit list, wrong `colr`) are box-level edits by `kairo-verify mutate`, so each clip carries exactly one change.
    - Every clip, the good ones included, is muxed from a video-only intermediate plus its own WAVs. Stream-copying a *finished* clip's video lengthens video frame 0 a second time (584 → 912 ticks), which shifts the video 21.3 ms: `av50` then reads +28.7 ms and passes [Mac; crit].
    - **Conflict:** container.md used FFmpeg remuxes, which are proven but silently drop `udta/name` titles [Mac]. Its remux matrix stays as an opt-in Mac test of the parser (§9).
21. **No Stereo Mix.** Gate 2 is video-only. A/V, routing and tones rest on the golden clips (M1:187). All four notes agree.
22. **Gate 2 runs as one `\Kairo\Run` job of `kairo-harness run`.**
    - The testbed runs borderless at 180 fps vsync on the 180 Hz monitor.
    - Capture: `gfxcapture` by **hwnd** (no window enumeration, CL:16) with `max_framerate=360`, so MinUpdateInterval is half a refresh period (exactly one undershoots: R08:391–399, CB:301) → `fps=60` → `hwdownload` → swscale with BT.709 limited range and left-sited chroma → NV12 → `setparams` → `h264_amf`. One D3D11VA device is created on the LUID-matched adapter index, and FFmpeg's log must confirm that adapter.
    - Then `kairo-verify --profile capture`.
    - Estimated 52–68 s against 300 s; `max_seconds` is 240.
    - In the attended window it starts on the owner's "go", with the displays still on (§8.1).
    - **Conflict:** requirements' `window_exe` regex enumerates windows. Architecture's command lacked `setparams`.
    - **Conflict:** architecture required the runner's safety stops (M1:97) before gate 2. They're needed only for runs *while the owner is away*. A ~70 s job with the owner home and hands-off is the "short job" M1:97 allows, and nobody is at the keyboard.
23. **Exit codes for `kairo-verify check`:** 0 pass (warnings allowed), 1 fail, 2 usage, 3 cannot evaluate or needs a person's look (§6.6), 4 internal. Reports carry file names only (CL:16).

---

## 3. Architecture

### 3.1 Crates and modules

| Crate | Kind | `unsafe` | Dependencies (exact pins, CL:30) | Holds |
|---|---|---|---|---|
| `kairo-core` (exists) | lib | forbidden (core/lib.rs:15) | none new | + `testsig`, `testbed_log`, `cadence::steps` |
| `kairo-verify` | lib + bin | forbidden | `serde`, `serde_json`, `kairo-core`; Windows only: `ffmpeg-next` =9.0.0 (`default-features = false`, `codec`, `format`) and `ffmpeg-sys-next` =9.0.1 (`default-features = false`, `avcodec`, `avformat`, as the M0 `ffcheck` prototype does: its defaults would add avdevice, avfilter, swresample and swscale through feature unification). Feature `dev-tools` (default) | `mp4/`, `h264.rs`, `aac.rs`, `decode/{linked,cli,synthetic}.rs`, `analyze/{barcode,flash,cadence,bars,levels,hdr,tones,av,routing,cue}.rs`, `checks/`, `profile.rs`, `report.rs`, `synth.rs` (incl. I_PCM), `mutate.rs`, `corpus.rs` |
| `kairo-testbed` | bins `testbed`, `kairo-tone` | only in `gpu`, `audio`, `platform`, with `// SAFETY:` (CL:32) | `windows` =0.62.2, `wasapi` =0.26.0, `kairo-core`, `kairo-display`, `serde_json` | window, swap chain, pacing, renderer, beeps, logs |
| `kairo-display` | lib | only in `platform` | `windows` =0.62.2 | QueryDisplayConfig: device path → GDI name → HMONITOR → rect, refresh, HDR state → adapter LUID → DXGI index and vendor:device (R08 §7.2–7.3) |
| `kairo-harness` | bin | only in `platform`, with `// SAFETY:`: `GetDiskFreeSpaceExW`, `SetThreadExecutionState`, and a Toolhelp `TH32CS_SNAPPROCESS` snapshot matched by image name (allowed, ci:58). It opens no other process. For `ddagrab`, the place of the windows above the testbed's (§8.4) | `kairo-core`, `kairo-display`, `serde_json`, `windows` =0.62.2 | verbs `run`, `corpus`, `probe`, `sweep`, `displays` |

- **Windows-only crates** build a stub `main` elsewhere, as devrun does.
- **Linux CI** adds `-p kairo-verify` to its test step (ci:50).
- **cargo-deny:** ADR-0002 records the WTFPL exceptions for `ffmpeg-next` and `ffmpeg-sys-next`, which deny:33–34 already anticipates. deny.toml also bans `sysinfo`: process-listing crates may open other processes beyond `PROCESS_QUERY_LIMITED_INFORMATION` (house rule 3), and CI's API scan reads only Kairo's own crates (ci:60).
  - It is decided by Claude within the plan: ADR-0001 item 3 chose these crates, and the ADR adds no host, house-rule change or elevated part (docs/adr/README.md).
- **FFmpeg's own messages.** The `kairo-verify` binary calls `ffmpeg::util::log::set_level(Level::Quiet)` (safe) at start and reports error codes, so FFmpeg never prints a path to stderr or into a job's `err.log` (CL:16). The library leaves FFmpeg's global log state alone.

### 3.2 Data flow

```
kairo_core::testsig (pattern v1: Scene(N) = solid rects + 1-D bands + texture band; tone bursts)
  ├─► testbed.exe ── D3D11 copy/clear ─► 180 Hz screen ─► gfxcapture → swscale → AMF ─► capture.mp4 ─┐
  │        └─ 1 kHz beep (own PID) ── testbed.log (QPC truth) ─────────────────────────────────────┤
  ├─► kairo-tone.exe ── 2 kHz beep (sibling PID) ── tone.log ──────────────────────────────────────┤
  ├─► kairo-verify synth ── NV12 ─► ffmpeg (AMF | VT | I_PCM copy) ─► v-*.mp4 (video only) ──┐       │
  │                      └─ WAVs ─────────────────► ffmpeg mux (-c:v copy, aac) ─► corpus/*.mp4 ─┤
  └─► kairo-verify analysis: the same functions give the expected pixels and samples ◄──────────────┘
```

### 3.3 Decoding and the timing model

- **Structure.** `mp4/` reads the top-level headers, then the whole `moov` (capped at 64 MiB), then, for each video sample, its NAL lengths plus at most the first 64 bytes of each NAL, and whole SPS/PPS units up to 4 KiB. It never loads `mdat` payloads or AAC payloads.
  - Supported: largesize, `size == 0`, `co64`, version-1 boxes, `ctts` v0 and v1. Fragmented files are detected and fail (C0, exit 1).
- **Decoder trait.** Frames are delivered in presentation order, borrowed in place. Audio comes as f32 per track at its native channel count, with the AAC priming included; shared code downmixes (L+R)/2 for analysis.
  - `linked` (Windows): opens a file only after Kairo's parser has accepted it, through `format::input_with_dictionary` with `ignore_editlist=1`, `protocol_whitelist=file` and `format_whitelist=mov,mp4,m4a,3gp,3g2,mj2`. Linked avformat would otherwise open URLs, and only `kairo-net` may open sockets (CL:15). The decoder gets `err_detect=+crccheck+bitstream+buffer`, `flags2=+skip_manual` and frame threading. `skip_manual` keeps every decoded sample: FFmpeg 9.0.2 otherwise trims the short last AAC packet to the track's length [Windows CI, PR 6]. Paths must be valid UTF-8, since ffmpeg-next's path conversion unwraps (format/mod.rs `from_path`); otherwise exit 3.
  - `cli` (`dev-tools` only): run with the clip's folder as working directory, `ffmpeg -v warning -nostdin -protocol_whitelist file,pipe -err_detect +crccheck+bitstream+buffer -flags2 +skip_manual -ignore_editlist 1 -noautorotate -c:v h264 -i file:<file name> -map 0:v:0 -fps_mode passthrough -enc_time_base:v demux -pix_fmt yuv420p -f yuv4mpegpipe -`, and `-c:a aac … -map 0:a:N -f f32le -` per track at native channels. No filters, not even the one FFmpeg adds by itself to turn a rotated track. Any line FFmpeg prints counts as a decode error, warnings included: FFmpeg 8.0.1 reports a frame it had to conceal (the flags `has_decode_errors()` reads) only as the warning `corrupt decoded frame`, so at `-v error` most decoder-detected corruption passed [Mac, PR 4a's review]. The one line that doesn't count is `UDTA parsing failed retrying raw`: FFmpeg 9 prints it for every track with a name, which every clip here has, and then reads the name [Mac, n9.0.2]. `file:` keeps a name like `take:2.mp4` from being read as a protocol. An FFmpeg that fails before decoding anything didn't start: exit 3, not a failed clip. Stderr reaches a report only as its last line, with the path replaced by the file name.
  - `synthetic` (tests): frames straight from `testsig`, with optional scaling, noise and quantisation.
- **Timing comes only from Kairo's parser.**
  - Video sample i is presented at its `stts`(+`ctts`) time, plus a single-entry `elst` when present.
  - Decoded audio sample s plays at `(first_dts + s)/48 kHz − elst.media_time`.
  - With these rules a correct no-`elst` clip measured flash vs beep at 0.08 ms [Mac].

### 3.4 What runs where

| Where | What |
|---|---|
| Mac | Edit; `cargo test -p kairo-core -p kairo-verify` (pure and synthetic); `cargo xwin check/clippy --target x86_64-pc-windows-msvc` of all new crates with `FFMPEG_DIR=~/kairo-deps/ffmpeg-9.0-lgpl-shared`, after refreshing it from n9.0.2-29 to the pinned n9.0.2-17 zip (bootstrap.ps1:159–161); opt-in tests through Homebrew's `ffmpeg` (spawned, never linked); gate 1's formal corpus into `.dogfood/corpus-mac/` |
| Linux CI | fmt, clippy (Windows crates as stubs), tests of `kairo-core` and `kairo-verify`'s pure parts, house-rule scans (ci:47–70) |
| Windows CI | Before Build, a step reads `$FfmpegUrl`/`$FfmpegSha256` from tools/pc/bootstrap.ps1, downloads, checks and caches the pinned zip (keyed by SHA-256), and sets `FFMPEG_DIR`, `LIBCLANG_PATH` and `PATH` for tests (bootstrap-e2e.yml already fetches the same zip). Then: build, clippy and tests of everything; the testbed's WARP render test; the I_PCM corpus build and check. Nothing is uploaded but test reports (PLAN:370) |
| PC | Only `\Kairo\Run` jobs (M1:91): the testbed, `kairo-tone`, the harness, and `kairo-verify` in the owner's limited session (never in the elevated SSH session, M0:86). `pc deploy` also copies the FFmpeg DLLs that `kairo-verify.exe` imports, directly or through each other (read from the import tables at each deploy: avcodec, avformat, avutil and swresample, which avcodec imports; Windows CI checks the list, PR 6b) from `C:\kairo\tools\ffmpeg\bin`, after checking `KAIRO-PIN.json` against the pin, into the admin-owned build folder, so no DLL can be planted beside it (deploy.ps1:37, M0:61) |

---

## 4. The testbed (`testbed.exe`)

### 4.1 Window modes

- **Borderless (default).** A `WS_POPUP` window covering the monitor's rect, shown with `SW_SHOWNOACTIVATE`. Window capture needs no focus. With `--topmost`, as in every harness run, it is also on top of the other windows; a notification can still lie over it.
- **Windowed.** A framed window of client `--size` (default 1280×720), centred on the monitor. The window, frame included, must fit on the monitor (else exit 2), so the pattern never spills onto a neighbouring screen.
- **Exclusive.** It needs keyboard focus: `SetFullscreenState` fails with `DXGI_ERROR_NOT_CURRENTLY_AVAILABLE` when "the output window does not have keyboard focus" (MS). So exclusive implies `--activate`, then:
  1. `SetFullscreenState(TRUE, output)` on the `IDXGIOutput` whose `Monitor` equals the HMONITOR;
  2. `ResizeBuffers`, which flip-model swap chains need after the switch (MS);
  3. `GetFullscreenState` must report TRUE: `e fse result=ok`, otherwise `e fse result=failed` and exit 5.

  Losing fullscreen later (DXGI leaves it when the window loses focus) logs `e fullscreen_lost`; after the `ResizeBuffers` that flip-model swap chains need before their next `Present` (MS), the run goes on in the window. It keeps the desktop's display mode, uses vsync only, and runs on the 180 Hz monitor only. It exists for M1:159 and SP6.
- **`--activate`** (exclusive mode, and M1:159's fullscreen test, which `watch.json` can only see as a fullscreen *foreground* window, M0:74). The testbed waits until the owner's last input (`GetLastInputInfo`) is older than the foreground lock time-out (`SPI_GETFOREGROUNDLOCKTIMEOUT`, 200 s by default) plus 5 s, at most 205 s. Then it shows the window with `SW_SHOW`, calls `SetForegroundWindow`, checks `GetForegroundWindow` and retries for 10 s: `e activate result=ok`, otherwise `e activate result=failed` and exit 5.
  - The cap is needed: GitHub's Windows Server 2025 runner (build 26100, as Windows 11 24H2) reports a time-out of 2,147,483,647 ms, 24.8 days, while its registry says 200,000, and a wait for that ran into the job's time limit. Asked 205 s after the last input all the same, Windows gave the window the foreground at once, 5 times of 5, borderless and in exclusive fullscreen, and so it did for jobs that `\Kairo\Run` started [CI, 2026-12-26].
  - An expired lock time-out is one of the conditions MS lists, but "it is possible for a process to be denied the right to set the foreground window even if it meets these conditions" (MS) [on the owner's PC Unverified; PR 8's attended run settles it].
  - It never synthesises input, presses keys or attaches to another thread's input (CL:10, ci:59).
  - Fallback: one job with `abort_on_input:false` in which the owner clicks the testbed once (M1:92 allows it when the owner is meant to use the window; asked in §11 Q2).
- **Displays.** While it runs, the testbed holds `SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED)`, so the screens stay on (§8.1).
- The process is per-monitor-v2 DPI aware (set at start, before any window), so the swap chain maps 1:1 to pixels (R08:767). The cursor is hidden over the window.
- The window title is "Kairo testbed". The testbed never sends input (CL:10) and never opens a capture device or the mic (M1:15).

### 4.2 Monitor and adapter

- `--monitor <monitorDevicePath>` is required; there is no "primary" and no index (M1:54, R08:770). A default could put patterns on the wrong screen, the OLED included.
- `kairo-display` resolves the path to the HMONITOR, rect, refresh and adapter LUID. D3D11 is created on the `IDXGIAdapter1` with that LUID, and the LUID is logged (M1:63).
- Exit 3 if the path isn't found.

### 4.3 Pacing and frame numbering

- **`--pace vsync` (default).** `Present(k, 0)` with k = refresh/fps and k ≤ 4, since SyncInterval runs 1–4 (MS). It refuses rates that are not within 0.5% of refresh/k: 60, 90 and 180 on the 180 Hz monitor; 90, 120, 180 and 360 at 360 Hz. 60 and 72 at 360 Hz need `--pace timer`.
  - In the flip model a present's interval is how long its frame stays on screen: the next frame can flip no earlier than k vblanks after it (MS's queue example). So every frame, frame 0 included, is presented with k, and the black warm-up frames before frame 0 with 1, so that frame 0 can take the anchor's vblank.
  - Targets are QPC times, never vblank counts: DXGI counts vblanks from boot in fullscreen and from the swap chain's creation in a window, and a vblank clock counts its own. Each frame is aimed k vblanks after the vblank the previous one was taken at, or, after a stall, at the first vblank still reachable, where it then shows. When a frame was taken comes from the newest frame the statistics report and, for the frames presented since, from the flip model's rule (k vblanks after the one before). Two times the loop knows bound every take: not before the first vblank after `Present` was called (read just before the call, since a read after it can land a vblank late), and not after the loop next resumed, which it does only once the frame is taken (the waitable object signals; in exclusive fullscreen the next `Present` returns). That bound is only as tight as the resume is prompt: a loop that resumes a vblank or more after a take leaves it loose there, and a window that moves to composition at that moment may cost a number. Within those bounds, a reported frame aimed at the first vblank it could reach after a stall, whose loop resumed before the vblank after its target, was taken at its target; any other is taken as many vblanks after its predecessor as DXGI counts between their displays, so a composed window's latency cancels out while it stays the same. A window that moves from independent flip to composition reads as one late frame (an `m` line), and the resume bound keeps its take, so no number is skipped and the targets stay on the flips. One that moves the other way shows its frames a vblank sooner, which is no miss; at k ≥ 2 its targets may then sit a vblank before the flips until it is composed again or a stall resets them, which costs no number. The first frame reported (and the first after a DISJOINT) is judged in exclusive fullscreen by the resume bound, since the blocking `Present` after it returns as it is taken: marked late when it was taken after its target, and taken there. That also holds while the display composes it anyway (fullscreen optimizations, with an overlay up) and the swap chain still says it is in full screen. Otherwise, or before the loop has resumed after it, it is taken at its target, or the display's largest latency before its display if that is later, and marked late when it showed later than that: a vblank in a window or once exclusive fullscreen is lost, none in exclusive fullscreen. When the statistics stop for over a second, the pacer aims from its own targets until they return. Takes are kept in DXGI's vblank count and N counts vblanks step by step, so a panel a little off its reported rate, or a period that isn't a whole number of 100 ns, drifts neither. Until the statistics return, the last reading's grid ages. The resume bound, an upper bound, allows 2 × 10⁻⁴ of that age (at most a quarter of a period), so a panel faster than it reports doesn't pull a take below its real vblank; the earliest vblank a frame can still make keeps the plain grid, since counting a time just after a vblank as before it would aim frames at vblanks that have gone by. So a loop that wakes closer to a vblank than the grid has drifted, and the blocking loop always, learn of a frame late on the GPU during an outage only when the statistics return: the `m` line comes there, on frames passed over, which `kairo-verify` counts as missed. A panel slower than it reports can, after an outage, also skip a number for a wake within the drift before a vblank and leave N one past its group until the next stall, as can any outage of tens of seconds; measuring the panel's period would settle these.
  - In exclusive fullscreen `Present` returns once its frame is queued, so the loop plans while that frame waits for its vblank; the pacer counts that vblank, plus the queued frame's interval, as taken.
- **`--pace timer`.** A `CreateWaitableTimerExW(HIGH_RESOLUTION)` on absolute QPC slots from core/timeline.rs's tick maths, then `Present(0, 0)` with flip-discard and no tearing flag. Composition shows the newest frame each vblank. Rates are 60–360 fps.
- The process opts out of EcoQoS (CB:57, P16).
- **Frame number N is time-based.** N is the index of the vblank group (vsync, rounded to the nearest group) or the slot (timer) the frame targets. A late frame shows up as a skipped N plus an `m` log line, the way a game's clock keeps running, so a testbed miss is never mistaken for a capture drop. A frame shown more than k vblanks after the one before it, by DXGI's own counts, gets an `m` line too, as does one shown on cadence across a skipped number when the statistics passed over frames between (one of them showed late), and a first frame reported (or the first after a DISJOINT) taken or shown too late after its target, as above. A jump of more than an hour of frames at the run's rate ends the run (exit 4).
- **Start.** Frame 0 is presented at the first vblank (vsync) or slot (timer) at or after the next whole QPC second. That anchors the flash and the game beep to the voice beep's QPC grid (§2 item 8). If no vblank timing came before that vblank, frame 0 moves to the next whole second; a loop that stalls past frame 0 skips frames with `m` lines, and `start_hns` stays frame 0's time. A vsync run that presents no frame within 6 s exits 4.
- **Swap chain.** `FLIP_DISCARD`. Vsync in a window: 2 buffers, a frame-latency waitable object, `SetMaximumFrameLatency(1)`. Vsync in exclusive fullscreen, where D3D11 doesn't support the waitable object (MS): 2 buffers, `IDXGIDevice1::SetMaximumFrameLatency(1)`, and the blocking `Present` paces the loop. Timer pacing: 3 buffers and the default frame latency, so `Present(0, 0)` never waits for a vblank (with 2 buffers, or a latency of 1, it would wait for the frame before it to be shown, capping the rate at the refresh). Format: BGRA8, or `R16G16B16A16_FLOAT` with `SetColorSpace1(RGB_FULL_G10_NONE_P709)` in HDR mode (R08:666–669).

### 4.4 Rendering

- Every element of pattern v1 is either a solid rectangle or a horizontal 1-D band. There is no HLSL and nothing from OBS (CL:17, M1:192).
  - **Background:** `ClearRenderTargetView` black, so OLED pixels are off.
  - **Solid rectangles** (barcode cells, flash, patches): `ID3D11DeviceContext1::ClearView` on the back buffer's RTV with one rect list per colour.
  - **1-D bands** (bars, ramp, and the load band's block rows): each frame the CPU evaluates each distinct row with `testsig` at device pixel centres, through a table of the 256 codes' values in FP16. One `UpdateSubresource` uploads the frame's 14–15 rows into a W×32 row texture of the back-buffer format: about 105 KiB at 1080p in SDR, twice that in FP16. Each run of identical rows is then filled by doubling copies (1 → 2 → 4 … rows) through a scratch texture: plain `CopySubresourceRegion` can't copy within one subresource (`CopySubresourceRegion1` can, where the driver reports `CopyWithOverlap`), so the rows done so far go into the scratch texture and back below themselves.
  - **Load band:** its 12 block rows (one more where the motion pattern splits one at the wrap) are evaluated on the CPU each frame and counted in the upload above. A window of a texture made once would be exact only where the 5 u step is a whole number of pixels.
- **Pixel rounding.** Every u→px conversion uses `testsig::px(x_u) = round_half_away(x_u·H/1080)`, everywhere.
- **WARP test** (Windows CI, PLAN:342). The same ops on a WARP device and an offscreen texture must equal `testsig`'s CPU raster byte for byte, for N in {0, 1, 179, 180, 181, 5000}, at 1920×1080 and 2560×1440; and the motion pattern with the scroll and churn loads, the full pattern with none, at 1280×720 and 641×361, and FP16 with patches above SDR white.
- **[Unverified]** `ClearView` with rects and copies into a flip-model back buffer on the AMD driver. Fallback: copy from pre-made solid tiles, or a 10-line pass-through shader that only `Load`s those textures (runtime `D3DCompile`, CB:377). Either way no pattern maths lives in HLSL.

### 4.5 Pattern v1: geometry

1 u = H/1080 px. x is measured from the client's left edge; W_u = W/u. Elements centred horizontally are placed at W_u/2 ± half-width, so a 9:16 centre crop (W_u/2 ± 303.75 u) keeps the barcodes, the flash and at least two full bars (PLAN:238, PLAN:245).

| Element | y (u) | x (u) | Content |
|---|---|---|---|
| Barcode A | 32–128 | centred, 384 wide | §4.6 |
| Bars | 160–352 | full width | 8 SMPTE bars at 75% (sRGB 191): white, yellow, cyan, green, magenta, red, blue, black; 160 u each (period 1,280 u); 32 u raised-cosine transitions; scroll **+3 u per frame** |
| Ramp | 352–416 | full width | grey triangle 0→255→0 over 1,024 u; scroll **−2 u per frame** |
| Flash | 448–640 | centred, 192 × 192 | white while `N mod F < round(0.1·F)`, else black. F = nominal fps |
| Patches | 672–800 | row of 12 × 128 u, pitch 160 u | drifts **+1 u per frame** and wraps over max(W_u, 1,920 u). SDR: sRGB grey codes 0, 8, 16, 32, 64, 96, 128, 160, 191, 224, 240, 255. HDR: 0, 10, 40, 80, 120, 160, 203, W, 400, 600, 1,000 and 4,000 nits |
| Load band | 832–928 | full width | `--load scroll` (default): seeded random 8 u RGB blocks (seed `0x4B41_4952_4F00_0001`), scroll **+5 u per frame**. `churn`: new random blocks every frame (stress runs only). `none`: not for clips that are judged, since `content.picture` expects the texture |
| Barcode B | 952–1048 | centred | same code as A |

- **Why soft, moving bars.** The 32 u edges make any reasonable scaler reproduce the pattern: modelled error ≤0.07 code for 1440p→1080p, and the analytic reference matches a lossless pipeline at 59–62 dB [Mac]. Static bars would be coded once and then skipped, so P-frame corruption would go unseen.
- **Why the load band.** `scroll` makes the encoder spend real bits (7.8 of 8 Mbps) while the bars stay ≥49.3 dB [Mac]. The seeded texture is also M8's byte-search needle (PLAN:503); flat black and white would match everywhere.
- **Conversions used by `synth` and the verifier.** sRGB codes → BT.709 limited (CB:347–351; R09:365–382, e.g. 75% yellow = 168/44/136). 4:2:0 chroma follows `chroma_sample_loc_type` 0 (ITU-T H.273; H.264 Annex E): co-sited with the even luma columns and between rows vertically, filtered [1 2 1]/4 horizontally and [1 1]/2 vertically. `testsig` writes that kernel from those definitions; nothing comes from CB §3.3 or R09 §3.3, which are derived from OBS (CB:356–357, R09:390–392; CL:17, PLAN:314). The SDR desktop is sRGB-coded with the 709 matrix, with no transfer conversion (R09:384).
- **`--pattern motion`** (gate 3 and the OLED) is the same scene without the barcodes and the flash, scrolled down 1 u per frame (wrapping) so no row keeps a band. Its patches stop at SDR white unless `--hdr-patches` is given (an SP3 run that asks for them).

### 4.6 Barcode encoding

| Item | Rule |
|---|---|
| Grid | 16 × 4 cells of 24 u (32 px at 1440p, 24 at 1080p, 16 at 720p, 12 at 540p). Black is sRGB 0 and white sRGB 255 (Y 16/235, Cb = Cr = 128), so 4:2:0 can't touch it. In HDR, white is SDR white |
| Row 0 | References: cell j is white iff (j + N) is even. The phase flips every frame; the decoder learns N's parity from it |
| Rows 1–3 | 48 bits, MSB first, row-major, 1 = white. Bits 0–7 hold N mod 256, raw. Bits 8–47 hold (N[23:8] ‖ hdr ‖ tag[6:0] ‖ crc16) XOR `mask40(N mod 256)` |
| `crc16` | CRC-16/CCITT-FALSE (poly 0x1021, init 0xFFFF) over the bytes `0x4B 0x01 N[23:16] N[15:8] N[7:0] (hdr<<7 \| tag)`. The prefix is "K" plus format version 1; it isn't drawn, so another layout version fails the CRC instead of misreading |
| `mask40(b)` | `splitmix64(0x4B01_0000_0000_0000 \| b) >> 24`, low 40 bits |
| Range | 24 bits wrap after 12.9 h at 360 fps; the verifier unwraps: `N_i = N_{i−1} + ((n_i − n_{i−1} + 2²³) mod 2²⁴) − 2²³` |
| Run tag | 7 bits, random per run, in the log and `expect.json`. It catches a clip verified against the wrong log |

**Decoding** (signals.md §1.2, adapted for the flipping reference row):
1. **Geometry.** By default the clip frame is the testbed's client area scaled to the clip; otherwise `--testbed-rect x,y,w,h` or a known export crop. A wrong geometry fails every frame with "barcode not found: check geometry", not as drops.
2. **Cell value.** The mean luma of each cell's central 50% × 50% (at least 1 px).
3. **References.**
   - The phase comes from whichever reference cells (even or odd positions) are brighter.
   - W and B are the medians of the white and black reference cells.
   - The copy is unreadable if W − B < 110 codes. T = (W + B)/2, and every reference cell must fall on its expected side of T.
4. **Bits and checks.** Bit = cell > T. Unwhiten, check the CRC, and require parity(N) = phase. Margin = min \|cell − T\| / ((W − B)/2); the minimum is reported, with a warning below 0.5.
5. **Two copies.** A frame is readable if either copy passes. If both pass and disagree, the frame is **torn** (labelled with both values).

### 4.7 Audio (the 1 kHz game beep)

- **Signal.** 1 kHz sine, phase 0 at onset, **−30 dBFS peak** (amplitude 0.0316, CL:26, M1:93), 100 ms with 2 ms raised-cosine ramps, both channels. Silence between beeps.
- **Device.** WASAPI shared, event-driven, 48 kHz f32 stereo, on the console-role default device. It never switches devices (M1:41).
- **It plays in the testbed's own process,** so an include-tree on the testbed's PID captures it as "Game" in M3 (CB:1192).
- **Aiming.** Beep m, in every second but those left out (§2 item 8), targets the predicted display time of flash frame N_f = F·m: the last known vblank plus whole refresh periods. The sample index is computed from `AudioClock::get_position() → (pos, qpc)` (wasapi 0.26.0 api.rs:1999) at least 200 ms ahead.
- **Logging.** The target time, the played time (mapped from the device position) and the flash frame's display time all go to the log. Every beep handed to the stream gets its `b` line, `-` if it never played; one left out by the schedule has none. None is aimed to end past the run's end, and a stop (the frame loop's end, not the statistics' settling after it) leaves out every beep whose target it came before, even one the stream started in its last moments, so a `-` is a beep that was due and didn't play. A beep under way at a stop is logged as played and may be cut short. A beep is never aimed from a pass whose frame was presented after its target vblank (`Present` called after it: the pacer numbers the next frames from its take); a frame the GPU or compositor takes late, which the statistics report only later, can still move a flash a vblank or two from its beep's target at k ≥ 2. A timer run aims by the median present delay and latency of its 16 newest frames that made their slot, so one late return moves no beep.
- **Audio failure** (no device) logs `e audio_failed` and the video carries on.
- **[Unverified]** How IAudioClock's play time relates to the timestamps process loopback puts on the same samples. M3 task 9 measures that constant (CB:1193).

### 4.8 HDR

- **`--hdr auto` (default).** FP16 scRGB when the monitor's `IDXGIOutput6::GetDesc1().ColorSpace` is G2084, else BGRA8.
- **In HDR mode:**
  - The SDR-style elements use sRGB-decoded values × W/80, as Windows composes SDR apps.
  - The patches show nits/80 (1.0 = 80 nits, R08:667), capped at W in `--pattern motion` unless `--hdr-patches`.
  - W is the OS SDR white level (`SDRWhiteLevel/1000 × 80`, R09:462). L_w is `MaxLuminance`, clamped to 400–4,000 (R09:463).
  - The barcode's `hdr` bit is set, and the log records W and L_w.
- **HDR toggles** (M5 G2) recreate the swap chain, set the `hdr` bit from the next frame and log `e hdr_changed`. [PR 8a: a toggle ends the run with `e hdr_changed` and `e end reason=hdr_changed`; the recreation comes with M5's G2, the first tests that toggle HDR.]
- **Expected SDR codes** come from the published PQ and BT.2390 formulas only (M1:192). At L_w 1,000 and W 240 they reproduce the plan's Natural ≈ Y 215 and Match SDR apps Y 235 (PLAN:430; the table is in signals.md §4.2).

### 4.9 QPC log (`testbed.log`)

```
# kairo-testbed 1
h pattern=1 run=93 mode=borderless pace=vsync fps=180 F=180 size=2560x1440 refresh_mhz=179960 hdr=0 sdr_white_nits=- max_nits=- start_hns=<QPC of frame 0>
f <N> <target_hns> <present_hns> <display_hns|->
b <m> <N_f> <target_hns> <played_hns|->
m <N> vblank|slot
e <name> [k=v …]   (ready, activate result=ok|failed, fse result=ok|failed, fullscreen_lost,
                    hdr_changed hdr=0|1, device_lost, no_frame_statistics, no_vblank_timing,
                    statistics_disjoint, audio_failed, audio_device_changed, end reason=…)
```

- **Times** are absolute QPC in 100 ns (core/timeline.rs:88).
  - `display`: the vblank where frame N first appeared, from `GetFrameStatistics` (PresentCount → SyncQPCTime); `-` if unknown or never shown.
  - `statistics_disjoint`: DXGI's statistics were DISJOINT after frames had been reported (a mode change, exclusive fullscreen lost). Their counts start over, so the next frame reported is judged on its own, like the first of the run: its `m` line, if any, is its own, never the `-` frames before it.
  - A frame the statistics haven't reported a second after its present gets `-`; so do frames between two reported ones unless those two kept exact cadence with no number skipped between them and the gap is short: its frames span at most 16 vblanks, and none was given up on. Even a short gap can hide a window's move to composition and back that is shorter than itself (a vblank later, then a vblank sooner); the cap only bounds how long that can be, to 89 ms at 180 Hz.
  - **[Unverified]** for composed borderless and windowed modes. If `GetFrameStatistics` gives nothing through the 3 s warm-up, the log says `e no_frame_statistics`, the pacer takes its vblanks from the monitor's own clock (a thread on `IDXGIOutput::WaitForVBlank`; the grid runs through the earliest of the densest cluster of its wake phases) and, until DXGI's statistics arrive, if they ever do, every `display` is `-`: unknown, not missed. DWM's composition clock isn't used: since Windows 8.1 it follows the primary or fastest display, not necessarily this one. With no clock either, `e no_vblank_timing`, and the grid comes from the loop's own time.
- **Writing.** Each line goes out in one `write_all`. The parser drops a torn last line, as `Trace::parse` does (core/trace.rs:130–165).
- **Privacy.** No device paths, monitor, adapter or PC names, window titles or wall-clock time (CL:16). It is a raw result: `C:\kairo\logs` and `.dogfood/` only (M1:72–74). A committed fixture would be rebased to 0 and needs the owner's OK (M1:195).

### 4.10 CLI, ready file and exit codes

```
testbed.exe --monitor <monitorDevicePath> [--mode borderless|windowed|exclusive] [--size WxH] [--topmost]
            [--activate] [--fps N] [--pace vsync|timer] [--seconds S] [--pattern full|motion] [--load scroll|churn|none]
            [--hdr auto|off] [--hdr-patches] [--beep on|off] [--run-tag 0..127] [--log FILE] [--ready FILE]
            [--stop-on-stdin-eof]
```

- `--fps` defaults to the rounded refresh rate. `--seconds` defaults to 60 and has no cap of its own: devrun's `max_seconds` bounds every run (soaks with verified saves run for hours, PLAN:345), and the OLED's 600 s cap is enforced where the OLED is known (§4.11).
- The testbed exits at `--seconds`, at WM_CLOSE, or at EOF on stdin only with `--stop-on-stdin-eof`, which the harness passes along with a piped stdin. devrun starts every job with a NUL stdin (devrun/run.rs:160), which reads as EOF at once.
- **`ready.json`** is written after the first present: pid, hwnd, client rect, refresh in mHz, adapter LUID, DXGI adapter and output index (valid in this process only), format, mode, fps and `start_hns`. It stays local. It is linked in whole from a temporary file, which fails if a file got there during the run (exit 2) where a rename would replace it; so its folder must be on NTFS, as `C:\kairo\logs` is.
- A run that fails before its log header is known (before its window and client size are settled, a `--size` that doesn't fit included) removes its empty log; one that fails later, before frame 0, writes the header with the failure's time as `start_hns`.
- **Exit codes:** 0 ok · 2 usage · 3 monitor not found or rate refused · 4 device or swap-chain failure · 5 focus or exclusive fullscreen not obtained.

### 4.11 Screens, OLED and the 180 Hz monitor

- Patterns and harness runs go on the 180 Hz monitor (CL:26, M1:93).
- **The full pattern never runs on the OLED**, in M1 or later. Its barcodes and flash sit at fixed places, so they would wear rectangles into the panel even though every cell flips. `pc harness` refuses `capture` and `corpus` there, under any alias that names the OLED's display, and passes `--oled` to `kairo-harness`, which checks the same. `probe` and `sweep` run there: they never ask for another pattern than `--pattern motion`, and with `--oled` the testbed ends after 600 s whatever else hangs, so a trace of 600 s comes out about 10 s shorter, and a sweep's traces share the 600 s (§8.7). OLED runs happen only on agreed days (M1:39, M1:193).
- The 180 Hz monitor must be in SDR for `capture` runs in M1, because the expected codes are SDR: the harness exits 3 if it's in HDR.

### 4.12 PC acceptance (M1:131)

- Each run lasts 20 s on the 180 Hz monitor:
  - borderless at 60, 90 and 180 (vsync);
  - windowed 1280×720 at 60 and 180;
  - borderless timer at 240 and 360;
  - in the attended window, with `--activate` (after its ≥205 s wait): exclusive at 180, and M1:159's checks of the borderless and exclusive testbed as the foreground window, read through `pc status --json`.
- **Pass:**
  - missed vblanks ≤0.1% at fps ≤ refresh in borderless or exclusive mode;
  - display times present and advancing at the refresh;
  - beep played − target within ±1 ms [Estimate];
  - `e activate result=ok` and `e fse result=ok` on the exclusive row;
  - gate 2's capture reads ≥99.9% of barcodes ("a barcode that survives H.264").

---

## 5. The voice-tone process (`kairo-tone.exe`)

```
kairo-tone.exe beeps [--hz 2000] [--offset-ms 500] [--seconds S] [--dbfs -30] [--every-second] [--run-tag N] [--log FILE] [--stop-on-stdin-eof]
```

- **Signal.** A 2 kHz beep, same envelope as the game beep, starting at the absolute QPC whole second + 500 ms, in every second but those left out (§2 item 8), which get no `v` line. With `--every-second` none is left out: `pc harness compare` signals the owner with it.
  - `--dbfs` above −30 is refused (CL:26).
  - On the half-second grid, even 2nd-harmonic distortion of the 1 kHz beep (measured −87 to −107 dB [Mac]) lands at game-beep times, never voice times.
- **Device.** WASAPI shared render only, console default device, the same `audio` module as the testbed.
- **Own image and PID** (M1:55). It exits at `--seconds`, or at EOF on stdin with `--stop-on-stdin-eof` (§4.10).
- **Log** (`tone.log`): `# kairo-tone 1`, an `h` header line, then `v <k> <target_hns> <played_hns|->`, plus `e` lines. At `--seconds` it stops once its last beep has played to its end; at EOF it leaves out the beeps not yet due, even one started in the stream's last moments, and a beep under way may be cut short, as the testbed does (§4.7).
- **Process tree: always a sibling of the testbed, never its child.** The harness starts both. An include-tree on the testbed's PID would otherwise capture the voice tone as Game (PLAN:185, CB:1192).
- **M3 contract items** for the engine harness:
  1. The game-root walk-up "within the install folder" (PLAN:185, CB:772–773) would climb from `testbed.exe` to `kairo-harness.exe`, which sits in the same folder, and from there include `kairo-tone`. The harness hands the engine the testbed's PID explicitly.
  2. Voice chat captures by an image list (PLAN:187), so the harness hands the engine `kairo-tone`'s PID for Voice chat (or adds `kairo-tone.exe` to a dev-only voice list).
  3. A save's cue plays at the save, after the clip's end (PLAN:179; post-roll 0 s, PLAN:264), so "cue absent" in a single clip is vacuous. The harness saves twice, 10 s apart, and checks the second clip (signals.md:307).
- **In M1** it is built, unit-tested and accepted in PR 8's attended run (log only). Gate 2 doesn't start it (video-only); `kairo-harness run --voice` exists from day one.

---

## 6. kairo-verify

### 6.1 Inputs and CLI

```
kairo-verify check <clip.mp4> --profile test|capture|smoke|engine|share|discord|whatsapp|reels|original [--gate m3]
      [--expect FILE] [--testbed-log FILE [--voice-log FILE] [--pressed-at QPC_100NS --length SECONDS [--shortened]]]
      [--cue FILE.wav] [--av-tight] [--voice-included]
      [--decoder linked|cli|none] [--ffmpeg PATH] [--json FILE|-] [--summary FILE|-]
kairo-verify synth --preset 1080p60|1440p60|WxH@fps [--source-hz 180] [--seconds N] [--defect D]
      [--hdr natural|match --lw NITS --sdr-white NITS] [--codec nv12|ipcm [--gop N]] [--wav-dir DIR] --expect FILE
      (frames on stdout; without --wav-dir the expect file lists no tracks, for video-only clips)
kairo-verify mutate undo-faststart|add-elst|set-colr P T M R|remove-colr|set-default TRACK|perturb-stts S D|rotate  IN OUT
kairo-verify corpus build --encoder h264_amf|h264_mf|h264_videotoolbox|ipcm --ffmpeg PATH
      [--hw-index N [--hw-device VVVV:DDDD]] [--presets 1080p60,1440p60] [--finishing h264_metadata] --out DIR
      (h264_amf needs --hw-index; PR 9b added --presets for pc harness corpus)
kairo-verify corpus check DIR [--ffmpeg PATH] [--ffprobe PATH]    (on Windows without --ffmpeg, the linked decoder; --ffprobe since PR 9b)
kairo-verify boxes <clip.mp4>      (box tree; file name and `ilst` keys only; replaces prototypes/scripts/mp4boxes.py)
kairo-verify log <testbed.log|tone.log> [--json FILE|-]    (§4.12's acceptance rules for one run)
```

- **`--testbed-log` and `--voice-log`** take the testbed's and `kairo-tone`'s logs (§4.9, §5). The rates, the run tag, the HDR levels and how the display showed frames (one every k vblanks, or, timer-paced, the newest at each vblank) then come from the log, and the steps the testbed's own misses explain count as the source's (§6.3). Where the log has display times, A/V is exact from the beeps' played times, and voice-only tracks are timed against the tone log; without them A/V falls back to the barcode line, and each track's `via` says which. The tone log is placed on the clip by the testbed's display times, so `--voice-log` needs `--testbed-log` (exit 2 without). A log that doesn't parse is a bad command line (exit 2); its file name is named, never its folder.
- **`--pressed-at` and `--length`** say which moment a save should hold (`content.window`, §6.3): the press's QPC time in the log's unit, which the harness reads itself rather than takes from the engine's answer, and the seconds asked for, which also set `duration`. They need `--testbed-log` and go with `engine` (exit 2 otherwise).
  - `--shortened` says the engine reported a clip that starts later for want of older footage: it may be any length up to the one asked for, except under `--gate m3`, which takes whole 30 s saves.
  - They are for a press while the testbed draws. A save made more than 3 s after its picture stopped counts back from the last picture (`kairo-core`'s `plan_cut`), and this check would call it stale.
- **`log`** judges one run by its log, not a clip, by §4.12's rules:
  - **Missed vblanks** ≤0.1%, judged in borderless and exclusive. At or below the refresh they are the frames with `m` lines, those never drawn, and, with vsync, a `-` just before a frame marked late, except before the first frame reported and the first after `e statistics_disjoint`, which the testbed judges on their own; any other `-` is reported as unknown. A timer-paced run above the refresh is judged both by what showed, the vblanks that brought no new frame, and by its own missed slots, those with `m` lines or never drawn, each ≤0.1%: a loop too slow for its rate still brings a new frame at every vblank.
  - **Display times** in every mode: at or below the refresh, on ≥99.9% of frames and advancing over the run at the frame period ±1% (frames that hold one or two vblanks, at a timer rate that doesn't divide the refresh, average out); above it, on at least 99% of refresh/fps of the frames (the newest at each vblank) with a median interval of one refresh period ±1%. A log with no display time at all fails here. Statistics that came only after `e no_frame_statistics` are judged like any others; the frames before them count as frames without one.
  - **Beeps**, every one played within ±1 ms of its target [Estimate]. The testbed and `kairo-tone` leave out the beeps a stop cut off before their targets (§4.7, §5), so a `-` is a beep that was due and didn't play; `e audio_failed`, or a tone log without beeps, fails; a testbed log without beeps or audio events (`--beep off`) isn't judged.
  - **The exclusive row:** `e activate result=ok`, and `e fse result=ok` with no `e fullscreen_lost` after it.
  - **The end:** `e end reason=seconds` or `stdin`; a log without `e end` (the run was killed) or ending in an error or an HDR toggle fails. The run's length is reported.

  It exits 0 on a pass, 1 on a fail, 3 when the log can't be read and 4 when the summary can't be written.

- **`synth --hdr`** renders the HDR patch row at the chosen curve's SDR codes (Natural: PQ + BT.2390; Match SDR apps: clip) and leaves every other element at its SDR codes, so it tests the patch check alone. It sets the barcode's `hdr` bit and writes `expect.hdr`.
- **`perturb-stts S D`** moves D ticks from sample S + 1 to sample S, so the total duration stays the same.
- **Default decoder:** `cli` when `--ffmpeg` is given in a `dev-tools` build (on any system: an explicit FFmpeg states intent; PR 6); otherwise `linked` on Windows and `none` (structure only) elsewhere; `--decoder` overrides both. A required content check that can't run gives verdict `error` and exit 3.
- **`expect.json`** (written by `synth`, the harness, or later the engine harness from the save request):

  ```json
  {"kairo_expect":1,"pattern":1,"size":[1920,1080],"fps":60,"source_hz":180,"seconds":30,"run_tag":0,
   "hdr":null,"trim":null,
   "tracks":[{"title":"Mix","channels":2,"default":true,
              "tones":{"game":"present","voice":"present","mic":"present","cue":"absent"}},
             {"title":"Game","channels":2,"default":false,
              "tones":{"game":"present","voice":"absent","mic":"absent","cue":"absent"}}]}
  ```

  - `hdr` is `{"curve","lw_nits","sdr_white_nits"}` for HDR-sourced clips.
  - `trim` is `{"first_N","last_N"}` for a Precise-trim export (M7).
  - `cabac` is `false` only for the CI corpus's lossless I_PCM clips, which are CAVLC (§7.2), and only the `test` profile accepts it; absent means CABAC.
  - Tone values are `present`, `absent` or `any` (report-only).
- **Without `--expect`:**
  - `engine` uses PLAN:446's defaults (30 s, Mix + Game + Mic) and runs content checks only if the barcode is found in the first 60 frames. Otherwise they report `skip: no testbed pattern`, which is M4's real game clips. A clip recorded otherwise is judged by an expect file with its own `seconds` and `tracks`: one without a mic (off on Bluetooth headsets, PLAN:259) lists Mix and Game. The gate takes no other tracks than the plan's three.
  - `test` requires `--expect`.
- **`--ffprobe`** is a PC-only parser cross-check. It compares per-packet pts, dts and key flags and the stream fields with ffprobe's JSON; differences are warnings, a field ffprobe leaves out included. A clip's colour is what FFmpeg 9 makes of it: `colr`'s before the SPS's (8.0.1 had it the other way round). `ffprobe.exe` never ships (M1:70).

### 6.2 Checks, part 1: structure (own parser, no decoding)

`container.structure` gates the rest: if it fails, the other structure checks report `skip`. Rules and fixtures are in container.md §6; the essentials:

| Id (container.md) | Rule | Sources |
|---|---|---|
| `container.structure` (C0) | `ftyp` first; valid headers; no box overruns; exactly one `moov`; ≥1 `mdat`; no `moof`/`mvex`/`mfra` (fragmented = fail, exit 1); one of each required `stbl` box; tables agree (N = stsz = Σ stts = Σ ctts); one self-contained `dref`; every sample's bytes inside an `mdat` | PLAN:179, PLAN:271 |
| `container.faststart` (C1) | `moov` before the first `mdat`; only `free`, `skip` or `wide` between `ftyp` and `moov` | PLAN:179, R06:132 |
| `container.no_editlist` (C2) | no `edts` in any track; identity edits fail too | PLAN:179, R09:590, PLAN:237 |
| `video.colr` (C3) | exactly one `colr` of type `nclx`, 1/1/1, full_range 0 | M1:12, R09:683–686 |
| `video.params` (C4) | VUI colour = `colr` when both exist (no `colr`: C3's job); a VUI with no colour description fails in `test`/`capture` and warns elsewhere (CB:478); in-band SPS = `avcC` SPS (bytes differ but checked fields equal: warning); High (100); 4:2:0; 8-bit; `frame_mbs_only`; cropped size = `avc1` = `tkhd`, even; SAR unspecified or 1:1, and `pasp` absent or 1:1; CABAC (`entropy_coding_mode_flag`); level below Table A-1: warning; x264/x265 SEI: fail in `test`. Reported, not judged: the in-band SPS and PPS counts and the filler data units (type 12), which §8.5 reads back for `filler_data` | R09:558, CB:486, R13:801, container.md:218–219 |
| `video.cfr` (C5) | D = T/fps is an integer; samples 2…N (the last included) last exactly D; sample 1 lasts D + E | PLAN:446, PLAN:161, core/cut.rs:221 |
| `av.start_alignment` (C6) | with audio: E ∈ [⌈1,024·T/48,000⌉, ⌈2,047·T/48,000⌉] (328–656 ticks at T = 15,360) and every audio track's first delta = 1,024; video-only: E = 0; the hold (≤42.7 ms) is reported. A lead of 0–1,023 is a fail in `test`/`engine` and a warning for library clips [proposed] | PLAN:179, CB:49 (P8), core/cut.rs:7–12, :50–52; replaces R09:978–979 (M1:189) |
| `video.no_reorder` (C7) | no `ctts`, or only zeros; no B slices; `max_num_reorder_frames` is 0 *when present* (VideoToolbox writes no `bitstream_restriction`, and H.264 E.2.1 would infer MaxDpbFrames); POC rising per IDR period | PLAN:166, core/ring.rs:89, container.md:253 |
| `video.idr_start` (C8) | sample 1 is a sync sample, all-IDR, I slices, `first_mb` 0, parameter sets resolve | PLAN:179, R09:969 |
| `video.gop` (C9) | sync samples = {1, 1+G, …}, G = fps × 1 s; IDR samples = sync samples; no recovery-point SEI on a non-IDR. With `bf=0` this *is* the closed-GOP test (container.md §6 C9). Reported, not judged: the IDR samples that carry their own SPS and PPS, which §8.5 reads back for `header_spacing` | PLAN:166, CB:537 |
| `tracks.layout` (C10) | one `vide` track first; then the expected `soun` tracks in role order with `hdlr` name = `udta/name` = title (Mix, Game, Mic, Voice chat, Everything else [proposed name]); only Mix enabled; one shared non-zero `alternate_group`; channels Mix 2, Game 2, **Mic 1**, Voice chat 2, Everything else 2; no other track types; the video track's `tkhd` matrix is the identity, since players turn or mirror the pictures by any other | PLAN:185–191, CB:50 (P9), CB:573, CB:598 |
| `audio.format` (C11) | `mp4a`, 48 kHz, OTI 0x40, AOT 2 (an SBR-absent extension is allowed), channels = `channelcount`, 1,024-sample frames (the last may be short) | PLAN:191, R09:702–714 |
| `duration` (C12) | `mdhd` = Σ `stts`; `tkhd` and `mvhd` consistent; length per profile (`capture`, `smoke`: `expect.seconds` × fps ± 2 frames); each audio track ends within [−1 tick, +1,024 samples + 1 tick] of the video's end | PLAN:446, core/cut.rs:227–246 |
| `video.single_session` (C13) | one sample entry per track; every `stsc` index is 1 | PLAN:162 |
| `video.bitrate` (C14) | average and peak over sliding 1 s windows; >50 Mbps peak is a warning in recording profiles; export caps fail | CL:31, R13:139, PLAN:245 |
| `export.size`, `export.shape`, `export.tags` | §6.5 | PLAN:243–249 |
| `export.trim` | with `expect.trim`, the first and last barcode N fall within ±1 output frame of `first_N` and `last_N` | PLAN:496 |

### 6.3 Checks, part 2: content (decoded)

| Id | What it reads and computes | Rule |
|---|---|---|
| `decode.clean` | No decode errors: `Frame::has_decode_errors()` and `is_corrupt()` (safe in ffmpeg-next 9.0.0, util/frame/mod.rs:88–99) with the decoder's `err_detect=+crccheck+bitstream+buffer`; in the CLI backend, any decoder error line. Decoded video frames = samples. Decoded audio samples = 1,024 × packets (AAC-LC): with no edit list and `flags2=+skip_manual` nothing trims the short last packet, so its surplus (1,024 − the last `stts` delta) is reported, not failed [Mac: 189 packets, Σ `stts` 193,024, decoded 193,536; FFmpeg 9.0.2 without `skip_manual` decoded 193,024, Windows CI] | any error or other mismatch fails (R09:981) |
| `content.barcode` | §4.6 decode on every frame: readable share, torn frames, minimum margin, run tag vs log/expect | per profile (§6.5) |
| `cadence.drops_dups` | **Barcode line:** robust LS of `pts_i = α + β·N_i` over frames i ≥ 1 (frame 0 is the held P8 frame), refitted 3 times rejecting \|r − median(r)\| ≥ 2 ticks. **Steps:** ΔN from each readable output frame to the next, fed to `cadence::steps` in testbed frames at the nominal source rate F_s (log `fps`, else round(1/β)). Unreadable frames hide nothing: a step over n output frames should be n ticks, and what it is more or less counts as skipped or repeated, the longest hold and the largest step taking the worst case. Repeats and skips are judged as the excess over `cadence.judder`'s ideal (0 at `test`'s source rates). Events are listed as (output frame, N before, N after). With a log, the events the testbed's misses explain count as *source* and are excluded, as far as the screen shows they explain them. Only an event step that touches a run of missed frames can be the testbed's (a step from N to N′ touches N + 1 ..= N′ + 1), and never a step back in time (its numbers only go forward). Where the log's display times say what the screen showed, they decide. Each clean output frame (a new N whose step touches no miss, with reports next to it) allows the capture delays D that put its picture inside its frame's time on screen (a picture at clip time p shows the screen at p − D). The step is the testbed's when one D that the clean frames nearest it allow puts N on screen at its first output frame and N′ at its second, each within a vblank. Those are up to three on each side (within a second), nearest first, each side ending before a frame that would push its delays more than a vblank apart: that frame lies past a jump on that side, such as the capture's own drop or repeat a few frames away. The two sides disagreeing by more than a vblank means the capture's delay jumped at the step (a dropped or repeated picture with its timeline closed up): the capture's. The display times count only near N and N′: at most N′ − N + 1 frames without one on either side, frames never drawn not counted, so a log whose statistics stopped says nothing. A capture that froze, dropped frames or showed a stale picture beside a testbed miss shows a frame the screen had left or not yet shown at the delay its neighbours show, and stays the capture's; lateness carried through frames that kept their cadence is the screen's, as is a delay that drifts, or moves 2 vblanks over 0.4 s or more, around the miss. The tests sweep this: a perfect capture is never blamed (k = 1–3, stalls and late frames mid-clip and in the clip's last 2%, 60 and 120 fps, 12 to 36 phases, delays that rise or fall 2 vblanks over 0.4 s, or rise 2 over 0.4 s and fall back over 0.4 s with the peak 0.15 s before, at or 0.2 s after the miss); a freeze of two output frames is always caught (three at 120 fps), and a dropped frame at the catch-up at every phase at k = 1 (60 and 120 fps) beside misses of 6–7 vblanks. The limits, measured over 36 phases across a whole output frame: a single dropped or repeated picture beside a miss can fit one delay as well as the screen's own and stay the testbed's at any k (at 60 fps a one-frame freeze is caught at two thirds of phases or more at k = 1, a third to two thirds at k = 2 and none to two thirds at k = 3, and at 120 fps at none to a third; a drop at the catch-up at every phase at k = 1–2 at 60 fps, two thirds or more at k = 1 at 120 fps, none at k = 2 at 120 fps, and at k = 3 none to two thirds at 60 fps and none to a third at 120 fps, but at no phase beside stalls and late frames of whole testbed frames, 6, 9 or 12 vblanks): the log can't tell. Around a miss the clean frames nearest the step sit a few output frames from it, so the capture's own drop or repeat within about 3 output frames of the miss at 60 fps, or 5 at 120 fps, can still charge the testbed's steps to the capture, and so can a delay that moves more than about a vblank between the clean frames on the two sides (0.15–0.2 s apart at 60 fps, more beside longer stalls), whether it rises, falls or peaks off the miss; from 2 output frames after the catch-up at k = 1 and 60 fps, from 4 at k = 1–3 and 60 fps, and from 6 at 120 fps, the capture's own drop or repeat can't. Where they can't (no display times near N or N′, no clean frames within a second), a run of m missed frames is taken to have held the screen m frame times longer, and e more where display times show the frames around it came e frame times later than their numbers say, so it explains at most ⌈(m + e + 1)·fps / F_s⌉ + 1 of the steps that touch it, each off its nominal size by at most m + e + 1 frames (a step that touches several runs, by the sum of theirs), and never a step longer than a tick that touches it only through N′ + 1, the step into the frame it held. A single missed frame at 180 fps can't make a 60 fps capture repeat, for example: it is on screen 11 ms | per profile |
| `cadence.judder` | judder-step share (§2 item 12, exact integers on ΔN) minus the ideal: every-vblank delivery at the refresh, the display showing one frame every k vblanks (vsync: from the log, or k/β; else `expect.source_hz`) or, for a timer-paced log, its newest frame at each vblank, replayed through `trace::replay` and classified the same way, worst of 7 phases. p99 \|step − tick\| in 100 ns is reported (from the log's display times where it has them, else β·ΔN) | §2 item 12 |
| `content.flash` | the flash patch's central-50% mean luma vs the frame's barcode midpoint (125.5 if unreadable); onset = first lit frame after an unlit one; F from the log, else round(1/β) checked against lit frames (F ± 1) | `test`: every expected flash found |
| `content.bars` | per frame, PSNR of Y, Cb and Cr over the bars and ramp bands (2 px margin at the band's top and bottom; ramp chroma must stay at 128 ± 2, a warning in exports) against the analytic float reference at clip pixel centres, `x_u = (x + 0.5)·1080/H_out`, converted to BT.709 limited 4:2:0. An unreadable frame is scored against every N between its nearest readable neighbours' N (at most 64; else the line's N̂ ± 2·F_s/fps), keeping the best, so corruption that also hits the barcode can't hide as "unreadable" | min-plane ≥40 dB on **every** frame; never averaged |
| `content.colour_matrix` | the same PSNR against BT.601-limited, BT.709-full, BT.601-full and Cb↔Cr-swapped references | fail if any beats BT.709 limited by ≥6 dB [proposed], naming it |
| `content.bars_lines` | per frame on Y: the largest \|mean residual\| of any row and of any column inside the bands, leaving 16 px at each side out of the columns: the bars scroll right and the ramp left, so new content enters there each frame, which VideoToolbox's good 1080p clip shows as 4.6 codes at x = 0 against 2.3 inside (25/40 Mbps; 3.98 inside at 8 Mbps) [Mac, PR 4b's review] | §6.5 |
| `content.levels` | SDR patches: central-50% mean Y vs 16 + 219·code/255 | ±2 codes |
| `hdr.curve_levels` | HDR patches vs PQ + BT.2390 (Natural), clip (Match SDR apps), or SP3's Reinhard, with L_w and W from the log or `expect.hdr` | ±2 codes; patches at 235 one-sided (PLAN:430) |
| `content.picture` | per frame, the black outside the elements in 8-pixel tiles up to all four edges, 4 u (at least 2 px) clear of them: each tile's worst plane's mean error. The load texture at the middles of its blocks, where neither chroma siting nor a scaler mixes in a neighbour, against the frame's own under `scroll` or `churn`, whichever fits: the worst block row's worst plane's mean error. The texture is judged from 720 lines up, on readable frames | black ≤24 codes, texture ≤25 (§2 item 14) |
| `content.look` | only in a clip without the pattern, a real game's: the longest run of black pictures, of pictures that show the same, and of digital silence (every sample under −90 dBFS) on Mix and Game. A picture is cut into 64 × 36 tiles; it is black when none is over 20 codes, and shows the same as the run's first when none is more than 4 codes from it: a still picture's own coding moved a tile by 3.5 at most, a cursor by 24 and a clock's seconds by 12 [Mac] | none of black for 5 s, the same for 10 s or silence for 10 s, all [proposed], and in a clip under twice as long none for half of it; else a person must look (§6.6). A loading screen fades through black, but one that stays black for 5 s is rare; a menu stands still, but within 10 s its cursor, clock or background mostly moves. A program can't tell either from a broken capture, so this never fails a clip |
| `source.stability` | over the testbed frames the clip shows (its first to last readable N, carried on over any misses that excused its steps, as when a stall is still under way at its end): the log's `m` lines, frames never drawn (gaps in N) and, with vsync, a frame whose display is `-` just before one marked late. Other `-` frames are unknown, not missed (a timer-paced testbed passes frames over by design). A span the log doesn't cover, or barcodes advancing (the median over the clip of the rate across a second) at a rate 0.5% off the log's, means another run's log | testbed misses ≤0.1% of frames [proposed], else "rerun" (the clip isn't blamed); another run's log fails |
| `content.window` | with `--pressed-at`: when the pictures at the clip's two ends were on screen, by the log's display times of the frames their barcodes name. An end that doesn't read, or that the log can't time, goes by the nearest picture that does, within a second; without one, it can't be judged | the last picture was on screen at the press, since the clip ends there (post-roll 0, v1's default), and the first one length earlier or up to 1 GOP before that, since it starts on a keyframe (PLAN:179, CB:669); with `--shortened` it may start later. Both within 2 output frames (the longest hold `engine` allows, which also covers rounding the press to a frame) and 2 vblanks (from a picture's capture time to the panel [Estimate]), 44 ms at 60 fps on 180 Hz [proposed] |

**Audio** (detectors from signals.md §3.3, measured [Mac]):
- **Onset.** Demodulate with a centred 1 ms boxcar, which nulls the other tones (all multiples of 1 kHz). Take the 50% envelope crossing minus the template's own, then refine with the carrier phase over [onset + 10, onset + 90] ms. A beep counts only at ≥−60 dBFS narrowband and f₀ ± 1 Hz. Error through AAC 96–160 kbps: <1 µs.
- **Expected windows.** One for every second of the clip, on every track, whether its beep plays or the schedule leaves it out (§2 item 8). The game's are at each flash, or where the testbed's log says each beep played. The voice's come from the voice log; in a synthetic clip from the flashes; otherwise they are a second apart from the beeps found, with the silent seconds where they fit those best. That last way can't tell sound whole seconds off, and in a clip under 10 s one lost beep can pass for a silent second. The voice beep follows QPC and the flash follows the panel, 0.22 ms/s apart at 179.96 Hz, so in a real clip a flash-anchored window would miss the beep after about 7 minutes of testbed time. The mic marker (+250 ms, every second) and the cue placeholder (+700 ms) appear in synthetic clips only.

| Id | Rule |
|---|---|
| `av.offset` | Per track carrying the game beep: offset_m = a_m − (α_m + β·N_f(m)), where α_m is the 5th percentile of (pts_i − β·N_i) over frames within ±0.5 s of flash m, and N_f = F·m (or from the log). Median, maximum and every event are reported. With logs that have display times: exact A/V = median(a_m − played_m) − p05(pts_i − display(N_i)). Voice-only tracks: from the voice log, each beep searched for ±500 ms around where it puts it and missing if not there (never through the Mix, which shares a delay of the voice path); without one, offset(Mix) + median(Voice − Mix onsets). Each track reports `via`: the testbed's log, the barcode line, or the voice log. Tracks without the expected beep are `skip` (routing owns presence). A beep in a second the schedule leaves silent fails, on any track that carries its tone: the sound is whole seconds off. In a save's Mix a beep that the room hides is counted (`hidden`), not failed: one the detector doesn't find within 0.5 ms of its place on the Game track once the Mic track's sound is added to it, as loud as it is or 3 dB louder. `audio.routing` still wants its level there, which a beep 33 ms from its place no longer has |
| `av.offset_tight` | `engine`: median ≤10 ms, maximum ≤21.3 ms (CB:1193). Warning; required with `--av-tight` |
| `av.inter_track` | the same beep on two tracks agrees within ±0.5 ms [proposed] (one 1,024 grid, PLAN:191), but for one the room hides in a save's Mix, whose start it can move by a cycle, 1 ms |
| `audio.tone_snr` | per beep: least-squares sinusoid fit over [onset + 10, onset + 90] ms with the frequency refined; SNR = tone power / residual; the frequency from an FFT peak with parabolic interpolation. Mix uses a joint fit where windows overlap. Between the first beep and the last: the loudest 10 ms RMS on either channel, 50 ms clear of every beep (an AAC transform spreads one over 42.7 ms) and of the cue, which has its own check |
| `audio.routing` | the narrowband level (single-bin Hann DFT, 80 ms) of each tone in each track's windows, of (L+R)/2, the left and the right, against the expected matrix (present / absent / any); thresholds, and the room in a save's Mix, as in §2 item 16 |
| `audio.cue` | an FFT matched filter against the cue's PCM (`--cue`, or the embedded placeholder until M4 embeds the real asset with `include_bytes!`). NCC ≥0.5 [proposed] and ≥−70 dBFS: present; 0.2–0.5: warning; windows under −90 dBFS RMS count as silence. Expected absent everywhere (PLAN:213). The cue must keep its energy ≥200 Hz from 1, 2 and 3 kHz (requirement for M4) |
| `build.lgpl` | The FFmpeg linked into the process (Windows, whichever decoder runs, since the binary imports it): avutil, avcodec and avformat `license()` all start with "LGPL" (else exit 3 before analysis); the report gives their numeric versions and a SHA-256 of their three `configuration()` strings, since ffmpeg-next exposes no safe `av_version_info()` and `kairo-verify` forbids unsafe. With nothing linked (the Mac and Linux) it passes, noting "spawned, not linked: the cli decoder (<licence>)" or "nothing linked: …" |

### 6.4 Routing matrices

| Configuration | Mix | Game | Mic | Voice chat | Everything else |
|---|---|---|---|---|---|
| `test` golden clips | game, voice, mic ✓; cue ✗ | game ✓; others ✗ | mic ✓; others ✗ | voice ✓; others ✗ | — |
| `engine`, voice consented, plan A | game ✓, voice ✓, cue ✗ | game ✓, voice ✗, cue ✗ | any; mic ✓ if it or the Mix carries the marker | voice ✓, game ✗ | game ✗, voice ✗ |
| `engine`, no voice consent | game ✓, voice ✗ | as above | any | track absent | game ✗, voice ✗ |
| plan B / Win10 before consent (PLAN:188, PLAN:523) | game ✓, voice ✗, cue ✗ | — | any | — | voice ✗, cue ✗ |
| exports (one track) | game ✓; voice ✗ unless `--voice-included` (PLAN:249, PLAN:496); cue ✗ | | | | |

- **The Mic under `--gate m3`** may hold anything but silence: one that never rises above −90 dBFS, one step of 16-bit sound, fails `audio.routing`, since a live microphone's own noise is far louder [proposed]. A mic muted for the whole clip reads the same.

### 6.5 Profiles

R = required (a violation fails the clip); W = warning only; – = not run.

| Check | `test` (gate 1) | `capture` (gate 2, SP2) | `engine` (M3+) | exports |
|---|---|---|---|---|
| structure, faststart, no_editlist | R | R | R | R (`original`: `elst` W, PLAN:237) |
| colr, params, idr_start, no_reorder, gop, single_session | R | R | R (params: VUI without colour W) | R; `reels` closed GOP (R06:156) |
| cfr | R | R | R | R |
| start_alignment | R | R (E = 0) | R | R |
| tracks.layout | from expect | from expect (video only in M1) | Mix (default) + Game + Mic [+ Voice chat, Everything else] | one stereo Mix track (except `original`) |
| audio.format | R | – | R | R |
| duration | expect ± 1 frame | `expect.seconds` × fps ± 2 frames | 30 s ± 1 GOP (PLAN:446) | source ± 1 frame |
| bitrate | W >50 Mbps | W >50 | W >50 | `reels` average ≤25 Mbps R; `discord` by size |
| decode.clean | R | R | R | R |
| content.barcode | 100% readable | ≥99.9% [proposed] | ≥99.9% [proposed] | W |
| drops_dups (excess over the ideal) | 0 repeats, 0 skips, 0 backward | ≤0.5% [proposed], 0 backward | ≤0.5%, 0 backward, longest hold ≤2, max step ≤2 (core/cadence.rs:13–14) | ≤0.5% |
| judder (excess) | 0 | ≤5 pp [proposed] | ≤5 pp | W |
| bars PSNR | ≥40 dB every frame | ≥40 dB | ≥40 dB (W for HDR-sourced clips until SP3) | ≥30 dB [proposed] |
| colour_matrix | R | R | R (W for HDR-sourced clips until SP3) | R |
| bars_lines | R ≤4 codes [proposed]; PC corpus: its calibrated limit (§7.4) | W >4 | W >4 | – |
| levels | R ±2 | R ±2 | R ±2 | W |
| hdr.curve_levels | R when `expect.hdr` | – (SDR in M1) | R when HDR-sourced | W |
| content.picture | R ≤24 / ≤25 codes [proposed] | W | R (W for HDR-sourced clips) | W (`original`: as `engine`) |
| content.look | – | – | without the pattern: R [proposed], as an `error` | as `engine` |
| av.offset | R ≤40 ms every event | – (no audio) | R ≤40 ms; tight pair W (R with `--av-tight`) | R ≤40 ms |
| av.inter_track | R ±0.5 ms [proposed] | – | R | – |
| tone_snr | R ≥35 dB, ±1 Hz, ≤−68 dBFS between beeps [proposed] | – | R on Game and Voice chat; W on Mix and Mic with a mic | R as `test` |
| routing, cue | R | – | R (Mic `any`) | R |
| source.stability | – | R ≤0.1% [proposed] | R | – |
| content.window | – | – | R with `--pressed-at` | – |
| build.lgpl | R (linked code only) | R | R | R |
| export.trim | – | – | – | R with `expect.trim` |

- **`smoke`** (§8.7) is `capture` with judder and source.stability as W, and the length from `expect.seconds`. Its drops_dups warns above 0.5%, and fails when the picture never advances, goes back, or stands still in more than 10% of the frames [proposed], whoever held it, less what a testbed slower than the clip explains.
- **`--gate m3`** (M3's timed gate, PLAN:446) lets only this list decide the verdict, each check with `engine`'s limit:
  - **The plan's:** `container.structure` (the precondition), `duration` (30 s ± 1 GOP), `video.cfr` (60), `video.idr_start`, `video.no_reorder`, `container.faststart`, `container.no_editlist`, `video.colr`, `tracks.layout` (Mix default + Game + Mic) and `av.offset` ≤40 ms on Mix and Game; `--av-tight` adds `av.offset_tight` (task 9, CB:1193).
  - **What the plan's take for granted:** `decode.clean`, `content.barcode`, `cadence.drops_dups`, `content.bars`, `audio.routing` and `content.window`. Without them a save that was black, frozen, silent, undecodable or of another moment passed.
  - With `--testbed-log`, the gate needs the press too: without `--pressed-at` it is an `error`. Without the log it can't judge the moment, and `content.window` says so in its `skip`.
  - The gate's clips are the testbed's, so one that never shows the pattern fails, and a check on the list that had nothing to judge is an `error` (exit 3), never a quiet `skip`.
  - Every other check is still reported but can't flip the verdict, so a miss on its limit goes to an ADR, not the C# question (M1:107).

**Export rules** (`export.*`):
- `share`: H.264 ≤1080p60; exactly one audio track (stereo Mix, enabled); `ilst` keys ⊆ {©nam, ©too}, no `desc`; faststart; no `elst` (PLAN:246, PLAN:249).
- `discord`: `share` plus ≤19,000,000 bytes and (size, fps) on the ladder 1080p60 → 1080p30/720p60 → 720p → 540p (PLAN:243).
- `whatsapp`: `share` plus ≤1080p30 and AAC 128 kbps, both [proposed] (PLAN:244).
- `reels`: `share` plus exactly 1080×1920; 23–60 fps; average ≤25 Mbps; 3 s–15 min; ≤300 MB; AAC ≤48 kHz (PLAN:245, R06:156).
- `original`: `engine` without the duration and alignment rules. It also reports whether the plain Copy rule allows handing over the original (faststart, `avc1`, all `mp4a`, no Voice chat track; PLAN:249).
- Cadence at a non-integer frame rate reports `skip`.

Every limit lives in `profile.rs` with its source string; [proposed] limits carry their Mac evidence; the report repeats both.

### 6.6 Report and exit codes

```json
{"kairo_verify":1,"tool":"0.1.0","pattern":1,"profile":"capture","verdict":"pass",
 "file":{"name":"capture.mp4","bytes":94211873},
 "decoder":{"kind":"linked","libs":{"avutil":"<x.y.z>","avcodec":"<x.y.z>","avformat":"<x.y.z>"},
            "config_sha256":"<hex>","license":"LGPL version 3 or later"},
 "summary":{"video":"h264 High 1920x1080 CFR 60, 1800 frames, peak 38.4 Mbps","audio":"none",
            "content":"1800/1800 barcodes, 0 drops, 0 dups, judder excess 0.1 pp, bars min 47.2 dB"},
 "checks":[{"id":"cadence.drops_dups","status":"pass","required":true,
            "value":{"repeats":0,"skipped":0,"backwards":0,"share":0.0,"ideal_share":0.0,"source_events":0},
            "limit":{"max_excess":0.005,"source":"PLAN:351 [proposed]"},"events":[]}],
 "timings_ms":{"parse":9,"decode":6100,"analysis":900}}
```

- **Statuses:** `pass`, `fail`, `warn`, `skip` (with a reason) and `error` (a required check couldn't run).
- **Verdict:** `fail` if any required check fails; else `error` if any is `error`; else `pass`.
- **A clip that needs a look** (`content.look`, §6.3) is an `error` too, exit 3, and never a `pass`: nothing in it proves it right. Its detail starts with `needs a person's look:` and names each stretch and its time; the text summary shows it as `LOOK`. That is no new verdict or exit code, so every script that trusts only `pass` and 0 already refuses such a clip.
- **Events:** the first 100 are listed, plus a count.
- **The text summary** fits one screen: one line each for container, video, content and audio.
- **The FFmpeg build string** (`n9.0.2-17-g2a571b6068`) comes from `KAIRO-PIN.json` into `harness.json`, not from `kairo-verify`. The example's licence string assumes the pinned LGPL build is LGPL v3, as deny:34 records.
- **Never in a report:** directories, device paths, PC, monitor or adapter names, `ilst` tag values (keys only), pixels or samples (CL:16, M1:96).
- **Exit codes** (`check`): 0 pass · 1 fail (a fragmented file included: a fragmented Kairo save is a defect) · 2 usage · 3 cannot evaluate (not an MP4, no `avc1` track, unreadable, a required decoder missing, a non-LGPL FFmpeg, a non-UTF-8 path, or a clip only a person can judge) · 4 internal.
  - `corpus check`: 0 only if every clip behaves as its manifest says; 1 if one doesn't; 3 when the corpus can't be judged (a manifest or clip refused, a decoder that can't start, a non-LGPL FFmpeg linked).

### 6.7 Performance budget

| Step | 30 s 1440p60 clip on the PC |
|---|---|
| Parse | <50 ms |
| Decode (linked, frame threads) | 3–6 s [Estimate] |
| Analysis | ≈0.3 ms per frame [Estimate] |
| Total | **≤15 s** |

- **How analysis stays cheap.** One pass per frame sums each band's columns (Σy, Σy²) and rows (Σy). The reference is 1-D, so each reference's PSNR follows from those sums in O(width), and the row and column line errors come from the same sums. The four colour-matrix references then cost almost nothing; scoring pixel by pixel would be about 6 M operations per 1440p frame.
- Memory stays flat for the pictures (streaming), so M13's 60-minute files work (PLAN:544). The sound of at most the first 10 minutes is held while it is judged: 230 MB for a stereo track, (L+R)/2 and (L−R)/2, about 1 GB for five tracks. The loop filter is never skipped.
- On the Mac the CLI pipe moves about 5.6 GB of yuv420p for a 30 s 1080p clip: 30–60 s [Estimate].
- In-process structure-only mode (`--decoder none`) takes milliseconds. Recommendation for M3: the engine's post-save verify calls `kairo_verify::check` structure-only instead of `avformat_find_stream_info` (CB:675). It also sees moov-first, `elst`, `colr` and the GOP. M3 decides.

---

## 7. Gate 1: good and bad clips

### 7.1 The synthetic source

- `kairo-verify synth --preset 1080p60 --source-hz 180 --seconds 30` renders pattern v1 at the clip size: output frame k shows content N = k·(source/60), so 3k at 180 Hz.
- It writes NV12 to stdout (or Annex B I_PCM with `--codec ipcm`), one 48 kHz WAV per track, and `expect.json`.
- **Tracks:**

  | Track | Content | AAC |
  |---|---|---|
  | Mix (default) | game + voice + mic marker | 160 kbps stereo |
  | Game | 1 kHz at k s, but for k = 3, 13, … (§2 item 8) | 160 kbps stereo |
  | Mic | 3 kHz marker at k s + 0.25 s, mono | 128 kbps mono |
  | Voice chat | 2 kHz at k s + 0.5 s, but for k = 2, 12, … | 160 kbps stereo |

  All tones are −30 dBFS peak and never overlap, so the Mix also peaks at −30 dBFS.
- **Good clips:**
  - `good-1080p60`: source 180 Hz, Recommended 25/40 Mbps.
  - `good-1440p60`: source 360 Hz, High 36/50 Mbps (PLAN:173–174, R13:126–127).
  - `good-hdr-1080p60` (an extra): `--hdr natural --lw 1000 --sdr-white 240`, Recommended. It must pass `hdr.curve_levels`; Natural and Match differ by 5.6–20 codes at 203, 240 and 400 nits (requirements.md §4.4).

### 7.2 Encode recipes (identical mux on every encoder)

Each corpus encodes every video variant once into a video-only MP4, then muxes each clip from it with `-c:v copy` and that clip's WAVs. The intermediate has no audio lead (`stts` (N, 256)); the mux applies the P8 hold once (sample 1 = 584 ticks), exactly as a one-pass encode does. Stream-copying a *finished* clip applies it twice (912 ticks) [Mac: crit `work/from_vonly.mp4` vs `remux_audio_only.mp4`]. The mux opens no encoder session.

```
# 1. video, one encoder session per video variant
kairo-verify synth --preset 1080p60 --source-hz 180 --seconds 30 [--codec ipcm] --wav-dir . --expect good-1080p60.expect.json |
ffmpeg -hide_banner -nostdin -loglevel verbose -y [-init_hw_device d3d11va=kd:<index>]    (PC: -loglevel debug, §8.5)
  <INPUT> <VIDEO> -an -movflags +faststart -use_editlist 0 v-good-1080p60.mp4
# 2. mux, no encoder session
ffmpeg -hide_banner -nostdin -loglevel verbose -y -i v-good-1080p60.mp4
  -i mix.wav -i game.wav -i mic.wav -i voice.wav -map 0:v -map 1:a -map 2:a -map 3:a -map 4:a -c:v copy
  -c:a aac -b:a:0 160k -b:a:1 160k -b:a:2 128k -b:a:3 160k
  -metadata:s:a:0 title=Mix -metadata:s:a:0 handler_name=Mix   (likewise Game, Mic, Voice chat; language=und)
  -disposition:a:0 default -disposition:a:1 0 -disposition:a:2 0 -disposition:a:3 0
  -movflags +faststart -use_editlist 0 good-1080p60.mp4
```

`SETPARAMS` below stands for `-vf setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv`.

| Corpus | `<INPUT>` | `<VIDEO>` |
|---|---|---|
| **PC** (AMF, NV12 in system memory on the LUID device; CL:31) | `-f rawvideo -pix_fmt nv12 -video_size 1920x1080 -framerate 60 -i pipe:0` | `SETPARAMS -pix_fmt nv12 -c:v h264_amf -usage transcoding -quality balanced -rc vbr_peak -b:v 25M -maxrate 40M -bufsize 40M -rc_init_occupancy 30000000 -g 60 -vbaq 1 -preanalysis 0 -high_motion_quality_boost_enable 0 -preencode 0 -bf 0 -max_b_frames 0 -frame_skipping 0 -filler_data 0 -coder cabac -profile:v high -header_spacing 60 -async_depth 4` (PLAN:166, CB:483–488, R13:802) |
| **Mac** (stand-in) | as PC | `SETPARAMS -c:v h264_videotoolbox -b:v 25M -maxrate 40M -g 60 -bf 0 -profile:v high` |
| **Media Foundation** (`h264_mf`, only for a whole corpus built with it by hand) | as PC | `SETPARAMS -pix_fmt nv12 -c:v h264_mf -hw_encoding 1 -b:v 25M -maxrate 40M -g 60 -bf 2 -profile:v 100`. `h264_mf` has no named profiles, so High is its number (PR 5's review: `high` stops FFmpeg before the encode); without it Media Foundation encodes Baseline, which can't carry B-frames. FFmpeg takes the first hardware MFT that starts and logs its name, never its adapter (mf_utils.c, `ff_instantiate_mf`), and the PC has two GPUs (M1:63), so it can't stand in for AMF: §8.9 wants the adapter checked |
| **CI** (lossless, `--codec ipcm`) | `-f h264 -r 60 -i pipe:0`. `-r` as an input option makes the CLI count frames. With only the raw demuxer's `-framerate 60` (its default is 25 fps), FFmpeg 8.0.1's CLI times the packets in whole microseconds, so 96 of 240 samples last 20,001 ticks of 1.2 MHz and `video.cfr` fails; with `-r 60` every sample lasts 256 ticks at T = 15,360 [Mac] | `-c:v copy -color_primaries bt709 -color_trc bt709 -colorspace bt709 -color_range tv`. A stream copy can't filter, but colour options on a copy do write `colr` [Mac] |

- **The I_PCM writer** (about 300 lines on top of the parser tests' bit writer) produces 480×270 (coded 480×272 with SPS cropping), 60 fps, 4 s clips.
  - High profile with CAVLC (`expect` sets `cabac:false`), VUI colour 1/1/1/0, `poc_type` 2.
  - IDR I slices every `--gop` frames (default 60). In between, **P slices made only of I_PCM macroblocks**, so the stream is lossless while only IDRs are sync samples.
  - The SPS and PPS precede every IDR, as AMF's `-header_spacing 60` does.
  - [Mac] FFmpeg 8.0.1 muxes it by stream copy into a clip whose decoded frames equal `synth`'s NV12 output byte for byte, with only the IDRs in `stss` and `colr` from the copy options.
  - Each clip is about 47 MB.
- **The resulting file** (P8, as in Kairo's saves): video sample 1 lasts 584 ticks (256 + 328), so E = 328, an audio lead of 1,024. No `elst`. A/V exact [Mac]. `corpus check` asserts E = 328 at T = 15,360 for every clip except `bframes`.
- **Spacing and log checks.** On the PC the builder runs one encode at a time, ≥1.5 s apart (M1:94). An encode fails on `has not been used for any stream`, and unless its log shows:
  - `Using device kd (type d3d11va) with h264_amf encoder.` (ffmpeg_enc.c `hw_device_setup_for_encode`) and `AMF via D3D11.` (hwcontext_amf.c:760);
  - `Selecting d3d11va adapter N` and `Using device vvvv:dddd (…)` (hwcontext_d3d11va.c:660, :673). FFmpeg prints the first before it looks the index up, and without the second it fell back to the default adapter, so both are required, `--hw-index` is required with `h264_amf`, `--hw-device` (from the harness's LUID lookup, §8.3) names the pair the log must show, and the manifest records the index and pair it got (PR 5's review);
  - the mapping line `-> h264 (h264_amf)` and, under `Output #0`, a video stream line containing `nv12(tv, bt709` (line shapes checked on 8.0.1 [Mac]).
- **B-frame warnings.** `h264_amf` runs its B-frame capability block whenever `-bf` or `-max_b_frames` is set, 0 included, and warns on a GPU without H.264 B-frames or when `GetCaps` fails (amfenc_h264.c:476–526). The warnings are never fatal, since the output decides: C7 for `bf=0` encodes, and for `bframes` whether its video holds B-frames (§7.3).
- **The start of AMF's rate buffer.** `-rc_init_occupancy` is three quarters of the peak, FFmpeg's own default (encode.c:836), but at most 33,554,431. FFmpeg multiplies it by 64 in 32 bits (amfenc_h264.c:347), so by default a buffer above 44.7 million bits gives the driver a negative number: −37 at High's 50M, where 0 to 64 stand for empty to full. With the limit it is 42 there, and 48 at 40M (PR 73's review).
- **AMF's VUI colour [Unverified].** `colr` 1/1/1/0 is certain: movenc writes it from the stream's colour fields (movenc.c:2944–2952), which the CLI copies from the `setparams` frames (ffmpeg_enc.c:265–270). The VUI is the unknown, since `h264_amf` only passes the properties on (amfenc_h264.c:277–296). If the PC corpus fails C4's colour rule, it is rebuilt with `corpus build --finishing h264_metadata`: the builder adds the LGPL bitstream filter `-bsf:v h264_metadata=video_full_range_flag=0:colour_primaries=1:transfer_characteristics=1:matrix_coefficients=1` (after checking `ffmpeg -h bsf=h264_metadata`), records it in the manifest's `finishing`, adds it to the §8.4 capture command, and notes for M3 that the engine needs the same fix.

### 7.3 Bad clips: one defect each (M1:26, M1:188)

All are made from `good-1080p60`'s recipe with one change. "Synth" means the same video command with one `--defect`, a new video encode. Audio-only defects mux the good clip's video-only intermediate with their own WAVs (§7.2), so they open no encoder session. Container defects are box edits of the finished good clip. Frame positions scale with the clip: k_d = 60·⌊frames/120⌋ + 30, midway between two flashes near the middle (frame 930 of 1,800; 150 of CI's 240).

| Clip | Defect | Exact recipe | `must_fail` | `may_fail` |
|---|---|---|---|---|
| `drop1` | dropped frame | synth `drop@k_d`: N_k = 3k for k < k_d, then 3(k + 1) | `cadence.drops_dups` (1 skip) | — (after the drop the video runs one tick early, so A/V reads +16.7 ms, under 40) |
| `dup1` | duplicated frame | synth `dup@k_d`: N_k = 3k for k < k_d, then 3(k − 1) | `cadence.drops_dups` (1 repeat) | — (A/V reads −16.7 ms after it) |
| `judder` | 90/s on 180 Hz under a 60 fps pacer | synth `judder`: N_k = 3k − (k mod 2), steps of 11.1 and 22.2 ms (core/trace.rs:410) | `cadence.judder` (100% vs 0%) | — |
| `av50` | audio 50 ms late | every WAV starts with 2,400 samples of silence (end trimmed), muxed with the good video-only intermediate; the manifest requires it to measure +50 ± 1 ms | `av.offset` | — |
| `bars` | corrupted bars | synth `corrupt-bars`: 1 px luma lines (Y ±48) every 16 px, both directions, inside the bars band, every frame, applied to the encoder's input as DCC damage would be (R13:113) | `content.bars` | `content.bars_lines` |
| `bframes` | B-frames | the same synth with `-bf 2 -max_b_frames 2` on `h264_amf`. If AMF's session succeeds without B-frames (the GPU has none, so AMF warns and disables them, amfenc_h264.c), the clip is reported as missing until the Mac's VideoToolbox `-bf 2` clip is copied into the PC corpus. A session that fails stops the build, as any other video's does | `video.no_reorder` | per encoder, filled in from its first run (VideoToolbox also fails `video.cfr`, `video.gop` and `av.start_alignment` [Mac]) |
| `nofaststart` | moov last | `mutate undo-faststart` (ftyp, mdat, moov; every `stco`/`co64` shifted) | `container.faststart` | — |
| `editlist` | edit list | `mutate add-elst`: an identity `elst` in every trak, offsets fixed | `container.no_editlist` | — |
| `colr` | wrong `colr` | `mutate set-colr 6 6 6 0` in place; the VUI untouched | `video.colr`, `video.params` | — |
| `swapped` | Game ↔ Voice chat | synth `swap-game-voice`: the Game WAV carries the 2 kHz beeps and the Voice chat WAV the 1 kHz beeps; titles in place; muxed with the good video-only intermediate. The swap the container can't see (both stereo, container.md C10) | `audio.routing` | — |

**Extras** (not gate items; one failing clip for each remaining check, M1:119):

| Clip | Recipe | `must_fail` | `may_fail` |
|---|---|---|---|
| `nocolr` | `mutate remove-colr` | `video.colr` | — (C4 compares colour only when a `colr` exists) |
| `two-defaults` | `mutate set-default Game` | `tracks.layout` | — |
| `vfr` | `mutate perturb-stts 100 128`: sample 100 lasts 384 ticks and sample 101 lasts 128, so the total is unchanged | `video.cfr` | — |
| `gop2s` | encode with `-g 120` (I_PCM: `--gop 120`) | `video.gop` | — |
| `bars-sparse` | synth, +24 every 64 px | `content.bars_lines` | `content.bars` (40.9 dB on VideoToolbox, 0.9 dB above the limit [Mac]) |
| `unreadable` | synth: barcodes garbled in 5 frames | `content.barcode` | — |
| `cue` | placeholder cue in Mix: 600 Hz for 100 ms, then 1,500 Hz for 120 ms, at +700 ms in each second (moved from +750 in PR 5's review: there it began just as the next flash's ±250 ms beep search opened), −30 dBFS | `audio.cue` | `audio.tone_snr`: it sounds between the beeps |
| `leak` | the voice's beeps at −40 dBFS in Game | `audio.routing` | — |
| `noisy` | white noise at −55 dBFS RMS in Game: tone SNR ≈22 dB, while the absent windows peak at −77 dBFS, so routing still passes [crit: noisy_routing.py, re-run] | `audio.tone_snr` | — |
| `curve-swap` | synth `--hdr match`, expected `natural` | `hdr.curve_levels` | — |
| `av1000` | every WAV starts with 1 s of silence, as `av50`'s with 50 ms: each beep lines up with the next flash, and only the seconds left silent show it | `av.offset`, `audio.routing` | — |
| `voice-stops` | no voice beep in the second half, on Voice chat and Mix | `audio.routing` | — |
| `dead-right` | the stereo WAVs' right channel silent | `audio.routing` | — |
| `bottom-edge` | synth: the last 8 rows (8 u) of every frame zero, which shows as green | `content.picture` | — |
| `rotated` | `mutate rotate`: the video track's matrix turns the pictures 90° | `tracks.layout` | — |

Structure checks without a real-file extra are covered by the in-code builder (§9).

### 7.4 Manifest, judging and evidence

```json
{"kairo_corpus":1,"pattern":1,"encoder":"h264_amf","ffmpeg":"n9.0.2-17-g2a571b6068","finishing":[],
 "calibration":{"content.bars_lines":{"limit_codes":null,"source":"the PC's calibration: 2 × its worst good clip, at least 4 and at most 8 codes (README §7.4), set by corpus check into corpus-report.json"}},
 "clips":[{"file":"good-1080p60.mp4","expect":"pass","profile":"test"},
          {"file":"drop1.mp4","defect":"drop@930","must_fail":["cadence.drops_dups"],"may_fail":[]}]}
```

- `ffmpeg` is the spawned `ffmpeg -version` line.
- `corpus check` runs `check --profile test --expect <clip>.expect.json` on every clip. It passes only if:
  - every good clip passes;
  - every bad clip fails all of its `must_fail` checks;
  - no clip fails anything outside `must_fail ∪ may_fail`;
  - every clip except `bframes` has E = 328, and `av50` measures +50 ± 1 ms.
- **PC calibration** (risk 10). `corpus check` checks the good clips first, sets the PC corpus's line-error limit to 2 × their worst line error, but at least 4 and at most 8 codes, checks them again under it if it moved, and only then judges the bad clips; the limit goes into `corpus-report.json`'s `lines`, while the manifest's `calibration` keeps `null` for a PC corpus. The Mac and CI corpora keep 4 codes.
  - The ceiling is there because a defect in every AMF session is in the good clips too: without one it raises the limit it is judged by, and gridlines of 10 codes in every clip passed (PR 9b's review, with a stand-in encoder on the Mac). With it, a good clip above 8 codes fails `content.bars_lines` by its own name.
  - The 8 is provisional until gate 2's AMF data exists. The Mac's good clips read 2.3 to 2.5 codes, so AMF's may be three times worse and still pass; `bars-sparse`, the defect the check is for, reads 27.
- **What is judged** (PR 5's review). The rules come from the build's recipes, not the manifest: the manifest must list every recipe's clip once with the recipe's rules, and each clip must have the size and FNV-1a hash the build recorded, so a clip left out, loosened, swapped or edited is refused (exit 3). `drop1` must count one skip and `dup1` one repeat. A PC corpus whose card makes no B-frames is incomplete (exit 1) until the Mac's `bframes` is copied in, which is then judged by the Mac's rules. For each clip `corpus-report.json` names the encoder that made it, so a copied-in `bframes` says `h264_videotoolbox`, and the log of its encoder session.
- **Gate-1 evidence**, one line each in the gate report (M1:209):
  1. **Mac corpus** (VideoToolbox): formal (M1:119).
  2. **PC corpus** (`h264_amf`): run in the first attended AMF session (M1:130). It also gives the AMF SPS fields, which the bit writer rebuilds as a parser test vector so no PC bytes are committed (M1:74, M1:195), plus the clean AMF PSNR floor and line error.
  3. **CI I_PCM corpus** green on `main`: every defect except `bframes`.
- **Precision assertions** (tests, not profile limits): golden clips measure \|A/V\| ≤1 ms, bars ≥55 dB (I_PCM) and margin ≥0.9.

### 7.5 Where clips live

- **Mac:** `.dogfood/corpus-mac/<stamp>/` (the newest 2 are kept).
- **PC:** `C:\kairo\logs\corpus-<stamp>\`. A run whose first checks passed, so not a refused one, keeps the newest 2 folders that hold a whole corpus, beside its own; so two stay whatever becomes of it. Only reports come back, to `.dogfood/harness/<stamp>/` beside the job's reset-check markers (PR 9b; this design first said `.dogfood/corpus-pc/<stamp>/`), and for a run that didn't pass, `kairo-verify`'s output, the FFmpeg log that says why and the good clips' AMF logs (§8.7).
- **CI:** the runner's temp folder, never uploaded.
- **Nothing is committed** (CL:18, M1:119). The VideoToolbox SPS vector is a Mac parameter set; AMF's is rebuilt in code.

---

## 8. Gate 2: the unattended harness flow

### 8.1 Preconditions

- **Merged:** PRs 6 (linked decoder and DLL deploy), 7 (display), 8 (testbed) and 9 (harness).
- **The PC's FFmpeg re-pinned** to n9.0.2-17 (M1:156), and the first attended AMF session done (M1:130).
- **Displays on, nobody at the keyboard.** `pc status`'s IDLE needs 10 minutes without input (M1:90), and M1:35 leaves Windows' screen-off timer as it is. On a timer of 10 minutes or less the screens go dark exactly when IDLE begins [the owner's timer is Unverified]. So:
  - In the attended window the owner says "go" in chat and steps away. Claude checks `pc status` (no fullscreen window in front) and starts each job at once with `--force`, which needs the owner's OK in that session (tools/mac/pc:8). `abort_on_input` stays on.
  - `kairo-harness` and the testbed hold `ES_CONTINUOUS | ES_DISPLAY_REQUIRED` from phase 0 to exit, and phase 2 exits 3 "display off" if display times don't advance. Nothing wakes a display with input.
  - [Unverified] Whether `ES_DISPLAY_REQUIRED` wakes a display that is already dark, and whether WGC delivers while the displays sleep. PR 8's attended run checks both with the owner present.
  - Runs while the owner is away wait for the safety stops (M1:97, M1:129, M1:196) and the agreed test days (M1:35).
- `pc doctor` passes. The owner is signed in and unlocked, with no RDP (CB:1175). The 180 Hz monitor is in SDR.

### 8.2 The job (`.dogfood/jobs/`, since it names a monitor; M1:73)

```json
{"id":"harness-<stamp>","cmd":["C:\\kairo\\bin\\current\\kairo-harness.exe","run","--run-id","harness-<stamp>",
 "--monitor","<180 Hz device path>","--mode","borderless","--output","1920x1080@60",
 "--seconds","30","--profile","capture","--capture","gfxcapture","--loglevel","debug"],
 "cwd":"C:\\kairo\\logs","max_seconds":240,"abort_on_input":true,"window":"hidden"}
```

`<stamp>` is `yyyyMMdd-HHmmss` UTC, and `--run-id` repeats the job's id, which names the run folder: the harness refuses any other form, and a folder that exists already (exit 2). `--seconds` takes 5 to 60, and `max_seconds` is S + 210. `--testbed-fps` is there only when it was asked for: without it the harness takes the monitor's own refresh rate, so one that runs at 170 or 175 Hz isn't refused. This version runs `--mode borderless` only: exclusive needs `--activate`'s idle wait of at least 205 s, and a windowed capture of the window frame is unverified; gate 2 needs neither.

The schema is M0's (M0:72, core/job.rs:37). devrun stops the whole job tree on owner input or on time (devrun/run.rs:187–203). It waits for every process of the job to exit, so the harness kills any leftover child before it exits.

### 8.3 `kairo-harness run`: phases and limits

| Phase | What | Limit | Typical [Estimate] |
|---|---|---|---|
| 0 setup | Run folder `harness-<stamp>\` first, so every later way out leaves `harness.json`; no error dialogs for the children (`SetErrorMode`); hold `ES_DISPLAY_REQUIRED`; prune to the newest 5; ≥2 GB free (`GetDiskFreeSpaceExW`); refuse if any process named `ffmpeg.exe` is running (a Toolhelp snapshot by name; one session at a time, M1:94); FFmpeg, its pin file, the testbed and kairo-verify present; resolve device path → rect, refresh, HDR (exit 3 if HDR), LUID → DXGI index and vendor:device (and, for `ddagrab`, the DXGI output index); pick a run tag; write `expect.json` | 5 s | <1 s |
| 1 testbed | `testbed.exe --monitor … --mode borderless --topmost --fps 180 --seconds S+120 --stop-on-stdin-eof --run-tag T --log testbed.log --ready ready.json --beep off` (stdin piped; `--beep on` and `kairo-tone` beside it with `--voice`); wait for `ready.json`, check it (its pid, the LUID, BGRA, the refresh, the mode and rate) and the log's header. S + 120 s outlasts phases 1–4 | 15 s | 1–2 s |
| 2 warm-up | A judgement from the log 3 s after the testbed was ready, then one every second until one is steady, each over the last second of frames: ≤1% of them missed; presents a frame period apart ±1% (median); and, without `e no_frame_statistics`, display times on ≥90% of them a frame period apart ±1%. So a few late frames while Windows settles the window cost a second, not the run. None steady by 10 s: exit 3 with the last second's reason ("display off" among them) and the frames due, missed and displayed, in it and in the best second. `e no_vblank_timing` ("display off") refuses at once | 10 s | 3 s |
| 3 capture | §8.4, `-t S`, killed 30 s after the expected end | S + 30 s | 32 s |
| 4 stop | Close the testbed's stdin, wait for `e end`, kill after 5 s | 5 s | <1 s |
| 5 verify | `kairo-verify check capture.mp4 --profile capture\|smoke --expect expect.json --testbed-log testbed.log --json verify.json --summary verify.txt` | 120 s | 10–15 s |
| 6 report | `harness.json`: phase times, exit codes, the adapter check, the read-back table (§8.5), the FFmpeg pin from `KAIRO-PIN.json` and its licence, verify's verdict; the summary on stdout (the job's `out.log`) | — | <1 s |

- The harness exits **0 whenever a report exists**: gate 2's check is the report, not a pass (M1:27). kairo-verify's exit 3 with a report whose verdict is `error` is a report too.
- **Other exit codes:** 1 a component failed or timed out · 2 usage · 3 environment refused (monitor not found, OLED, HDR, disk, another ffmpeg, display off, unsteady frames, a window over the testbed's with `ddagrab`) · 4 encoder read-back failed (adapter mismatch, a missing device, AMF or NV12 line, an unused option) · 5 internal.

### 8.4 Capture command

```
ffmpeg.exe -hide_banner -nostdin -loglevel debug -n
  -init_hw_device d3d11va=kd:<index from the LUID> -filter_hw_device kd
  -filter_complex "gfxcapture=hwnd=<from ready.json>:max_framerate=360:capture_cursor=0:display_border=0,
     fps=60,hwdownload,format=bgra,
     scale=w=1920:h=1080:flags=bicubic+accurate_rnd+full_chroma_int+full_chroma_inp:out_color_matrix=bt709:out_range=tv:out_chroma_loc=left,
     format=nv12,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv[v]"
  -map "[v]" -t 30 -fps_mode cfr -r 60
  -pix_fmt nv12 -c:v h264_amf <the §7.2 AMF options, -usage … -async_depth 4, with -b:v 25M -maxrate 40M -bufsize 40M -g 60>
  -movflags +faststart -use_editlist 0 capture.mp4
```

| Choice | Why (sources) |
|---|---|
| `gfxcapture` by `hwnd` | WGC, the engine's API (PLAN:149, CL:8). Window capture keeps notifications out (PLAN:154). By handle, so FFmpeg enumerates no other window titles (CL:16) |
| `max_framerate=360` | MinUpdateInterval = 1/max_framerate (vsrc_gfxcapture_winrt.cpp:377–378): 2.78 ms, half a refresh, so every composition is eligible (R08:415). One full refresh (180) undershoots: R08 measured about 45/s at 1/60 s on 60 Hz (R08:391–399) and CB:301 forbids it. Under R08's model a 179.96 Hz panel then gives ≈115/s with 46–49% judder steps, against 180/s and ≤1.9% at 360 [crit: interval_sim.py, re-run]. `fps=60` before `hwdownload` reads back only 60 frames/s |
| One D3D11VA device | Without it, `gfxcapture` creates its device on the default adapter (winrt.cpp:1221) and the encoder on another. The CLI hands h264_amf the single d3d11va device (ff: ffmpeg_enc.c `hw_device_setup_for_encode`; ffmpeg_hw.c returns none if there are two). The log must show gfxcapture's `Using provided hw_device_ctx` (winrt.cpp:1219; otherwise `Created internal hw_device_ctx`, :1229) and `AMF via D3D11.`. The PC has an iGPU and a dGPU (M1:63) |
| swscale BT.709 limited, left-sited chroma, then NV12 | AMF gets NV12 only (CL:31). `scale_d3d11` sets no colour space, and D3D11 then defaults to BT.601 (architecture.md §2.6); the `content.colour_matrix` check would catch that. `colormatrix` is GPL-only (never used). `full_chroma_inp` + `out_chroma_loc=left` match the reference's chroma siting: Cb 60.2 / Cr 58.9 dB before encoding, against 50.5 / 51.8 dB without, with a 30.9 dB colour-matrix margin and the same speed [Mac: crit swscale_chain_results.json] |
| `setparams`, `-pix_fmt nv12` | §2 item 5: the only way the CLI tags primaries and transfer on 9.0.2; NV12 stated, not negotiated |
| `-use_editlist 0 +faststart -bf 0 -g 60`, every AMF option listed | PLAN:166, PLAN:179, CB:483–488; peak 40 Mbps ≤ 50 (CL:31). The AMF options and the BT.709 tags come from `kairo_core::ffmpeg_cli`, which `corpus build` uses too, so the PC corpus and the capture give AMF the same; only the capture converts BGRA to NV12, so the corpus, whose NV12 comes from `synth`, doesn't test that step (§9 plans a Mac rehearsal of it, not built yet); `-n`, since the folder is new |
| Video only | Stereo Mix stays off (M1:187) |
| `ddagrab` fallback (risk 14) | `ddagrab=output_idx=<from kairo-display>:framerate=360:draw_mouse=0:offset_x=…:offset_y=…:video_size=<testbed client rect>`. Its defaults are 30 fps with the cursor drawn, and its pts are arrival times (vsrc_ddagrab.c:112–117, :1161, :1232). The harness refuses it without the crop, but a borderless testbed's crop is the whole monitor, and `ddagrab` records whatever lies over it, notifications included (docs/research/01-video-capture.md:80): see below |

- **`ddagrab` and other windows.** Before FFmpeg starts, every 250 ms while it records and once it has ended, the harness counts the windows that lie over the testbed's: above it in the z-order (`GetWindow`), shown (visible, and not cloaked as the shell's hidden windows are) and overlapping it. It asks each for its place (its visible edges, without the invisible borders Windows adds for resizing), never its title, class or process. One at the start refuses the run before anything is recorded; one seen later deletes `capture.mp4`. Both exit 3, with the most seen at a time (`windows_over` in `harness.json`). If the test window itself went away, which bares the desktop, the clip goes too.
  - A see-through overlay counts, since only its place is known.
  - [Unverified] Whether the z-order shows notifications: before a `ddagrab` run, ask the owner to turn on Do not disturb (Kairo changes no Windows setting).
  - A run that devrun stops can't delete its clip, which stays on the PC without a moov (§8.9).
- **Expected result.** Content steps of 3 testbed frames, with a ±1 testbed-frame beat blip about every 25 s on a 179.96 Hz panel [Estimate]. That is ≪5 pp of judder and no drops, so the clip should pass `capture`.
- **Optional, not a gate item.** `--capture-rate 90` sets `max_framerate=120` (8.33 ms, 1.5 refresh periods), which R08:415 says delivers 90/s at 180 Hz; the clip must fail `cadence.judder`. `max_framerate=90` would sit exactly on two refresh periods and undershoot like 180.

### 8.5 Read-back (M1:27, "every option set and read back")

The CLI can't call `av_opt_get` (CB:534), and `h264_amf` ignores the result of almost every property it sets (amfenc_h264.c:268–296, :548–590). A quiet log therefore proves little. The gate report lists each option as verified or "set, not read back":
1. **From the bitstream** (`kairo-verify`): profile High; CABAC; IDR every 60 (`-g`); no B slices (`bf`, `max_b_frames`); SPS/PPS in band at each IDR (`header_spacing`: `video.gop`'s `idr_with_params` equals its `idr`); no filler NAL units (`filler_data`: `video.params`' `filler_nals` is 0); one sample per output tick (`frame_skipping`: `video.cfr`'s `irregular` is 0). The counts over the whole stream (B slices, parameter sets at each IDR, filler units, irregular ticks) decide their rows even when their check failed on another rule; VUI colour and `colr` 1/1/1/0; the measured 1 s peak (`rc`, `maxrate`, indirectly: verified at ≤50 Mbps, unknown above, never failed).
2. **From the log:** NV12 into `h264_amf` (the `Output #0` line); the single d3d11va device on the LUID-matched adapter (`Using device vvvv:dddd`, `Using provided hw_device_ctx`, `Using device kd (type d3d11va) with h264_amf encoder.`, `AMF via D3D11.`); no `has not been used for any stream`.
3. **AMF's own trace.** PC encodes run at `-loglevel debug`, the least verbose level at which FFmpeg prints AMF's trace (it logs it at `AV_LOG_DEBUG`, hwcontext_amf.c:73–75, :644–685). If the trace prints the applied properties, the harness parses them [Unverified; the first attended AMF session checks]. If debug logging changes the capture's cadence in the rehearsal, gate 2 runs at `verbose` and the corpus encode's trace (same build, options and driver) stands in: `good-h264_amf.log` for 1080p60 and `high-h264_amf.log` for 1440p60, which `pc logs corpus-<stamp>` fetches after any run.
4. **Set, not read back** until M3 task 6's `av_opt_get` (CB:1190): `b:v` (the average is reported, but isn't proof of the target), `bufsize`, `rc_init_occupancy`, `usage`, `quality`, `vbaq`, `preanalysis`, `high_motion_quality_boost_enable`, `preencode`, `async_depth`, unless step 3 shows them. With `ddagrab`, `-filter_hw_device` too: no log line proves it.

A log line missing from step 2 stops the run before the clip is judged (exit 4). If the verbose rehearsal lacks one that debug prints, gate 2 runs at debug: no check is relaxed.

B-frame capability warnings are recorded but never fatal at `bf=0` (§7.2).

### 8.6 Outputs

- `C:\kairo\logs\harness-<stamp>\` holds `harness.json`, `ready.json`, `testbed.log`, `expect.json`, `capture.mp4`, `ffmpeg.log`, `verify.json`, `verify.txt`, what the testbed and kairo-verify wrote to stderr (`testbed.err`, `verify.err`) and, with `--voice`, `tone.log` and `tone.err`.
- devrun's `<id>.result.json` and the out/err logs sit beside the folder (M0:73).
- `ffmpeg.log` (debug level) names the GPU model, a PC detail, and may carry paths, so it stays on the PC and in `.dogfood/`.
- The gate report gets one line with the hardware class only (M1:209, PLAN:377), plus the read-back table.
- A probe run's folder is `C:\kairo\logs\probe-<stamp>\`: `harness.json`, `probe.trace`, `probe.json` (the probe's summary), `caps.json` (its capability report), `ready.json`, `testbed.log`, `testbed.err`, `probe.err` and `caps.err`.
- A sweep's folder is `C:\kairo\logs\sweep-<stamp>\`: `harness.json` (each capture's verdict and numbers, with what `kairo-wgc-probe` printed), a trace for each capture, `01.trace` on, with its `.json` and `.err`, and `ready.json`, `testbed.log` and `testbed.err`.
- An engine run's folder is `C:\kairo\logs\engine-<stamp>\`: `harness.json`, `ready.json`, `testbed.log`, `testbed.err`, `engine.err`, and for each clip `verify-NN.json` and `verify-NN.err`. The clips are in its folder `clips` until each is judged and deleted.

### 8.7 `tools/mac/pc harness`

```
pc harness capture [--monitor 180hz] [--seconds 30 | --smoke] [--testbed-fps N] [--mode borderless]
                   [--capture gfxcapture|ddagrab] [--capture-rate 90] [--output 1080p60|1440p60]
                   [--loglevel debug|verbose] [--finishing] [--voice] [--fetch-clip] [--force]
pc harness events
pc harness corpus  [--presets 1080p60,1440p60] [--monitor 180hz] [--finishing] [--force]
pc harness probe   --monitor 180hz|oled --seconds N [--force] [-- <probe args>]    (gate 3)
pc harness sweep   --monitor 180hz|oled [--seconds 60] [--force]                   (SP2)
pc harness engine  --microphone-agreed [--monitor 180hz] [--saves 1] [--every 20] [--force] [-- <engine args>]    (M3's gate)
pc harness displays
```

- It maps aliases to device paths through `.dogfood/pc/monitors.json`, which `displays` fills (M1:38). It refuses `oled` for `capture`, `corpus` and `engine`; for `probe` and `sweep` on `oled` it passes `--oled` and covers nothing (§4.11).
- **`probe`** writes one job of `kairo-harness probe --run-id probe-<stamp> --monitor <path> --seconds N [--oled] [-- <probe args>]` (M1:28; a job holds one program, M0:72). Launcher work then never falls on counted `wgc-probe` days (M1:104).
  - The harness starts the testbed with `--pattern motion` and no beep, at the monitor's rate, waits for `ready.json` and up to 10 s for a steady second as `run` does, runs `kairo-wgc-probe trace` from its own folder, stops the testbed and runs `kairo-wgc-probe caps`, also when the trace failed. A monitor in HDR is fine: a trace has no pixels. Without a steady second it traces all the same and says so (`unsteady` in `harness.json`, and a line in the summary): the testbed's own frames were late then, so the trace says nothing of the capture's cadence.
  - Then it replays the trace through `kairo-core`'s pacer at the summary's phase and rate. `harness.json` says whether that gives the summary's `ticks`; the run passes if it does, the trace has its end line and the probe never waited 3 s for a frame.
  - N is 1 to 600 on any monitor. After `--`, only `--fps`, `--interval` and `--device` pass; `--device software` is for GitHub's runner.
  - The whole trace comes back (up to about 9 MB), sent as the clip is and checked by its SHA-256. The reset check, the refusals, the logs of a run that didn't pass and `pc logs probe-<stamp>` are `capture`'s.
  - **Windows' prompt.** Both of the probe's commands ask once per run whether they may capture without the yellow border, and wait up to 30 s for the answer. On GitHub's machines Windows never showed a prompt: it answered at once from its setting for desktop programs (cookbook §2.4). In case the owner's PC does ask, a click would end a job that stops on input, so the first run is the preset `pc run wgc-caps`, which doesn't, and prints only the answer.
- **`sweep`** is SP2 (PLAN §4, M2) in one job per monitor. `kairo-harness sweep` starts the testbed as `probe` does, once, and beside it one `kairo-wgc-probe trace` after the other, each for an output of 60 fps and at another `MinUpdateInterval`.
  - **The list.** Of the monitor: at the rule (cookbook P7), at Windows' default, and at those of 16.67, 13.89, 11.11, 8.33, 6.94, 5.56 and 2.78 ms (research 08 and 13) that ask for something else there. Last, the testbed's window at the rule. Windows delivers at a refresh, so an interval between two refreshes only says how many to wait for, and one interval for each number is enough. One of a whole number of refreshes always stays: whether jitter makes it wait for one more is what research 08 and 13 disagree about. That makes 10 captures at 360 Hz, and 8 at 180 Hz, where 8.33 ms is the rule's and 6.94 ms waits for the same refresh.
  - **The time.** Each trace takes `--seconds`, 60 at most. The testbed runs for 600 s at most, the OLED's limit, on either monitor. So each capture gets what was asked or its equal share of what is left: 60 s at 180 Hz, about 58 s at 360 Hz, whose ten took 584 s on GitHub's machine [CI, 2026-12-26].
  - **The verdict** is PLAN's gate, on the live numbers: ≥99.5% fresh ticks; p99 of the cadence ≤ one refresh period, at the rate Windows gives for the monitor; ≤0.5% repeated or skipped; <1% of a core in the callback; Windows' answer to hiding the border is `allowed`. A third verdict, beside pass and fail, is "can't be judged": a trace that is cut, frozen for 3 s or replays to other numbers, another adapter, or a testbed that missed over 0.1% of its own frames meanwhile (§4.12). Where the ticks fall between two refreshes is chance and a recorder meets every case, so `harness.json` also has the worst numbers over 8 phases of the ticks, at 60 and at 120 fps. They change no verdict.
  - **The p99's tolerance** is less than 100 ns. Timestamps are whole counts of 100 ns, so a cadence exactly on the limit measures up to that much above it, and nothing else is forgiven. 90 frames a second at 180 Hz are such a cadence (M1:189): they pass on a panel at exactly 180 Hz and fail on one a hundredth of a Hz off, or once timestamps jitter by a microsecond. For SP2's ADR, Claude recommends a p99 of at most ¼ tick instead, the limit of `kairo-verify`'s judder step (§2 item 12): it fails 90 a second at 180 Hz on any panel (5.56 ms off, over 4.17 ms) and still forgives one refresh at 360 Hz (2.78 ms).
  - **What comes back.** The job prints a row for each capture as it goes, and last the interval that passes with the fewest frames a second, at how many of the 8 phases it does so, or that none passes; `pc` repeats that line at the end. `harness.json` is written after each capture, so a sweep that was stopped keeps what it has. A capture that fails costs its own row; input, a game, a fullscreen window or the testbed's end cost the rest. `pc` exits 0 if every capture could be judged, whatever the verdicts.
  - **Open in SP2 after both sweeps: a window that moves to the other monitor, and content at 360 fps on the 180 Hz one** (the sweep's testbed runs at the monitor's own rate). A sweep can't show a move: its window fills the monitor, and the job ends at the first touch. `kairo-wgc-probe trace --window` can: it follows a window anywhere, but keeps the interval, picture format and graphics card of the monitor where the window was at the start. So one attended minute shows both, with programs that exist: `pc run .dogfood/jobs/moves.json`, a job with `"max_seconds": 120`, `"abort_on_input": false` and as its `cmd` PowerShell 7 with `-NoProfile`, `-Command` and these commands, on one line:

    ```powershell
    $d = "C:\kairo\logs\moves"; $b = "C:\kairo\bin\current"; [void](New-Item -ItemType Directory $d);
    Start-Process "$b\testbed.exe" "--monitor <the 180 Hz monitor's path> --mode windowed --pace timer --fps 360 --pattern motion --beep off --seconds 75 --ready $d\ready.json --log $d\testbed.log" -NoNewWindow;
    while (-not (Test-Path "$d\ready.json")) { Start-Sleep -Milliseconds 200 };
    & "$b\kairo-wgc-probe.exe" trace --window (Get-Content "$d\ready.json" | ConvertFrom-Json).hwnd --seconds 60 --trace "$d\moves.trace" | Write-Output; Get-Content "$d\moves.trace"
    ```

    PowerShell waits for the probe, which has no console, only because its output goes into a pipe. You click the window, and press Win+Shift+→ or ← after about 20 s and again after 40 s. (Dragging it by its title bar moves it too, but stops its picture for as long as you hold it, and the trace would show that as well.) `pc logs moves --tail 20000` then prints the probe's summary and the trace: what a move costs, and what the first monitor's interval gives on the second. The recorder's new interval after a move (PLAN §2.2) has to improve on that. The job was practised on GitHub's machine, for 20 s and without the move, because it has one screen [CI, 2026-12-26].
- **`engine`** is M3's gate (PLAN §4; docs/milestones/M3.md) in one job. `kairo-harness engine` starts the testbed as `run` does, with its beeps. After its steady second the testbed has to run evenly for 30 s more, alone, by the measure of a clip's `source.stability` (at most 0.1% missed); if it doesn't, or can't tell when its frames were shown, the run ends there. Then `kairo-engine --window` starts on the testbed's window. Once the buffer holds 31 s the harness calls `kairo-cli save --length 30` N times, one every S seconds. After the last clip it ends the engine with `kairo-cli shutdown`, then the testbed, and only then `kairo-verify check --profile engine --gate m3` judges each clip by the testbed's log and the time of its press.
  - **The gate** is `--saves 20`: all 20 clips pass, and at least 19 are ready less than 1 s after the press. Each clip but the first has to cover the whole save before it, so that a stutter while saving fails a clip; the harness checks it by the times of the presses. Fewer saves, `--every` over 29 (a press comes some milliseconds late, so at 30 about half of the clips don't cover it) or options for the engine make a run that is judged without the time rule and says that it isn't the gate.
  - **The verdict is about the recorder alone.** It fails by its clips, by the time, or by the engine itself: one that is never ready to save, ends by itself, or crashes or has to be killed when it is told to end. A save that fails costs only itself, and the report names why.
  - **Not judged** is what something else spoiled: a clip in which the testbed missed frames, one that is short because recording had paused (as when the PC is locked), one whose only fault is a microphone without a signal, a full disk, `kairo-cli`'s or `kairo-verify`'s own trouble. Such a save counts neither for the recorder nor against it, and with one there is no pass. The whole run isn't judged if the testbed ended, a second `kairo-engine` ran, or the PC was locked at the end.
  - **A testbed that misses frames only beside the engine** may show the recorder's own cost. So the last line says that it ran evenly until the recorder started, and `harness.json` has its missed frames before and after (`testbed_alone`, `testbed_beside_the_engine`).
  - What the gate only warns about is counted: GOP length, profile, AAC format, encoder sessions, sound within 10 ms of the picture (cookbook §11).
  - **One engine.** The harness doesn't start beside a `kairo-engine.exe` or an `ffmpeg.exe` and never ends one that isn't its own. A clip counts only if it is in the run's own folder.
  - **The microphone** is recorded with every clip, so nothing starts without `--microphone-agreed`, the owner's yes. Each clip is deleted once it is judged, whatever the verdict, and at the end whatever else is in their folder; none is ever fetched. That takes in the clips that the engine kept as damaged because its own check found them bad: `harness.json` says how many there were and what the engine said of them. `kairo-devrun` deletes those of a run that it stopped, and before every later job, whichever it is, those that a crash or a sign-out left; its log says so.
- It writes the job into `.dogfood/jobs/harness-<stamp>.json` (`corpus-<stamp>.json`, `probe-<stamp>.json`, `sweep-<stamp>.json`, `engine-<stamp>.json`) and reuses `run`'s refusals and wait, plus one more: a fullscreen window in front refuses even with `--force`. The reports come back into `.dogfood/harness/<stamp>/`.
- It fetches reports with a new read-only `remote/harness-fetch.ps1` (Base64 between markers); the clip only with `--fetch-clip`.
- When a run didn't pass, or devrun stopped it, it then fetches the programs' logs into the same folder: `testbed.log`, `ffmpeg.log`, `tone.log` and the `.err` files, with any report there is; for a corpus run, `build.out`, `build.err`, `check.out`, `check.err` and, from its `corpus\logs`, the good clips' AMF sessions (`good-h264_amf.log`, `high-h264_amf.log`) and, as `ffmpeg.log`, the log that says why: after a build that stopped the newest, which is the failed step's; after a judged corpus the encoder session's of the first clip that misbehaved. That comes after the start → report time and changes no exit code.
  - One over 1 MiB keeps its first 256 KiB and its last 768 KiB and says so in its first line. `ffmpeg.log` needs both: §8.5's lines come at the start and an error at the end, and between them the `fps` filter prints each frame at `debug` (vf_fps.c), about 0.8 MiB in 30 s [Estimate], with AMF's trace on top.
  - What stayed on the PC, because it was busy (as after the owner's input) or the connection dropped, comes later with `pc logs harness-<stamp>` or `corpus-<stamp>`. That works for any run this Mac started: one that passed, whose AMF trace §8.5 step 3 needs, and one that left no result because the PC went down.
- **Instant Replay.** Before each job that encodes (`capture`, `corpus`, `engine`) it records, read-only: which programs use a video engine, sampled for 3 s by `encoder-usage.ps1` once the PC is known to be free (`encoder-use.json`; research 17 §5.3), and CB:1066's registry hints. Both are shown next to the verdict, and only AMD's own programs by name. It never toggles AMD's settings (CB:1066, M0:40, R08:776).
- Right after the job it reads System events 4101 and 41 from the job's start to a minute after its end (read-only, `remote/harness-events.ps1`). Any of them is a P0: exit 7 before any report is fetched, stop and report (M1:204). The check never refuses. It is pending from before the job starts until it has covered the whole job (a job still running when the wait ends is checked by `pc harness events` once it has ended), and until then no capture starts. A job the PC refused before `\Kairo\Run` took it leaves nothing to check. Without a result, the check reads `kairo-devrun`'s log: a job it never started has nothing to check; one that ended without a result (a sign-out, a PC that went down) is covered up to its time limit and a minute after, plus the event 41 that Windows' next start logged, if the PC went down inside that window or up to 10 minutes after it, with no clean shutdown before (the 10 minutes cover a start time taken from the Mac's clock less a minute, after a lost SSH session). A P0 found also blocks every capture until the owner has seen it and said so; then `pc harness events --ack STAMP` clears it.
- It prints the verdict, the failing checks and **start → report seconds**, gate 2's timing.
- **Exit codes:** those of `pc run` (tools/mac/pc:317–319), plus 7 for a TDR.
- **`--smoke`** is a 10 s capture under `--profile smoke`: the "green harness smoke" (CL:34, M1:194) and the "short recording test with AMD Software back" (M1:155).
  - **Green** = harness exit 0 and a `pass` verdict. `smoke` requires every structure check, `decode.clean`, `build.lgpl`, barcode ≥99.9%, bars, colour_matrix and levels. It reports small stalls (§6.5), judder and source stability as warnings while the capture is the FFmpeg CLI: gfxcapture's rate isn't stable (M1:27), and one 50 ms stall in 10 s is already 0.5%. In M3 the smoke becomes a 30 s engine save under `engine`, where cadence is required.
  - **Media PRs** (M1:194): until PR 9 merges, each `wgc-probe` or `audio-soak` PR carries its own short `\Kairo\Run` smoke, the testbed plus that probe for 10 s on the 180 Hz monitor with the trace replayed through the pacer. After PR 9, a media PR's smoke is `--smoke` plus the PR's own probe run. M3's engine mode replaces both. This definition goes into M1's contract.

### 8.8 Time budget

| Step | Time [Estimate] |
|---|---|
| `pc harness`: SSH, status, job file, start the task | 3–8 s |
| Phases 0–2 | 5–6 s, up to 7 s more while the testbed settles |
| Capture with AMF open/close and the faststart rewrite | ≈32–33 s |
| Testbed stop | <1 s |
| `kairo-verify` (linked) | 10–15 s |
| Polling and fetch | 2–5 s |
| **Total** | **≈52–75 s against 300 s** |

`max_seconds` 240 kills a hung AMF session inside the budget. A killed run has no report, so it fails the gate.

### 8.9 Failures

| Failure | Result |
|---|---|
| Owner input or a game start | Exit 6; partial outputs are kept (an MP4 without a moov is simply invalid), and the logs come to the Mac, or later with `pc logs` (§8.7) |
| The connection drops, or the wait ends first | Exit 255 or 5; the job goes on. Once it has ended: `pc harness events`, then `pc logs harness-<stamp>` |
| AMF hang | Phase 3's limit, then `max_seconds`; the TDR check runs, and a TDR is P0 (M1:204) |
| AMF won't open, or an AMF session fails | Exit 1; a corpus build stops there, before another session. Nothing falls back to `h264_mf` yet: that is M3's (M1:205), with a check of which adapter it took, which FFmpeg's log can't show (§7.2) |
| A corpus step hangs | Killed after 5 minutes without a line from `kairo-verify`, or at its phase's limit; exit 1. FFmpeg reads its frames from `kairo-verify`, so a healthy one ends when that does. One that hangs in AMF ends with the job, about 10 s after the harness: `kairo-devrun` ends what a job leaves behind. The TDR check runs as after any job |
| Adapter mismatch, missing log line, unused option | Exit 4; nothing is verified |
| Displays off (no display times) | Exit 3 "display off"; nothing wakes the screen |
| No steady second within 10 s, or, with `ddagrab`, a window over the testbed's | Exit 3 with the counts behind it; no `ddagrab` clip is kept (§8.4). `probe` and `sweep` go on without one and say so |
| Focus refused (exclusive rows) | Testbed exit 5, reported as "not obtained"; then the one-click fallback (§4.1) |
| Testbed missed >0.1% of vblanks | `source.stability` fails: rerun, and the capture isn't blamed |

---

## 9. Tests

| Tier | Where | What | Fixtures |
|---|---|---|---|
| **U** (unit) | Mac and Linux CI (plus Windows CI) | `testsig`: barcode round trips with whitening, CRC and parity; geometry; the `px` rounding; BT.709 codes vs R09:372–382; the chroma kernel against H.273's siting; PQ and EETF vs an independent Python model (as core/cadence.rs:117 does). `testbed_log` parse, including torn lines. `cadence::steps` = `cadence()` in 100 ns at 30/60/120 fps; ΔN steps at 24–360 fps; the judder and drop ideals at 50, 75, 144, 165, 175 and 180 Hz (`design-scripts/judder_rule.py`'s table, exact fractions). **Parser:** an in-code MP4 builder with one good configuration plus one single-mutation test per structure check that leaves the others passing (gate 1 in miniature); largesize, `co64`, `size==0`, version-1 boxes; truncation at every byte of a built `moov` and seeded byte flips (no panic, always fail). **H.264:** a bit writer for SPS/PPS/slice/SEI. Golden SPS vectors: VideoToolbox's `2764001fac56805005ba6a04040204` (720p, no `aspect_ratio_info`, no `bitstream_restriction`, VUI 2/2/1 because that clip had no `setparams`, decoded here) must pass C7 and C4's SAR rule and fail C4's colour rule against `colr` 1/1/1/0; AMF's is rebuilt from the fields the first PC run reports. **Analysis:** the synthetic backend with scaling, noise, quantisation and sub-pixel shifts; drop/dup/judder sequences from `trace::replay` of vblank traces (core/trace.rs:406–413); bars on unreadable frames (corruption that also hits the barcode still fails); the column/row sums equal direct PSNR and line errors; onsets, SNR, routing and cue on synthetic PCM with noise, delay and resampling; voice windows on a drifting grid; `decode.clean` with a short last AAC packet. **`mutate`:** each operation flips exactly its own check | Built in code; no files, so nothing needs the owner's OK |
| **W** (Windows CI) | `windows-latest` | Build, clippy and tests with the linked decoder; the testbed WARP render = CPU raster; **the I_PCM corpus**: `corpus build --encoder ipcm` with the pinned BtbN `ffmpeg.exe` (real 9.0.2 muxer and native AAC), then `corpus check` with the linked decoder, on every PR (every defect except `bframes`); this also confirms the P8 first-frame hold on 9.0.2 itself | Generated at test time; never uploaded |
| **M** (Mac, opt-in) | `KAIRO_FFMPEG=/opt/homebrew/bin/ffmpeg cargo test -p kairo-verify -- --ignored` | The I_PCM corpus through the CLI backend; container.md's remux matrix (e20, b00–b10, m01–m06, regenerated at test time) to test the parser against FFmpeg's real output; **assert outcomes, never bytes** (VideoToolbox isn't byte-reproducible); a gate-2 conversion rehearsal (synth BGRA 2560×1440 → the §8.4 swscale chain → VideoToolbox) for the bars PSNR; the mux control (the two-step mux keeps 584 ticks, a finished-clip copy gives 912) | Temporary folder |
| **G** (gate corpora) | Mac (formal), PC (confirmation) | §7 | `.dogfood/`, `C:\kairo\logs` |
| **P** (PC) | `\Kairo\Run` jobs | Testbed acceptance (§4.12), the AMF corpus, gate 2 | — |

**How the Mac and Linux cover the analysis without the PC.**
- Every detector runs on frames and PCM the synthetic backend makes from the same `testsig` functions the testbed draws, with distortions from the measured worst cases.
- The Mac adds real lossy H.264 (VideoToolbox) and the real FFmpeg muxer and AAC through the CLI backend.
- Only AMF's own numbers (PSNR floor, line error, SPS shape, B-frame support) and WGC's cadence need the PC.

---

## 10. PR plan

Branches follow `m1/<slug>`; Conventional Commits with DCO; squash after CI (CL:44). Each PR adds its names to M1's contract tables and a CHANGELOG entry. Sizes are lines of code plus tests [Estimate].

**The clock.** These PRs are instrument work (M1:7, M1:104), with two edges that go into the day log's day 1 for the owner's veto (M1:109):
- `cadence::steps` extends skeleton maths, so PR 1 lands before the first `wgc-probe` commit, and later edits to kairo-core's cadence count as engine days.
- `kairo-display` (the cookbook's capture `monitors.rs` and `device.rs`, CB:106) and PR 6's FFmpeg link, CI and deploy work are built before the clock. Fixes to them after it starts count as capture or encode code.

| # | Branch | Scope | Size | Tested on | PC and owner |
|---|---|---|---|---|---|
| 1 | `m1/testsig` | `kairo-core`: `testsig` (HDR patch codes included), `testbed_log`, `cadence::steps` (any integer rate; 100 ns or testbed-frame units) | S ~1,000 | Mac, Linux CI | none |
| 2 | `m1/verify-structure` | the `kairo-verify` crate: CLI, the `mp4/`, H.264 and AAC parsers, every §6.2 check, profiles (`smoke`, `--gate m3`), report, exit codes, `boxes`; the builder tests | L ~2,500 | Mac, Linux CI | none |
| 3 | `m1/verify-mutate` | box serializer with offset fixing; `mutate`; flip tests | M ~700 | Mac, Linux CI | none |
| 4 | `m1/verify-video` | decoder trait; synthetic and CLI backends; barcode, flash, ΔN cadence and its ideals, bars (unreadable frames included), colour matrix, lines, levels, HDR curve; `synth` video, HDR patches and defects; I_PCM writer with `--gop` | L ~1,700 | Mac, Linux CI, Mac opt-in | none |
| 5 | `m1/verify-audio-corpus` | native-channel audio and (L+R)/2; onsets, voice windows from detections, A/V, inter-track, SNR, routing, cue; `decode.clean`'s audio rule; `synth` WAVs and audio defects; `--cue`, `--av-tight` and `--voice-included`; the two-step mux; `corpus build/check` with the manifest guards and PC calibration; **the Mac gate-1 corpus (formal)** | L ~1,500 | Mac, Linux CI, Mac opt-in | none |
| 6 | `m1/verify-ffmpeg` | the linked backend (quiet log, whitelists, `err_detect`) and the three-library licence guard; `dev-tools` feature; ADR-0002 and deny.toml (WTFPL exceptions, `sysinfo` ban); `ffmpeg-sys-next` with `avcodec` + `avformat` only; Windows CI download, cache and the I_PCM corpus; `cargo xwin check` on the Mac (**settles M1:181**; CB:1181); `pc deploy` copies the imported DLLs after a pin check. Built as 6a (the linked decoder, the guard, ADR-0002, Windows CI and its lossless corpus) and 6b (`pc ffmpeg`, which puts the pinned build on the PC, `pc deploy`'s DLLs, and the PC job once the PC is free) | M ~650 + CI/ps1 | Mac (xwin), Windows CI; PC: one hidden `check` job on a copied I_PCM clip | First Claude re-pins the PC's FFmpeg between sessions (M1:156); the job runs when `pc status` is IDLE |
| 7 | `m1/display` | `kairo-display`; `kairo-harness displays`; `pc harness displays` → `.dogfood/pc/displays.json` and `monitors.json` | M ~700 | Mac (pure parts), Windows CI; PC: one hidden job | PC idle |
| 8 | `m1/testbed` (built as 8a, the video; 8b, the beeps and `kairo-tone`; 8c, `kairo-verify`'s logs) | `testbed.exe` (modes, `--activate`, exclusive with `ResizeBuffers` and checks, pacing, renderer, HDR, motion scroll and SDR cap, `ES_DISPLAY_REQUIRED`, `--stop-on-stdin-eof`, log, ready file, beep) and `kairo-tone.exe beeps`; the WARP test; `kairo-verify --testbed-log`, `--voice-log` and `source.stability` (assigned here in PR 4b's and 5's reviews: no PR named them, and exact A/V needs both logs) | L ~2,300 | Mac (pure parts), Windows CI; PC attended (§4.12) | **Owner home, says "go", hands-off**; patterns on the 180 Hz monitor; beeps audible at −30 dBFS; settles risks 22–23 (about 15 min) |
| 9 | `m1/harness` | `kairo-harness run`, `corpus` and `probe`, its `platform` module, the read-back table, pruning; `pc harness` (capture, corpus, probe, fetch, TDR check, `--smoke`, the OLED guard, the Instant Replay record); `corpus check --ffprobe`, the PC's cross-check of the parser (assigned here in PR 5's corpus work, since only the PC needs it). Built as 9a (the groundwork in `kairo-core`, `kairo-verify`, `kairo-display` and `kairo-devrun`, then `run` with `pc harness capture` and `events`), 9b (`corpus`, `pc harness corpus`, `corpus check --ffprobe`) and 9c (`probe`, `pc harness probe`); the Instant Replay record with `encoder-usage.ps1` (§8.7) isn't built yet | M ~1,700 | Windows CI; PC | One attended session: the first AMF CLI session (M1:130) → the **PC corpus** (gate-1 confirmation, about 6–10 min) → harness rehearsals (one at `verbose`, one at `debug`) → **gate 2** with the owner hands-off. Later, gate 2 again while the owner is away, once the safety stops land and test days are agreed |

- **Dependencies.** 1 → 2 → 3 → 4 → 5 → 6. PRs 7 and 8 need only PR 1, so they can run alongside 2–6 as PC time allows. PR 9 needs 5–8.
- **The devrun safety stops** (M1:97, M1:129) are a separate M1 PR; only runs while the owner is away depend on them.
- **`wgc-probe`** reuses PRs 7–9. Recommendation: start it after PR 9 merges, so its smoke and the gate-3 launcher already exist and no launcher work falls on counted days. If PC time delays PR 9, the interim smoke rule of §8.7 applies. Its first commit starts the clock (M1:103).

---

## 11. Owner questions (real decisions only)

1. **Test days** (M1:35): when may the PC run tests while you're out?
   - Recommendation: two fixed weekday windows of about an hour.
   - Until you answer, everything (gate 2 included) runs only while you're home, have said "the PC is free", and stay off the keyboard and mouse.
2. **One attended window of about 40 minutes**, at a time of your choosing (or two shorter ones, if the testbed is ready well before the harness). In it: the first AMF recording test, gate 1's PC confirmation, the testbed's checks on the 180 Hz screen (exclusive fullscreen included), gate 2 and, for about 5 minutes more, gate 3 on both screens (item 5).
   - You say "go" in chat and step away from the keyboard and mouse. Claude then starts each job straight away, which needs your OK for that session, so your screens are still on. Any touch of keyboard or mouse stops the running job.
   - You'll see test patterns on the 180 Hz screen and hear quiet beeps (−30 dBFS) almost every second; the gaps are part of the test.
   - The exclusive-fullscreen check waits about 4 minutes after your last touch, because only then does Windows let a program come to the front by itself. If Windows still refuses, Claude asks you to click the test window once; that one job doesn't stop on your click.
   - Instant Replay: recommendation: leave it on. Claude records whether it is using the encoder during the jobs and never changes AMD's settings. Say if you'd rather switch it off for that half hour.
   - Recommendation: yes, any evening that suits you.
3. **Stereo Mix** (M1:187). Recommendation: leave it off; nothing changes in Windows' sound settings. Gate 2 records video only. Only answer if you want it on.
4. **Committing test clips** (M1:119). Recommendation: none, ever. CI makes its own clips at test time, and the clips stay in `.dogfood/` and `C:\kairo\logs`. The AMD encoder's settings header used in one parser test is rebuilt by code from the values the run reports, so no PC output is committed either. Nothing to approve.
5. **OLED runs** (M1:193). Recommendation:
   - a "run" is one job of at most 10 minutes;
   - the testbed's OLED pattern always moves (no barcode and no flash, ever) and stays at SDR brightness;
   - the first OLED run (gate 3) happens with you present, which the border prompt needs anyway, so no cover is needed for it.

   Please confirm.

**Later, not now.**
- M3: may harness clips include your mic track? Its gate needs "mix + game + mic" (PLAN:446). Recommendation: yes, on agreed days; Claude asks in M3.
- SP3/M5: may clip metadata hold your monitor's peak brightness and SDR white level? The HDR checks need them. It's a privacy setting.

---

## 12. Risks, fallbacks and [Unverified] items

| # | Item | How it gets settled | Fallback |
|---|---|---|---|
| 1 | AMF H.264 B-frames on the RX 9000-series card [Unverified] | The first PC corpus | The Mac's VideoToolbox clip copied over (§7.3) |
| 2 | AMF's SPS VUI colour is 1/1/1/0 [Unverified]; `colr` is certain (movenc.c:2944–2952) | The PC corpus `video.params` | `-bsf:v h264_metadata=…` recorded in `finishing` and added to the capture command (§7.2); note for M3: the engine needs the same |
| 3 | 9.0.2's CLI only warns on unused options [Unverified; 8.0.1 warns, exit 0] | The first PC log | The warning is fatal either way |
| 4 | libclang on `windows-latest` [Unverified] | PR 6's CI | Install a pinned LLVM with a checksum |
| 5 | DXGI adapter order per process [Unverified] | `Using device vvvv:dddd`, `Using provided hw_device_ctx` and `AMF via D3D11.` on every run | Exit 4; retry with the index that matches |
| 6 | `ClearView` with rects, and copies into flip back buffers on AMD [Unverified] | PR 8's WARP test, then the attended run | Solid-tile copies, or a pass-through shader |
| 7 | Display times per frame in composed modes [Unverified] | PR 8's attended run | Pacing by the monitor's own vblank clock (`IDXGIOutput::WaitForVBlank`), display times `-`, and log-free analysis |
| 8 | WGC delivers ≈180/s at `max_framerate=360` on the 180 Hz monitor [Unverified; modelled] | The first harness captures | Report as found; SP2 decides; not a verifier bug |
| 9 | AMF's clean bars PSNR at 25 Mbps [Unverified; VideoToolbox ≥49.3 dB] | The PC corpus | Below 43 dB: revisit load and bitrate and propose a per-preset limit in the gate report; 40 dB stays the plan's rule |
| 10 | Line-error threshold on AMF [proposed 4 codes] | The PC corpus calibrates 2 × clean, at least 4 and at most 8 codes, the 8 provisional (§7.4) | A warning outside `test` |
| 11 | Beep scheduling through IAudioClock within ±1 ms [Estimate] | Every testbed log | Matters from M3 task 9 |
| 12 | Audio leads of 1,025–2,047 samples, derived from source only (C6) | M3 task 9's real cuts (CB:1193) | Widen the window with evidence |
| 13 | swscale's chroma vs the reference: 60.2 / 58.9 dB on the Mac with the §8.4 flags | The PC's first capture | Fit swscale's chroma response black-box from measured frames; never port swscale or OBS code |
| 14 | `gfxcapture` window capture of a borderless flip-model window [Unverified] | The first harness run | `ddagrab`, without the cursor, its clip kept only if no window lay over the testbed's (§8.4) |
| 15 | Barcode at AMF low bitrates [Unverified; 24 u has ≥2× margin on VideoToolbox] | The PC corpus margins | Bigger cells (pattern v2) (M1:200) |
| 16 | Real cue asset (M4), Reinhard variant (SP3) | Those milestones | The placeholder cue; Natural and Match only |
| 17 | The M3 harness: game-root walk-up reaching `kairo-harness`, Voice chat by image list, the cue after a clip's end | M3 harness design | §5's three contract items |
| 18 | CI time and download size | PR 6 | Cache keyed by SHA-256; the I_PCM corpus is ~0.9 GB, under 2 min [Estimate] |
| 19 | AMF hang or TDR on RX 9000 (M1:204) | `max_seconds`, ≥1.5 s spacing, the 4101 check | P0: stop and report |
| 20 | A 9.0.2 stream copy dropping `udta/name` [Unverified] | Audio is always re-encoded at the mux with titles re-specified | — |
| 21 | Raw I_PCM H.264 into the 9.0.2 muxer: timestamps at `-framerate 60`, I_PCM-only P slices not marked as keyframes, and `colr` from copy options [Unverified]. On the Mac with 8.0.1: the timestamps need the input `-r 60` (§7.2); the other two hold [Mac] | PR 6's first CI corpus (`corpus check` fails loudly) | Write the I_PCM stream as MP4 samples directly with `mutate`'s serializer |
| 22 | `SetForegroundWindow` from a task-launched process after the lock time-out: works on GitHub's Windows Server 2025 (§4.1), [Unverified] on the PC | PR 8's attended run | The owner's one click in an `abort_on_input:false` job (§4.1) |
| 23 | `ES_DISPLAY_REQUIRED` wakes a dark display; WGC delivers while the displays sleep [Unverified] | PR 8's attended run, owner present | Attended runs start on "go" with the displays on; away runs wait for M1:196 |
| 24 | AMF's debug trace prints the applied properties [Unverified] | The first attended AMF session | Those options are listed "set, not read back" until M3 task 6 |
| 25 | `-loglevel debug` changes the capture's cadence [Unverified] | The verbose/debug rehearsal pair (PR 9) | Gate 2 at `verbose`; the corpus encode's trace stands in |
| 26 | AMF's error on the background and the load texture [Unverified; VideoToolbox ≤4.2 and ≤11.1 codes at Kairo's bitrates] | The PC corpus's `content.picture` values | A limit from AMF's own numbers; 2 unwritten rows read 32 |

---

## Changes after critique

Each critique issue, verified against the repo, the FFmpeg 9.0.2 and crate sources, Microsoft Learn and the critiques' own scripts (re-run here where cheap). F = feasibility, C = completeness, R = rules. One piece was rejected (R10's peak-bitrate gate); the rest are fixed, a few in a different form than proposed, as noted.

| Issue | What changed |
|---|---|
| **F1** (major) Audio-only remuxes stream-copy the finished clip: frame 0 grows 584 → 912 ticks, `av50` reads +28.7 ms and passes | Fixed. Every clip is muxed from a video-only intermediate (§2 item 20, §7.2–7.3); `corpus check` asserts E = 328 and `av50` = +50 ± 1 ms (§7.4). Reproduced with `stss.py`: `from_vonly` 584, `remux_audio_only` 912 |
| **F2** (major) `max_framerate=180` = one refresh period; capture and smoke red by construction | Fixed: `max_framerate=360`; the judder demo uses 120; explicit `ddagrab` options (§2 item 22, §8.4, risk 8). Confirmed `interval = 1/max_framerate` (winrt.cpp:377); `interval_sim.py` re-run: 114–119/s vs 180/s |
| **F3** C4/C7 lost "when present" / "absent or 1:1" | Fixed (§6.2), plus the unit test (§9). Decoding the golden SPS here showed VUI 2/2/1, so the test expects C7 and the SAR rule to pass and the colour rule to fail |
| **F4** Risk 2 asks about `colr`; the unknown is AMF's VUI | Fixed: risk 2 reworded, `h264_metadata` fallback in `finishing`, M3 note, `set-colr` finishing step dropped (§7.2, §12). Confirmed movenc.c:2944–2952 and amfenc_h264.c:277–296 |
| **F5** B-frame capability warning fatal even at `bf=0` | Fixed: fatal only for the `bframes` clip (§7.2, §8.3, §8.5). Confirmed the block runs whenever `bf`/`max_b_frames` ≠ −1 (amfenc_h264.c:479) |
| **F6** The CLI "read-back" is weaker than claimed | Fixed: honest verified / "set, not read back" table; `-loglevel debug` for AMF's trace; risks 24–25 (§8.5). Bitstream checks now also cover `header_spacing`, `filler_data` and `frame_skipping` |
| **F7** Smoke flaky because cadence is required | Fixed: `smoke` profile with cadence as warnings until M3 (§6.5, §8.7) |
| **F8** Unreadable frames skip the bars check | Fixed (§6.3). Candidates come from the readable neighbours' N rather than a fixed ±2, since a stale frame can lag the line by a whole output frame; `decode.clean` uses `has_decode_errors()`/`is_corrupt()` and `err_detect` |
| **F9** CI defect positions and `gop2s` don't fit 4 s I_PCM clips | Fixed: k_d = 60·⌊frames/120⌋ + 30 (mid-gap between flashes, exact); I_PCM `--gop` (§7.2–7.3) |
| **F10** Exclusive fullscreen needs keyboard focus | Fixed with R1 (§4.1) |
| **F11** Harness Win32 calls need a `platform` module | Fixed (§3.1, §8.3). Matching `ffmpeg.exe` by name opens no process at all, so no path is read or logged |
| **F12** `build.lgpl` outcome on the Mac undefined | Fixed with R3 (§2 item 18, §6.3) |
| **F13** `ffmpeg-sys-next` defaults pull avdevice, avfilter, swscale, swresample | Fixed (§3.1); confirmed defaults via crates.io JSON in `critique-rules/net/` |
| **F14** No `av_log` control under `forbid(unsafe)`; linked avformat accepts URLs | Fixed with R9 (§3.1, §3.3) |
| **F15** "≈0.3 ms per frame" impossible pixel by pixel | Fixed: column/row sums (§6.7) |
| **F16** Default swscale chroma spends ~9 dB of headroom | Fixed: `full_chroma_inp` + `out_chroma_loc=left` (§8.4); risk 13 reduced to a PC confirmation. Numbers from `swscale_chain_results.json` |
| **F17** Adapter log check passes even if gfxcapture ignored the device | Fixed: also require `Using provided hw_device_ctx` and `AMF via D3D11.` (§7.2, §8.4–8.5) |
| **F18** `FrameRate` has only 30/60/120 | Fixed: `cadence::steps` takes integer units per second and output rate (§2 item 1) |
| **F19** Fragmented: fail or exit 3? | Fixed: fail, exit 1 (§3.3, §6.2, §6.6) |
| **C1** (major) Same as F1; audio-only remuxes also fail `duration` | Fixed with F1, which removes both effects |
| **C2** (major) `decode.clean` audio vs Σ `stts` fails every FFmpeg-made clip | Fixed: decoded = 1,024 × packets, surplus reported (§6.3) |
| **C3** `hdr.curve_levels` never meets a clip | Fixed: `synth --hdr`, `good-hdr-1080p60`, extra `curve-swap` (§6.1, §7.1, §7.3). Only the patch row goes through the curve, so the extra fails exactly one check; HDR-sourced engine clips keep bars as warnings until SP3 (signals.md:354, restored) |
| **C4** Extras fail checks outside their manifest | Fixed: `nocolr` by rule (C4 compares colour only when `colr` exists); `vfr` by a zero-sum `stts` perturbation instead of adding `duration`; `noisy` at −55 dBFS RMS (`noisy_routing.py` re-run: max −77.3 dBFS, SNR ≈22 dB); `bars-sparse` may fail `content.bars` (§7.3) |
| **C5** Cadence false-fails 144 Hz (judder) and 75/50 Hz (drops) | Fixed: exact integer ΔN classification, and drops judged as excess over the ideal (§2 items 11–12, §6.3). Recomputed: 75 Hz 25.1%, 50 Hz 16.7%, 144 Hz 0% |
| **C6** Voice windows anchored to the flash drift off after ~7 min | Fixed: from detections, the log, or a phased 1 s grid (§6.3) |
| **C7** `engine` makes Claude-chosen limits gate the C# switch | Fixed: `--gate m3` (§6.5) |
| **C8** Harness `unsafe`; process crates could break house rule 3 | Fixed with F11, plus a `sysinfo` ban in deny.toml (§3.1) |
| **C9** M1:194's interim smoke undecided | Fixed (§8.7, §10); `wgc-probe` recommended after PR 9 |
| **C10** No gate-3 launcher | Fixed: `kairo-harness probe` and `pc harness probe` in PR 9 (§3.1, §8.7) |
| **C11** VUI-without-colour fails every `h264_mf` clip | Fixed: fail in `test`/`capture`, warn elsewhere (§2 item 17, §6.2, §6.5) |
| **C12** M3 harness: vacuous cue check; Voice chat by image list | Fixed: §5's contract items 2–3 |
| **C13** `bars_lines` ≤4 could block M1 on an uncalibrated limit | Fixed: PC calibration (§7.4, §6.5) |
| **C14** `-ac 1` reads stereo 3 dB hot | Fixed: native channels, shared (L+R)/2 (§2 item 3, §3.3) |
| **C15** Claude-chosen limits not marked [proposed] | Fixed throughout §2, §6.3, §6.5 |
| **C16** SyncInterval is 1–4 | Fixed (§4.3); confirmed on MS Learn |
| **C17** 600 s cap applied everywhere | Fixed: OLED only, enforced by job writers and `--oled` (§4.10–4.11) |
| **C18** Testbed `--seconds 60` shorter than phases 1–3 | Fixed: 150 (§8.3) |
| **C19** Same as F9 | Fixed with F9 |
| **C20** Read-back covers few options; Instant Replay state unrecorded | Fixed with F6 and R16 |
| **C21** Cross-references to §6.4 | Fixed: §6.2 |
| **C22** No check for M7's "Precise trim ±1 frame" | Fixed: `expect.trim`, `export.trim` (§6.1–6.2, §6.5) |
| **R1** (major) No allowed way to give the testbed focus | Fixed: `--activate` after the foreground lock time-out, `ResizeBuffers`, state checks, exit 5, one-click fallback (§4.1, §4.12, §11 Q2, risk 22). MS Learn lists the expired time-out among the sufficient conditions but says a process can still be denied, so it stays [Unverified] |
| **R2** (major) IDLE (10 min) vs displays on | Fixed: `ES_DISPLAY_REQUIRED`, a display-on check, "go" + `--force` in the attended window (§8.1, §8.3, §11 Q2, risk 23) |
| **R3** `build.lgpl` required but only "records" on the CLI | Fixed: linked code only; the CLI backend and spawner behind `dev-tools` (§2 items 3 and 18, §6.3) |
| **R4** Chroma model cited from the OBS-derived HLSL | Fixed: H.273 / H.264 Annex E, written from scratch; risk 13's fallback reworded (§4.5, §12) |
| **R5** M1:104 misread; plumbing moved ahead of the clock silently | Fixed: corrected reading, PR 1 before the clock, edges listed for day 1's veto (§1, §2 item 1, §10) |
| **R6** Same as F11 | Fixed with F11 |
| **R7** devrun's NUL stdin makes "exit at EOF" quit at once | Fixed: `--stop-on-stdin-eof` (§4.10, §5, §8.3); confirmed devrun/run.rs:160 |
| **R8** `ddagrab` fallback records the cursor and the whole screen | Fixed: `draw_mouse=0`, crop to the client rect, refused otherwise (§8.4). The crop alone wasn't enough: a borderless testbed's is the whole monitor, so the harness also looks for windows over it |
| **R9** FFmpeg messages carry full paths; URLs open sockets | Fixed: quiet log level, whitelists, working directory + file name, `boxes` keys only (§3.1, §3.3, §6.1). Reproduced path leak in `critique-rules/exp/err.txt` |
| **R10** 10 s smoke vs "1,800 ± 2 frames"; "green" undefined | Fixed with F7: duration from `expect.seconds`, green defined and recorded in M1's contract (§6.2, §8.7). **Rejected one piece:** "peak ≤50 Mbps required in the smoke". A conforming VBV stream (maxrate 40 Mbps, 40 Mbit buffer) may hold up to 80 Mbit in a 1 s window, so a measured peak above 50 doesn't prove a setting was ignored. It stays a printed warning |
| **R11** Same as F13 | Fixed with F13 |
| **R12** Licence guard checks one library; `av_version_info()` unavailable safely | Fixed: three `license()` calls, numeric versions + config hash, pin string from `KAIRO-PIN.json` (§6.3, §6.6, §8.3); confirmed no `version_info` wrapper in ffmpeg-next 9.0.0 |
| **R13** Committing AMF's SPS bytes needs the owner's OK | Fixed: rebuilt in code from reported fields (§7.4, §9, §11 Q4) |
| **R14** Bitstream 4:2:0 doesn't prove NV12 into AMF | Fixed: `-pix_fmt nv12` and the `Output #0` / mapping-line checks (§2 item 5, §7.2, §8.4–8.5); line shapes checked on 8.0.1 |
| **R15** OLED gaps: full pattern only refused in M1; HDR patches to 4,000 nits | Fixed: permanent full-pattern ban in every job writer plus `--oled`; motion patches capped at SDR white; §1 notes OLED cadence comes from traces (§1, §4.5, §4.8, §4.11). Added: the motion scene also scrolls vertically, so no row keeps a band |
| **R16** Instant Replay unrecorded | Fixed: read-only record before each job, never toggled, asked in Q2 (§8.7, §11) |
