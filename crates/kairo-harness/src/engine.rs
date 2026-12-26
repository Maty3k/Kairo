// SPDX-License-Identifier: GPL-3.0-or-later
//! `engine`, the recorder's gate (docs/milestones/M3.md, PR 13; docs/PLAN.md §4, M3): one hidden
//! `\Kairo\Run` job, like `run`, everything in a new folder `C:\kairo\logs\engine-<stamp>\` (the
//! newest 5 kept). The testbed shows its whole pattern on the monitor and beeps, `kairo-engine`
//! records its window, and `kairo-cli save` asks for the last 30 s again and again. When the last
//! clip is there, both end, and only then `kairo-verify --gate m3` judges each clip by the
//! testbed's log and the time of its press.
//!
//! **The gate** is PLAN's and M3.md's: 20 of 20 clips pass, and at least 19 are ready less than a
//! second after their press. Each clip but the first covers the save before it, so a stutter while
//! saving fails that clip's `cadence.drops_dups`. Any other run says that it isn't the gate.
//!
//! **The verdict is about the recorder and nothing else,** since the owner decides by it between
//! Rust and C#. The recorder fails by its clips, by the time, or by itself ([`EngineFacts::failed`]).
//! What something else spoiled counts neither for it nor against it: frames that the testbed missed,
//! a PC that is locked, a muted microphone, a full disk, kairo-cli's and kairo-verify's own trouble.
//! Without such a save's word there is no pass, and unless another one fails, no verdict.
//!
//! **The clips have the owner's microphone in them.** So the run takes the owner's yes, the clips
//! never leave the PC, and each is deleted once it is judged. `kairo-devrun` deletes those of a run
//! that it stopped, and before each job those of a run that a crash or a sign-out ended.
//!
//! `harness.json` names the adapter, so it stays on the PC and in `.dogfood/`. Standard output gets
//! counts, check ids and fixed words: no path, device, size or clip's name.
//!
//! Everything here is pure and tested everywhere; `engine_run` ties it together on Windows.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::outcome::{self, DLL_NOT_FOUND, Outcome};
use crate::phases::{self, exit};
use crate::prune::Pruned;
use crate::report::{
    AdapterFacts, ChildFacts, DisplayFacts, PhaseOutcome, PhaseRecord, WarmupFacts, last_line,
    summary_head, write_report,
};
use crate::warmup::{Basis, Judgement};

/// How much each save asks for. `kairo-verify --gate m3` takes nothing else.
pub const LENGTH_S: u32 = 30;
/// How far apart the saves are unless `--every` says otherwise (M3.md, session 3).
pub const EVERY_S: u32 = 20;
/// How far apart they may be in the gate. A press comes some milliseconds later than it should, so
/// 30 s apart, half of the clips would miss the first of them of the save before.
pub const GATE_EVERY_MAX_S: u32 = 29;
/// The gate's saves (PLAN §4, M3: 20/20).
pub const GATE_SAVES: u32 = 20;
/// How many of them have to be ready within [`READY_MS`]: PLAN's p95.
pub const READY_MIN: usize = 19;
/// PLAN's limit from the press to the finished clip.
pub const READY_MS: f64 = 1_000.0;

/// What the buffer holds before the first press: a clip starts with a whole picture group, and
/// those are 1 s long (PLAN §2.2).
pub const NEEDED_MS: u64 = (LENGTH_S as u64 + 1) * 1_000;

/// How long the engine may take until it records.
pub const UP_S: u32 = 20;
/// How long its buffer may take to fill, beyond the seconds that go into it.
pub const FILL_S: u32 = 15;
/// How long `kairo-cli status` and `shutdown` may take. They give up after 10 s themselves.
pub const CALL_S: u32 = 12;
/// How long `kairo-cli save` may take. It gives up 25 s after the press itself.
pub const SAVE_S: u32 = 30;
/// How long the engine may take to end once it is asked to: it lets saves finish for 15 s.
pub const END_S: u32 = 20;

/// The recorder's program.
pub const ENGINE: &str = "kairo-engine.exe";
/// The folder in the run's own that the engine saves into. `kairo-devrun` deletes it by this name.
pub const CLIPS: &str = "clips";

/// A phase of `engine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Folder, pruning, earlier clips, disk, the programs, the monitor.
    Setup,
    /// The testbed starts and writes its ready file.
    Testbed,
    /// The testbed settles until a second of its frames is steady (`crate::warmup`), and then shows
    /// that it stays so without the engine, for as long as a clip is.
    Warmup,
    /// The engine starts, records, and its buffer fills.
    Engine,
    /// The saves.
    Saves,
    /// The engine ends, then the testbed.
    Stop,
    /// kairo-verify judges the clips.
    Verify,
}

impl Phase {
    /// Every phase, in order.
    pub const ALL: [Phase; 7] = [
        Phase::Setup,
        Phase::Testbed,
        Phase::Warmup,
        Phase::Engine,
        Phase::Saves,
        Phase::Stop,
        Phase::Verify,
    ];

    /// Its name in the report.
    pub fn name(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Testbed => "testbed",
            Self::Warmup => "warmup",
            Self::Engine => "engine",
            Self::Saves => "saves",
            Self::Stop => "stop",
            Self::Verify => "verify",
        }
    }

    /// Its limit in seconds for `saves` saves, one every `every` seconds. The setup's is recorded,
    /// not enforced: nothing runs beside it.
    pub fn limit_s(self, saves: u32, every: u32) -> u32 {
        match self {
            Self::Setup => 10,
            Self::Testbed => phases::Phase::Testbed.limit_s(0),
            Self::Warmup => phases::Phase::Warmup.limit_s(0) + LENGTH_S,
            Self::Engine => UP_S + NEEDED_MS as u32 / 1_000 + FILL_S + CALL_S,
            Self::Saves => saves * every.max(SAVE_S) + CALL_S,
            Self::Stop => CALL_S + END_S + phases::Phase::Stop.limit_s(0),
            Self::Verify => saves * phases::Phase::Verify.limit_s(0),
        }
    }
}

/// How long the testbed runs: past every phase up to the stop, so it never ends first.
pub fn testbed_seconds(saves: u32, every: u32) -> u32 {
    saves * (every.max(SAVE_S) + 2) + 230
}

/// The job's `max_seconds` that `pc harness engine` gives `kairo-devrun`: every limit, the kills'
/// waits and some slack. tools/mac/pc writes the same number.
pub fn max_seconds(saves: u32, every: u32) -> u32 {
    saves * (every.max(SAVE_S) + 127) + 210
}

/// kairo-engine's arguments: the testbed's window, the folder for its clips, and the caller's own.
pub fn engine_args(window: isize, clips: &Path, own: &[String]) -> Vec<String> {
    let clips = clips.to_string_lossy().into_owned();
    let args = ["--window".to_owned(), window.to_string()];
    let args = args.into_iter().chain(["--out".to_owned(), clips]);
    args.chain(own.iter().cloned()).collect()
}

/// How evenly the testbed showed its frames for a while.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Evenness {
    /// How long that was.
    pub seconds: u32,
    /// The frames in it.
    pub frames: u64,
    /// Those that it missed.
    pub missed: u64,
    /// Why no clip of that time could be judged, if so.
    pub uneven: Option<&'static str>,
}

impl Evenness {
    /// What `judgement` says of the last `seconds`. None if the testbed's log says nothing of them.
    pub fn new(seconds: u32, judgement: &Judgement) -> Option<Evenness> {
        let (frames, missed, uneven) = match judgement {
            Judgement::Steady(even) => (even.frames as u64, even.misses as u64, None),
            Judgement::Unsteady(why) => (why.due, why.missed, Some(why.reason)),
            Judgement::NoClock | Judgement::Ended(_) => return None,
        };
        Some(Evenness {
            seconds,
            frames,
            missed,
            uneven,
        })
    }

    fn share(&self) -> String {
        let share = 100.0 * self.missed as f64 / self.frames.max(1) as f64;
        format!("{share:.3}%")
    }
}

/// Whether the recorder can be judged beside a testbed that was like this on its own. The measure is
/// the one that kairo-verify has for each clip, so that what goes wrong later isn't the testbed's.
pub fn may_start(alone: Option<&Judgement>) -> Result<(), Outcome> {
    let refuse = |reason| Outcome::new(exit::REFUSED, reason);
    Err(match alone {
        Some(Judgement::Steady(even)) if even.basis == Basis::Display => return Ok(()),
        Some(Judgement::Steady(_)) => refuse("the testbed can't tell when its frames were shown"),
        Some(Judgement::Unsteady(why)) => uneven_alone(&refuse(why.reason).with(why.figures())),
        Some(Judgement::NoClock) => refuse("display off: no vblank timing"),
        Some(Judgement::Ended(reason)) => outcome::testbed_ended(reason),
        None => Outcome::new(exit::FAILED, "the testbed's log doesn't read"),
    })
}

/// The testbed wasn't steady without the recorder, for the reason `why`.
pub fn uneven_alone(why: &Outcome) -> Outcome {
    let reason = "the testbed wasn't steady before the recorder started, so run it again";
    Outcome::new(exit::REFUSED, reason).with(why.text())
}

/// Why kairo-engine, which ended with `code`, did so before the first save.
pub fn ended_early(code: Option<i32>) -> Refusal {
    match code {
        Some(2) => {
            Refusal::others("kairo-engine refused its command line: older than the harness?")
        }
        Some(DLL_NOT_FOUND) => Refusal::others("kairo-engine couldn't load a DLL"),
        Some(3) => Refusal::engines("kairo-engine didn't find the testbed's window"),
        Some(4) => Refusal::engines("kairo-engine can't use the graphics card or its encoder"),
        _ => Refusal::engines("kairo-engine ended before it recorded"),
    }
}

/// What one call of kairo-cli left.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Call {
    /// Its exit code; none if it was killed at its limit.
    pub code: Option<i32>,
    /// Its standard output.
    pub out: String,
    /// Its standard error.
    pub err: String,
}

/// Why a call, a save or the engine's start came to nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// In fixed words, which name nothing of the PC.
    pub why: &'static str,
    /// In the engine's or kairo-cli's own, for `harness.json` only.
    pub said: Option<String>,
    /// Whether it is the engine's doing. If not, it says nothing of the recorder.
    pub engines: bool,
}

impl Refusal {
    /// The engine's doing.
    pub fn engines(why: &'static str) -> Refusal {
        Refusal {
            why,
            said: None,
            engines: true,
        }
    }

    /// Something else's doing.
    pub fn others(why: &'static str) -> Refusal {
        Refusal {
            engines: false,
            ..Refusal::engines(why)
        }
    }
}

/// The refusal that no second try changes.
pub const OLD_CLI: &str = "kairo-cli refused its command line: older than the harness?";

/// What kairo-cli says of itself without naming anything of the PC, and whether that is the engine's
/// doing. All but the last are `CallError`'s words, in kairo-pipe.
const CLI_SAYS: [(&str, bool); 5] = [
    ("the engine isn't running", true),
    (
        "access denied: the pipe isn't for this user, or isn't the engine's",
        false,
    ),
    ("the engine didn't answer in time", true),
    ("the engine closed the connection", true),
    ("no clip after 25 s", true),
];

/// What kairo-cli prints.
#[derive(Debug, Deserialize)]
struct Printed {
    ok: bool,
    #[serde(default)]
    result: Value,
    error: Option<Said>,
    pressed_qpc: Option<i64>,
    took_ms: Option<f64>,
}

/// Its error: code 0 is kairo-cli's own or a clip that failed, any other the engine's answer.
#[derive(Debug, Deserialize)]
struct Said {
    code: i64,
    message: String,
    #[serde(default)]
    data: Value,
}

impl Call {
    fn printed(&self) -> Result<Printed, Refusal> {
        let nothing = |why| {
            let said = last_line(&self.err);
            Err(Refusal {
                said,
                ..Refusal::others(why)
            })
        };
        match self.code {
            None => nothing("kairo-cli ran past its limit"),
            Some(2) => nothing(OLD_CLI),
            Some(_) => {
                serde_json::from_str(&self.out).or_else(|_| nothing("kairo-cli printed no answer"))
            }
        }
    }

    /// The engine's status.
    pub fn status(&self) -> Result<Status, Refusal> {
        let status = serde_json::from_value(self.printed()?.result()?);
        status.map_err(|_| Refusal::others("kairo-cli printed no status"))
    }

    /// Whether the engine did as it was told.
    pub fn done(&self) -> Result<(), Refusal> {
        self.printed()?.result().map(drop)
    }
}

impl Printed {
    fn result(self) -> Result<Value, Refusal> {
        match self.error {
            None if self.ok => Ok(self.result),
            None => Err(Refusal::others("kairo-cli failed")),
            Some(error) => Err(error.refusal()),
        }
    }
}

impl Said {
    fn refusal(self) -> Refusal {
        let own = |(says, _): &(&str, bool)| *says == self.message;
        let (why, engines) = match (self.code, self.data.get("reason").and_then(Value::as_str)) {
            (0, None) => {
                let own = CLI_SAYS.into_iter().find(own);
                own.unwrap_or(("kairo-cli failed", false))
            }
            (0, Some("diskFull")) => ("the disk is full", false),
            (0, Some("noFootage")) => ("the engine had no pictures from before the press", true),
            (0, Some("cannotWrite")) => ("the engine couldn't write the clip", true),
            (0, Some("badFile")) => ("the engine's own check found the clip bad", true),
            (0, Some(_)) => ("the engine couldn't save", true),
            _ => ("the engine refused the call", true),
        };
        Refusal {
            why,
            said: last_line(&self.message),
            engines,
        }
    }
}

/// What the harness reads of `engine.status`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    state: String,
    /// What the buffer holds.
    pub buffer: Buffer,
    session_locked: bool,
    display_on: bool,
}

/// The engine's buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub struct Buffer {
    /// How much of the past it holds.
    pub buffered_ms: u64,
    /// How much it can hold.
    pub capacity_ms: u64,
    /// How much memory that takes now.
    pub bytes: u64,
}

impl Status {
    /// Whether the engine records.
    pub fn records(&self) -> bool {
        self.state == "recording"
    }

    /// Why no recorder could record now, if so.
    pub fn on_hold(&self) -> Option<&'static str> {
        if self.session_locked {
            Some("the PC is locked")
        } else {
            (!self.display_on).then_some("the screens are off")
        }
    }

    /// Why there is nothing to save yet; none if a whole clip is there.
    pub fn not_yet(&self) -> Option<Refusal> {
        if self.records() {
            let short = self.buffer.buffered_ms < NEEDED_MS;
            return short.then(|| Refusal::engines("it records, but its buffer didn't fill"));
        }
        let its_own = || {
            Refusal::engines(match self.state.as_str() {
                "idle" => "its state is idle",
                "paused" => "its state is paused",
                "failed" => "its state is failed",
                _ => "its state is unknown",
            })
        };
        Some(self.on_hold().map_or_else(its_own, Refusal::others))
    }
}

/// What the engine says of a finished clip.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Clip {
    /// Its file name. It has the game's in it, so it is in no report.
    #[serde(rename(deserialize = "fileName"), skip_serializing)]
    pub file_name: String,
    /// How long it is.
    #[serde(rename(deserialize = "durationMs"))]
    pub duration_ms: u64,
    /// Why it is shorter than asked, if it is.
    pub shortened: Option<Value>,
    /// The tracks that have gaps, and how long those are.
    #[serde(rename(deserialize = "missingSound"), default)]
    pub missing_sound: Vec<Value>,
}

/// Why the verdict on a clip says nothing of the recorder.
const TESTBED_MISSED: &str = "the testbed missed frames";
/// The same of a clip that is short because the engine had paused.
const PAUSED: &str = "recording had paused, as when the PC is locked or its screens are off";
/// The same of a clip whose only fault is its silent microphone.
const NO_SIGNAL: &str = "the microphone gave no signal, as when it is muted";

/// How kairo-verify begins to say that a microphone was silent, which it does last of what is wrong
/// with the sound (`dead_mic` in its checks/content.rs).
const DEAD_MIC: &str = "Mic: never above ";

/// Whether kairo-verify's warning `check`, a `source.stability`, says that the testbed itself missed
/// frames of the clip, or didn't log them. The third thing it warns of, barcodes that advance at
/// another rate than the testbed drew them, is the recorder's clock.
fn testbed_missed(check: &Value) -> bool {
    let number = |of: &str, key: &str| check.get(of)?.get(key)?.as_f64();
    let share = number("value", "share").zip(number("limit", "max_share"));
    let unlogged = number("value", "unlogged");
    share.is_none_or(|(share, most)| share > most) || unlogged.is_none_or(|frames| frames > 0.0)
}

/// A check that failed or warned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// Its id.
    pub id: String,
    /// kairo-verify's line about it.
    pub detail: String,
}

/// kairo-verify's word on one clip.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Judged {
    /// Its exit code; none if it was killed.
    pub exit_code: Option<i32>,
    /// How long it took.
    pub seconds: f64,
    /// `pass`, `fail` or `error`; none if it left no report.
    pub verdict: Option<String>,
    /// The checks that failed or couldn't run.
    pub failing: Vec<Finding>,
    /// The checks that only warned.
    pub warned: Vec<Finding>,
    /// Whether the testbed missed more of the clip's frames than a clip can be judged with.
    pub testbed_missed: bool,
    /// Those of [`LISTED`] that passed.
    #[serde(skip)]
    fine: Vec<&'static str>,
}

/// One save, from its press to the verdict on its clip.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct SaveFacts {
    /// Its number, from 1.
    pub n: usize,
    /// The press, in QPC time of 100 ns, as kairo-cli read it.
    pub pressed_qpc: Option<i64>,
    /// How long after the first press that was.
    pub pressed_s: Option<f64>,
    /// From the press until the clip was finished, or until the save had failed.
    pub took_ms: Option<f64>,
    /// Whether this clip covers the whole save before it. None for the first.
    pub covers_the_save_before: Option<bool>,
    /// The clip.
    pub clip: Option<Clip>,
    /// Why there is no clip, or no verdict on it.
    pub problem: Option<&'static str>,
    /// The program's own words about that.
    pub message: Option<String>,
    /// Why this save counts neither for the recorder nor against it, if so.
    pub not_counted: Option<&'static str>,
    /// kairo-verify's word on the clip.
    pub judged: Option<Judged>,
}

impl SaveFacts {
    /// The save that comes after `before`, as kairo-cli's call left it.
    pub fn read(before: &[SaveFacts], call: &Call) -> SaveFacts {
        let mut save = SaveFacts {
            n: before.len() + 1,
            ..SaveFacts::default()
        };
        let clip = call.printed().and_then(|printed| {
            (save.pressed_qpc, save.took_ms) = (printed.pressed_qpc, printed.took_ms);
            let clip = serde_json::from_value::<Clip>(printed.result()?).ok();
            let whole = |clip: &Clip| plain(&clip.file_name) && save.pressed_qpc.is_some();
            let lacks = Refusal::others("kairo-cli's answer lacks the clip or the press");
            clip.filter(whole).ok_or(lacks)
        });
        let first = before.iter().find_map(|s| s.pressed_qpc);
        let first = first.or(save.pressed_qpc);
        let first = first.zip(save.pressed_qpc);
        save.pressed_s = first.map(|(a, b)| ms(a, b).round() / 1_000.0);
        save.covers_the_save_before = before.last().map(|last| last.is_within(save.pressed_qpc));
        match clip {
            Ok(clip) => save.clip = Some(clip),
            Err(refusal) => save.lose(refusal),
        }
        save
    }

    /// There is no clip after all.
    pub fn lose(&mut self, refusal: Refusal) {
        self.clip = None;
        self.problem = Some(refusal.why);
        self.message = refusal.said;
        self.not_counted = (!refusal.engines).then_some(refusal.why);
    }

    /// There is no verdict on its clip, for this reason.
    pub fn unjudged(&mut self, why: &'static str) {
        (self.problem, self.not_counted) = (Some(why), Some(why));
    }

    /// Why the verdict on its clip says nothing of the recorder, if so.
    fn excuse(&self) -> Option<&'static str> {
        let judged = self.judged.as_ref()?;
        let shortened = self.clip.as_ref()?.shortened.as_ref();
        let paused = shortened.is_some_and(|why| why.get("reason") == Some(&"paused".into()));
        let silent = match judged.failing.as_slice() {
            [only] => only.id == "audio.routing" && only.detail.starts_with(DEAD_MIC),
            _ => false,
        };
        if paused && !self.passed() {
            Some(PAUSED)
        } else if judged.testbed_missed {
            Some(TESTBED_MISSED)
        } else {
            silent.then_some(NO_SIGNAL)
        }
    }

    /// Whether the clip of a press at `next` reaches back over all of this save.
    fn is_within(&self, next: Option<i64>) -> bool {
        let times = self.pressed_qpc.zip(self.took_ms).zip(next);
        times.is_some_and(|((pressed, took), next)| {
            let apart = ms(pressed, next);
            took <= apart && apart <= f64::from(LENGTH_S) * 1_000.0
        })
    }

    /// The name that kairo-verify's files about it start with.
    pub fn stem(&self) -> String {
        format!("verify-{:02}", self.n)
    }

    /// kairo-verify's arguments for its clip, in the run's folder. None without a clip and a press.
    pub fn verify_args(&self) -> Option<Vec<String>> {
        let (clip, pressed) = self.clip.as_ref().zip(self.pressed_qpc)?;
        let (pressed, length) = (pressed.to_string(), LENGTH_S.to_string());
        let clip_file = format!("{CLIPS}/{}", clip.file_name);
        let json = format!("{}.json", self.stem());
        let mut args = vec!["check", &clip_file, "--profile", "engine", "--gate", "m3"];
        args.extend(["--testbed-log", "testbed.log", "--pressed-at", &pressed]);
        args.extend(["--length", &length, "--json", &json]);
        if clip.shortened.is_some() {
            args.push("--shortened");
        }
        Some(args.into_iter().map(str::to_owned).collect())
    }

    fn verdict(&self) -> Option<&str> {
        self.judged.as_ref()?.verdict.as_deref()
    }

    fn passed(&self) -> bool {
        self.verdict() == Some("pass")
    }

    /// Whether the recorder failed: no clip, or one that isn't good.
    fn failed(&self) -> bool {
        let bad = self.verdict().is_some_and(|verdict| verdict != "pass");
        self.not_counted.is_none() && (self.clip.is_none() || bad)
    }

    fn ready(&self) -> bool {
        self.clip.is_some() && self.took_ms.is_some_and(|took| took < READY_MS)
    }

    /// Whether the recorder was too slow.
    fn late(&self) -> bool {
        self.not_counted.is_none() && !self.ready()
    }

    /// Its row under [`HEAD`].
    pub fn row(&self) -> String {
        let number = |value: Option<f64>, decimals: usize| {
            value.map_or("-".to_owned(), |v| format!("{v:.decimals$}"))
        };
        let clip_s = self.clip.as_ref().map(|c| c.duration_ms as f64 / 1_000.0);
        let mut word = match (self.problem, &self.judged) {
            (Some(problem), _) => problem.to_owned(),
            (None, Some(_)) if self.passed() => "PASS".to_owned(),
            (None, Some(judged)) if !judged.failing.is_empty() => {
                let ids: Vec<&str> = judged.failing.iter().map(|f| f.id.as_str()).collect();
                format!("FAIL: {}", ids.join(", "))
            }
            (None, Some(_)) => "FAIL: kairo-verify can't read the clip".to_owned(),
            (None, None) => "not judged".to_owned(),
        };
        if let Some(why) = self.not_counted {
            let said = self.problem == Some(why);
            word += &if said {
                " (not counted)".to_owned()
            } else {
                format!(" (not counted: {why})")
            };
        }
        format!(
            "{:>4}{:>11}{:>10}{:>8}  {word}",
            self.n,
            number(self.pressed_s, 1),
            number(self.took_ms, 0),
            number(clip_s, 2),
        )
    }
}

/// The head of the clips' table.
pub const HEAD: &str = "save  pressed s  ready ms  clip s  verdict";

/// From one QPC time in 100 ns to another, in ms.
fn ms(from: i64, to: i64) -> f64 {
    (to - from) as f64 / 10_000.0
}

/// Whether the clip `name` is one that the engine's own check found bad, twice. It keeps such a file,
/// since the check may be wrong about it, but its answer has no name for it (`save.rs` in
/// kairo-engine).
pub fn is_damaged(name: &str) -> bool {
    name.contains(" (damaged)")
}

/// Whether `name` is a clip's file name with nothing of a path.
fn plain(name: &str) -> bool {
    name.ends_with(".mp4") && !name.contains(['/', '\\', ':'])
}

/// What `--gate m3` only warns about, and M3.md wants in the report all the same.
const LISTED: [(&str, &str); 5] = [
    ("video.gop", "GOP length"),
    ("video.params", "profile"),
    ("audio.format", "AAC format"),
    ("video.single_session", "encoder sessions"),
    ("av.offset_tight", "sound within 10 ms of the picture"),
];

/// In how many clips one of them was fine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Listed {
    /// The check's id.
    pub id: &'static str,
    /// What it looks at.
    pub what: &'static str,
    /// The clips where it passed.
    pub fine: usize,
    /// The clips where it warned. In the rest it couldn't run.
    pub warned: usize,
}

/// One of the gate's rules, and what the run has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Rule {
    /// `clips` or `time`.
    pub rule: &'static str,
    /// How many clips have to keep it.
    pub needed: usize,
    /// How many do.
    pub got: usize,
    /// Of how many.
    pub of: usize,
}

impl Rule {
    fn text(&self) -> String {
        let (got, of, needed) = (self.got, self.of, self.needed);
        let does = match self.rule {
            "clips" => "clips pass",
            _ => "were ready less than 1 s after the press",
        };
        format!("{got} of {of} {does} ({needed} needed)")
    }
}

/// What the run says of the recorder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// It did all that was asked.
    Pass,
    /// It didn't.
    Fail,
    /// Something else went wrong, so nobody knows.
    NotJudged,
}

/// What was asked, without the monitor's path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Asked {
    /// How many saves.
    pub saves: u32,
    /// The seconds from one to the next.
    pub every_s: u32,
    /// The seconds that each asks for.
    pub length_s: u32,
    /// kairo-engine's own arguments.
    pub engine_args: Vec<String>,
}

impl Asked {
    /// Why such a run isn't the gate, if it isn't.
    pub fn not_the_gate(&self) -> Option<&'static str> {
        if self.saves != GATE_SAVES {
            Some("not the gate, which takes 20 saves")
        } else if self.every_s > GATE_EVERY_MAX_S {
            Some("not the gate: with --every over 29 a clip may not cover the save before it")
        } else if !self.engine_args.is_empty() {
            Some("not the gate, which takes the engine without options of its own")
        } else {
            None
        }
    }

    /// How many saves, and how far apart.
    fn plan(&self) -> String {
        match self.saves {
            1 => "1 save".to_owned(),
            saves => format!("{saves} saves, one every {} s", self.every_s),
        }
    }

    /// The job's first lines: what comes, and that the microphone is on.
    pub fn opening(&self, run_id: &str) -> String {
        let (plan, length) = (self.plan(), self.length_s);
        let gate = self.not_the_gate().unwrap_or("the gate");
        format!(
            "{run_id}: {plan}, {length} s each: {gate}\n\
             The microphone is recorded with every clip. The clips stay on this PC, and each is \
             deleted once it is judged.\n"
        )
    }
}

/// The engine's run.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct EngineFacts {
    /// How long after its start it was first seen recording.
    pub records_after_s: Option<f64>,
    /// Its buffer right before the first press.
    pub buffer: Option<Buffer>,
    /// Its exit code.
    pub exit_code: Option<i32>,
    /// Whether the harness killed it.
    pub killed: bool,
    /// The last line of its standard error.
    pub message: Option<String>,
    /// What it did wrong, whatever its clips are: it was never ready to save, ended by itself, or
    /// didn't end well when it was told to.
    pub failed: Option<&'static str>,
    /// Why it was killed without being told to end first, if so. Then nobody knows how it ends.
    pub not_told: Option<&'static str>,
}

impl EngineFacts {
    /// It has ended, after it was told to, or after it couldn't be told, for that reason.
    pub fn ended(&mut self, told: Result<(), &'static str>) {
        let why = match told {
            Err(why) => {
                self.not_told = Some(why);
                return;
            }
            Ok(()) if self.killed => "it didn't end when it was told to",
            Ok(()) if self.exit_code != Some(0) => "it ended with an error when it was told to end",
            Ok(()) => return,
        };
        self.failed.get_or_insert(why);
    }
}

/// `harness.json`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EngineReport {
    /// The format's version: 1.
    pub kairo_harness: u32,
    /// The verb that wrote it: `engine`.
    pub verb: &'static str,
    /// This program's version.
    pub tool: &'static str,
    /// The run's id.
    pub run_id: String,
    /// When it started, UTC.
    pub started_utc: String,
    /// When it ended, UTC.
    pub ended_utc: String,
    /// The exit code.
    pub exit_code: u8,
    /// Why, with no PC detail.
    pub reason: String,
    /// What was asked.
    pub request: Asked,
    /// Whether this was the gate, or a smaller run.
    pub gate: bool,
    /// The verdict, once the run is over.
    pub verdict: Option<Verdict>,
    /// The rules, with what the run has. Without the gate only the first counts.
    pub rules: Vec<Rule>,
    /// What made it fail: `clips` and `time` are the rules, `engine` is [`EngineFacts::failed`].
    pub decided_by: Vec<&'static str>,
    /// Why nothing in this run says anything of the recorder, if so: the testbed ended, another
    /// engine ran beside the harness's, or the PC was locked at the end.
    pub spoiled: Option<&'static str>,
    /// The verdict in one line.
    pub result: Option<String>,
    /// Each save, in order.
    pub saves: Vec<SaveFacts>,
    /// How many clips the engine had kept as damaged. The messages of their saves say what was wrong
    /// with them, and they are deleted like all others.
    pub damaged_clips: usize,
    /// What the gate only warns about.
    pub listed: Vec<Listed>,
    /// Any other check that warned, and in how many clips.
    pub other_warnings: BTreeMap<String, usize>,
    /// The engine.
    pub engine: Option<EngineFacts>,
    /// The testbed's run tag.
    pub run_tag: Option<u8>,
    /// The display.
    pub display: Option<DisplayFacts>,
    /// The adapter that drives it.
    pub adapter: Option<AdapterFacts>,
    /// Each phase.
    pub phases: Vec<PhaseRecord>,
    /// The testbed.
    pub testbed: Option<ChildFacts>,
    /// The warm-up's steady second.
    pub warmup: Option<WarmupFacts>,
    /// The testbed's frames before the engine started, for as long as a clip is.
    pub testbed_alone: Option<Evenness>,
    /// Its frames from then until the engine was told to end.
    pub testbed_beside_the_engine: Option<Evenness>,
    /// What pruning did.
    pub prune: Pruned,
    /// The files in the run folder.
    pub files: Vec<String>,
}

impl EngineReport {
    /// A report of a run that has just started. Until it ends, its reason says that it didn't: the
    /// report is written as the run goes.
    pub fn new(run_id: &str, started_utc: String, request: Asked) -> EngineReport {
        EngineReport {
            kairo_harness: 1,
            verb: "engine",
            tool: env!("CARGO_PKG_VERSION"),
            run_id: run_id.to_owned(),
            started_utc,
            ended_utc: String::new(),
            exit_code: exit::INTERNAL,
            reason: "stopped before its end".to_owned(),
            gate: request.not_the_gate().is_none(),
            request,
            verdict: None,
            rules: Vec::new(),
            decided_by: Vec::new(),
            spoiled: None,
            result: None,
            saves: Vec::new(),
            damaged_clips: 0,
            listed: Vec::new(),
            other_warnings: BTreeMap::new(),
            engine: None,
            run_tag: None,
            display: None,
            adapter: None,
            phases: Vec::new(),
            testbed: None,
            warmup: None,
            testbed_alone: None,
            testbed_beside_the_engine: None,
            prune: Pruned::default(),
            files: Vec::new(),
        }
    }

    /// Records `phase`: how long it took and how it went.
    pub fn phase(&mut self, phase: Phase, seconds: f64, outcome: PhaseOutcome) {
        self.phases.push(PhaseRecord {
            name: phase.name(),
            limit_s: phase.limit_s(self.request.saves, self.request.every_s),
            seconds: (seconds * 1_000.0).round() / 1_000.0,
            outcome,
        });
    }

    /// Adds the phases that never ran, each in its place: the stop comes after a start that failed.
    pub fn skip_the_rest(&mut self) {
        let ran = std::mem::take(&mut self.phases);
        for phase in Phase::ALL {
            match ran.iter().find(|p| p.name == phase.name()) {
                Some(record) => self.phases.push(record.clone()),
                None => self.phase(phase, 0.0, PhaseOutcome::Skipped),
            }
        }
    }

    /// Keeps what kairo-verify, which ended with `code` after `seconds`, says of the clip of
    /// `saves[at]`. An error means that it judged nothing.
    pub fn judge(
        &mut self,
        at: usize,
        code: Option<i32>,
        seconds: f64,
        report: Option<&Value>,
    ) -> Result<(), Outcome> {
        let judged = outcome::verify(code, report);
        let report = report.filter(|_| judged.code == exit::OK);
        let text = |value: &Value, key: &str| value.get(key)?.as_str().map(str::to_owned);
        let checks = report.and_then(|r| r.get("checks")?.as_array().cloned());
        let checks = checks.unwrap_or_default();
        let with = |wanted: &[&str]| -> Vec<Finding> {
            let checks = checks.iter().filter(|check| {
                let status = check.get("status").and_then(Value::as_str);
                status.is_some_and(|status| wanted.contains(&status))
            });
            let finding = |check| {
                Some(Finding {
                    id: text(check, "id")?,
                    detail: text(check, "detail").unwrap_or_default(),
                })
            };
            checks.filter_map(finding).collect()
        };
        let passed = with(&["pass"]);
        let fine = LISTED.iter().map(|(id, _)| *id);
        let fine = fine.filter(|id| passed.iter().any(|f| f.id == *id));
        let stability = "source.stability";
        let warned = with(&["warn"]);
        let source = checks
            .iter()
            .find(|c| text(c, "id").as_deref() == Some(stability));
        let source = source.filter(|_| warned.iter().any(|f| f.id == stability));
        let save = &mut self.saves[at];
        save.judged = Some(Judged {
            exit_code: code,
            seconds,
            verdict: report.and_then(|r| text(r, "verdict")),
            failing: with(&["fail", "error"]),
            testbed_missed: source.is_some_and(testbed_missed),
            warned,
            fine: fine.collect(),
        });
        if judged.code != exit::OK {
            save.unjudged(judged.reason);
            return Err(judged);
        }
        save.message = report.and_then(|r| text(r, "error"));
        save.not_counted = save.excuse();
        Ok(())
    }

    /// Why the run says nothing of the recorder, although nothing speaks against that either. Empty
    /// if every clip is good and counts.
    fn doubts(&self) -> Vec<String> {
        let of = self.request.saves;
        let mut spoiled: BTreeMap<&str, u32> = BTreeMap::new();
        for why in self.saves.iter().filter_map(|save| save.not_counted) {
            *spoiled.entry(why).or_default() += 1;
        }
        let spoiled = spoiled.into_iter().map(|(why, saves)| match why {
            TESTBED_MISSED => format!(
                "the testbed ran evenly until the recorder started, then missed frames \
                 ({saves} of {of} saves)"
            ),
            _ => format!("{why} ({saves} of {of} saves)"),
        });
        let mut doubts: Vec<String> = spoiled.collect();
        let uncovered = |save: &SaveFacts| save.covers_the_save_before == Some(false);
        if self.gate && self.saves.iter().any(uncovered) {
            doubts.push("a clip doesn't cover the save before it".to_owned());
        }
        if let Some(why) = self.engine.as_ref().and_then(|engine| engine.not_told) {
            doubts.push(format!("nobody saw the engine end: {why}"));
        }
        let passed = self.saves.iter().filter(|save| save.passed()).count();
        if doubts.is_empty() && passed < of as usize {
            doubts.push(self.reason.clone());
        }
        doubts
    }

    /// The run is over, for `self.reason`: the verdict, which rule made it, the line that says both,
    /// and what only warned.
    pub fn conclude(&mut self) {
        let judged = self.saves.iter().filter_map(|s| s.judged.as_ref());
        let judged: Vec<&Judged> = judged.collect();
        let count = |is: &dyn Fn(&Judged) -> bool| judged.iter().filter(|j| is(j)).count();
        let listed = LISTED.map(|(id, what)| Listed {
            id,
            what,
            fine: count(&|j| j.fine.contains(&id)),
            warned: count(&|j| j.warned.iter().any(|f| f.id == id)),
        });
        for Finding { id, .. } in judged.iter().flat_map(|j| &j.warned) {
            if !listed.iter().any(|l| l.id == id) {
                *self.other_warnings.entry(id.clone()).or_default() += 1;
            }
        }
        self.listed = listed.to_vec();

        let (saves, of) = (&self.saves, self.request.saves as usize);
        let count = |keeps: fn(&SaveFacts) -> bool| saves.iter().filter(|s| keeps(s)).count();
        let rule = |rule, needed, got| Rule {
            rule,
            needed,
            got,
            of,
        };
        let clips = rule("clips", of, count(SaveFacts::passed));
        let time = rule("time", READY_MIN, count(SaveFacts::ready));
        let failed = self.engine.as_ref().and_then(|engine| engine.failed);
        let broken = [
            failed.map(|why| ("engine", format!("the engine ({why})"))),
            (count(SaveFacts::failed) > 0).then(|| ("clips", "the clips".to_owned())),
            (self.gate && count(SaveFacts::late) > of - READY_MIN)
                .then(|| ("time", "the time".to_owned())),
        ];
        let (broken, by): (Vec<_>, Vec<_>) = broken.into_iter().flatten().unzip();
        let doubts = self.doubts();
        let (verdict, line) = if let Some(why) = self.spoiled {
            (Verdict::NotJudged, format!("NOT JUDGED: {why}"))
        } else if !broken.is_empty() {
            self.decided_by = broken;
            (Verdict::Fail, format!("FAILED by {}", by.join(" and ")))
        } else if !doubts.is_empty() {
            let doubts = doubts.join(" and ");
            (Verdict::NotJudged, format!("NOT JUDGED: {doubts}"))
        } else {
            (Verdict::Pass, "PASSED".to_owned())
        };
        let mut line = format!("{line}; {}: {}", self.request.plan(), clips.text());
        if self.gate {
            line = format!("GATE {line}, {}", time.text());
        } else {
            let clips = saves.iter().filter(|s| s.clip.is_some());
            if let Some(took) = clips.filter_map(|s| s.took_ms).reduce(f64::max) {
                line += &format!(", the slowest ready after {took:.0} ms");
            }
        }
        if let Some(not) = self.request.not_the_gate() {
            line += &format!(". This is {not}");
        }
        self.rules = if self.gate {
            vec![clips, time]
        } else {
            vec![clips]
        };
        self.verdict = Some(verdict);
        self.result = Some(line);
    }

    /// The JSON text.
    pub fn json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default() + "\n"
    }

    /// Writes the report into `folder`, whole or not at all.
    pub fn write(&self, folder: &Path) -> std::io::Result<()> {
        write_report(folder, &self.json())
    }

    /// The summary for standard output, after the clips' rows. `pc` prints the job's last 40 lines,
    /// and these fit there with 20 rows. The verdict is last.
    pub fn summary(&self) -> String {
        let mut text = summary_head(&self.run_id, self.exit_code, &self.reason, &self.phases);
        if let Some(alone) = &self.testbed_alone {
            let beside = self.testbed_beside_the_engine.as_ref();
            let beside = beside.map(|b| format!(", and {} beside it", b.share()));
            let _ = writeln!(
                text,
                "the testbed missed {} of its frames before the engine started{}",
                alone.share(),
                beside.unwrap_or_default()
            );
        }
        if let Some(why) = self.engine.as_ref().and_then(|engine| engine.not_told) {
            let _ = writeln!(
                text,
                "the engine was killed without being told to end: {why}"
            );
        }
        if self.damaged_clips > 0 {
            let _ = writeln!(
                text,
                "clips that the engine had kept as damaged: {}, deleted like all others; what it \
                 said of them is in harness.json",
                self.damaged_clips
            );
        }
        let read = |save: &&SaveFacts| matches!(save.verdict(), Some("pass" | "fail"));
        let read = self.saves.iter().filter(read).count();
        if read > 0 {
            let fine = |l: &Listed| format!("{} {}", l.what, l.fine);
            let fine: Vec<String> = self.listed.iter().map(fine).collect();
            let fine = fine.join(", ");
            let _ = writeln!(
                text,
                "these decide nothing; fine in how many of {read} clips: {fine}"
            );
        }
        if !self.other_warnings.is_empty() {
            let warned = self.other_warnings.iter();
            let warned: Vec<String> = warned.map(|(id, n)| format!("{id} {n}")).collect();
            let _ = writeln!(
                text,
                "other warnings, in how many clips: {}",
                warned.join(", ")
            );
        }
        if let Some(result) = &self.result {
            let _ = writeln!(text, "{result}");
        }
        text
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::report::REPORT;
    use crate::warmup::{Steady, Unsteady};
    use serde_json::json;

    #[test]
    fn the_limits_fit_the_job() {
        // pc gives kairo-devrun this number; change both together.
        let pc = include_str!("../../../tools/mac/pc");
        assert!(pc.contains("max=$((saves * (slot + 127) + 210))"));
        assert_eq!(max_seconds(20, 20), 3_350);
        for (saves, every) in (1..=GATE_SAVES).flat_map(|n| (5..=60).map(move |s| (n, s))) {
            let sum =
                |phases: &[Phase]| -> u32 { phases.iter().map(|p| p.limit_s(saves, every)).sum() };
            // Up to 2 s more each: for a save, the kills of kairo-cli and kairo-verify and the
            // clip's deletion; and once, the kills of the testbed, the engine and two more
            // kairo-clis, and the folder's deletion.
            assert!(sum(&Phase::ALL) + saves * 6 + 10 < max_seconds(saves, every));
            let through_the_stop = sum(&Phase::ALL[1..6]) + saves * 2 + 6;
            assert!(testbed_seconds(saves, every) > through_the_stop);
        }
        let names = [
            "setup", "testbed", "warmup", "engine", "saves", "stop", "verify",
        ];
        assert_eq!(Phase::ALL.map(Phase::name), names);
    }

    fn said(code: i32, out: &Value) -> Call {
        Call {
            code: Some(code),
            out: out.to_string(),
            err: String::new(),
        }
    }

    fn failed(error: &Value) -> Call {
        let press = json!({"ok": false, "method": "clip.save", "error": error,
            "pressed_qpc": 900_000_000, "took_ms": 80.6});
        said(1, &press)
    }

    /// What kairo-cli prints of a clip that was pressed at `at_s` and there `took_ms` later.
    fn clip(at_s: i64, took_ms: f64) -> Call {
        let result = json!({"jobId": "j1", "clipId": "c1", "durationMs": 30_250,
            "fileName": "2026-12-26_19-31-07_Example Game.mp4",
            "missingSound": [{"track": "mic", "missingMs": 21}]});
        let printed = json!({"ok": true, "method": "clip.save", "round_trip_ms": 1.5,
            "result": result, "pressed_qpc": at_s * 10_000_000, "took_ms": took_ms});
        said(0, &printed)
    }

    #[test]
    fn a_status_says_why_there_is_nothing_to_save_yet() {
        let status = |state: &str, buffered: u64, locked: bool, on: bool| {
            let buffer = json!({"bufferedMs": buffered, "capacityMs": 120_000, "bytes": 5});
            let result = json!({"state": state, "buffer": buffer, "savesInFlight": 0,
                "sessionLocked": locked, "displayOn": on});
            let status = said(
                0,
                &json!({"ok": true, "method": "engine.status", "result": result}),
            );
            status.status().unwrap()
        };
        assert_eq!(status("recording", 31_000, false, true).not_yet(), None);
        for (state, buffered, why) in [
            (
                "recording",
                30_999,
                "it records, but its buffer didn't fill",
            ),
            ("idle", 60_000, "its state is idle"),
            ("paused", 60_000, "its state is paused"),
            ("failed", 60_000, "its state is failed"),
            ("C:\\x", 60_000, "its state is unknown"),
        ] {
            let status = status(state, buffered, false, true);
            assert_eq!(status.not_yet(), Some(Refusal::engines(why)));
            assert_eq!(status.on_hold(), None);
        }
        // No recorder could record then.
        for (locked, on, why) in [
            (true, true, "the PC is locked"),
            (false, false, "the screens are off"),
        ] {
            let status = status("paused", 60_000, locked, on);
            assert_eq!(status.not_yet(), Some(Refusal::others(why)));
            assert_eq!(status.on_hold(), Some(why));
        }
        let none = said(0, &json!({"ok": true, "result": {"state": "idle"}}));
        let why = Refusal::others("kairo-cli printed no status");
        assert_eq!(none.status(), Err(why));
        // What it is told to do needs no answer but that it does it.
        assert_eq!(none.done(), Ok(()));
        let failed = failed(&json!({"code": -32_001, "message": "x"}));
        assert!(failed.done().is_err_and(|why| why.engines));
    }

    #[test]
    fn an_early_end_says_whose_doing_it_is() {
        for (code, engines, why) in [
            (Some(1), true, "ended before it recorded"),
            (Some(0xC000_0005_u32.cast_signed()), true, "ended before"),
            (None, true, "ended before it recorded"),
            (Some(3), true, "didn't find the testbed's window"),
            (Some(4), true, "can't use the graphics card"),
            // Another version of it, or half of one: the recorder never ran.
            (Some(2), false, "older than the harness"),
            (Some(DLL_NOT_FOUND), false, "couldn't load a DLL"),
        ] {
            let early = ended_early(code);
            assert_eq!(early.engines, engines, "{code:?}");
            assert!(early.why.contains(why), "{code:?}: {}", early.why);
        }
    }

    #[test]
    fn every_failed_save_has_a_name_and_none_names_the_pc() {
        let own = |message: &str| failed(&json!({"code": 0, "message": message}));
        let clip_failed = |reason: &str| {
            let data = json!({"jobId": "j1", "reason": reason, "message": "C:\\kairo"});
            failed(&json!({"code": 0, "message": "C:\\kairo", "data": data}))
        };
        let refused = failed(&json!({"code": -32_602, "message": "C:\\x"}));
        // Whether it is the engine's doing, and what it is called.
        for (call, engines, why) in [
            (refused, true, "the engine refused the call"),
            (
                clip_failed("noFootage"),
                true,
                "the engine had no pictures from before the press",
            ),
            (
                clip_failed("cannotWrite"),
                true,
                "the engine couldn't write the clip",
            ),
            (
                clip_failed("badFile"),
                true,
                "the engine's own check found the clip bad",
            ),
            (clip_failed("internal"), true, "the engine couldn't save"),
            (clip_failed("diskFull"), false, "the disk is full"),
            (
                own("the engine isn't running"),
                true,
                "the engine isn't running",
            ),
            (
                own("the engine didn't answer in time"),
                true,
                "the engine didn't answer in time",
            ),
            (
                own("the engine closed the connection"),
                true,
                "the engine closed the connection",
            ),
            // The engine had taken the save.
            (
                failed(
                    &json!({"code": 0, "message": "no clip after 25 s", "data": {"jobId": "j"}}),
                ),
                true,
                "no clip after 25 s",
            ),
            (
                own("access denied: the pipe isn't for this user, or isn't the engine's"),
                false,
                "access denied: the pipe isn't for this user, or isn't the engine's",
            ),
            (
                own("can't tell the pipe's name: S-1-5-21"),
                false,
                "kairo-cli failed",
            ),
        ] {
            let save = SaveFacts::read(&[], &call);
            assert_eq!(save.problem, Some(why));
            assert!(save.message.is_some() && save.clip.is_none());
            assert_eq!(save.not_counted, (!engines).then_some(why));
            assert_eq!((save.failed(), save.late()), (engines, engines), "{why}");
            // It was pressed all the same, and took its time.
            assert_eq!(
                (save.pressed_qpc, save.took_ms),
                (Some(900_000_000), Some(80.6))
            );
            let counts = if engines { "" } else { " (not counted)" };
            assert_eq!(
                save.row(),
                format!("   1        0.0        81       -  {why}{counts}")
            );
        }
        // The words are kairo-pipe's and kairo-cli's, and the damaged clip's name is the engine's.
        let pipe = include_str!("../../kairo-pipe/src/client.rs");
        let cli = include_str!("../../kairo-cli/src/engine.rs");
        let (last, pipes) = CLI_SAYS.split_last().unwrap();
        for (says, _) in pipes {
            assert!(pipe.contains(&format!("=> \"{says}\",")), "{says}");
        }
        assert_eq!(last.0, "no clip after 25 s");
        assert!(cli.contains("const CLIP: Duration = Duration::from_secs(25);"));
        assert!(cli.contains("format!(\"no clip after {} s\", CLIP.as_secs())"));
        let saver = include_str!("../../kairo-engine/src/save.rs");
        assert!(
            saver.contains("format!(\"{name} (damaged)\")") && is_damaged("x (damaged) (2).mp4")
        );
        let nothing = |code, out: &str| {
            let (out, err) = (out.to_owned(), "usage: kairo-cli\n".to_owned());
            SaveFacts::read(&[], &Call { code, out, err })
        };
        for (save, why) in [
            (nothing(None, ""), "kairo-cli ran past its limit"),
            (nothing(Some(2), ""), OLD_CLI),
            (nothing(Some(1), "{"), "kairo-cli printed no answer"),
        ] {
            assert_eq!((save.problem, save.not_counted), (Some(why), Some(why)));
            assert_eq!(save.message.as_deref(), Some("usage: kairo-cli"));
            assert_eq!(
                save.row(),
                format!("   1          -         -       -  {why} (not counted)")
            );
        }
        // A clip's name with a folder in it, and an answer without its press.
        for (from, to) in [("2026-12", "..\\\\2026-12"), ("pressed_qpc", "pressed")] {
            let mut call = clip(100, 400.0);
            call.out = call.out.replace(from, to);
            let save = SaveFacts::read(&[], &call);
            let why = Some("kairo-cli's answer lacks the clip or the press");
            assert_eq!((save.problem, save.not_counted), (why, why));
        }
    }

    #[test]
    fn a_clip_covers_the_save_before_it_or_says_that_it_does_not() {
        let mut saves: Vec<SaveFacts> = Vec::new();
        let late = |at_s, took_ms| clip(at_s, took_ms);
        for call in [
            clip(100, 400.0),
            clip(120, 400.0),
            // Exactly the clip's length later, then a second more.
            clip(150, 31_000.0),
            clip(181, 400.0),
            // Pressed while the one before was still being saved.
            late(200, 20_500.0),
            clip(220, 400.0),
            failed(&json!({"code": 0, "message": "no clip after 25 s"})),
        ] {
            let save = SaveFacts::read(&saves, &call);
            saves.push(save);
        }
        let covers: Vec<_> = saves.iter().map(|s| s.covers_the_save_before).collect();
        let [yes, no] = [Some(true), Some(false)];
        assert_eq!(covers, [None, yes, yes, no, yes, no, no]);
        assert_eq!(saves[1].pressed_s, Some(20.0));
        assert_eq!(
            saves[1].row(),
            "   2       20.0       400   30.25  not judged"
        );
        // What kairo-verify gets.
        let args = saves[1].verify_args().unwrap().join(" ");
        assert_eq!(
            args,
            "check clips/2026-12-26_19-31-07_Example Game.mp4 --profile engine --gate m3 \
             --testbed-log testbed.log --pressed-at 1200000000 --length 30 --json verify-02.json"
        );
        assert_eq!(saves[6].verify_args(), None);
        let clip = saves[1].clip.as_mut().unwrap();
        clip.shortened = Some(json!({"askedMs": 30_000, "reason": "justStarted"}));
        let args = saves[1].verify_args().unwrap();
        assert_eq!(args.last().unwrap(), "--shortened");
    }

    /// A report of kairo-verify's.
    fn verified(verdict: &str, checks: &[(&str, &str)]) -> Value {
        let check = |(id, status): &(&str, &str)| {
            let detail = format!("{id} says {status}");
            json!({"id": id, "status": status, "detail": detail})
        };
        let checks: Vec<Value> = checks.iter().map(check).collect();
        json!({"kairo_verify": 1, "verdict": verdict, "checks": checks})
    }

    /// A run that asked for `saves`, one every `every` seconds, and got them all in 400 ms, each
    /// clip good.
    fn run(saves: u32, every: u32) -> EngineReport {
        let asked = Asked {
            saves,
            every_s: every,
            length_s: LENGTH_S,
            engine_args: Vec::new(),
        };
        let id = "engine-20270105-201500";
        let mut report = EngineReport::new(id, "2027-01-05T20:15:00Z".to_owned(), asked);
        let good = verified("pass", &LISTED.map(|(id, _)| (id, "pass")));
        for n in 0..saves {
            let call = clip(i64::from(1_000 + n * every), 400.0);
            report.saves.push(SaveFacts::read(&report.saves, &call));
            let judged = report.judge(n as usize, Some(0), 6.5, Some(&good));
            assert_eq!(judged, Ok(()));
        }
        report.testbed = Some(ChildFacts {
            alive_through_capture: true,
            ..ChildFacts::default()
        });
        report.engine = Some(EngineFacts::default());
        report
    }

    /// The gate after `change`: its verdict, what decided, and its line.
    fn gate(change: impl FnOnce(&mut EngineReport)) -> (Verdict, Vec<&'static str>, String) {
        let mut report = run(20, 20);
        change(&mut report);
        report.conclude();
        let line = report.result.unwrap();
        assert!(report.gate && line.starts_with("GATE "));
        // The spacing is always there, and what the rules make of the clips.
        assert!(line.contains("; 20 saves, one every 20 s: "), "{line}");
        (report.verdict.unwrap(), report.decided_by, line)
    }

    /// The clip of the save at `at` fails these checks.
    fn bad(at: usize, checks: &'static [&'static str]) -> impl Fn(&mut EngineReport) {
        move |report| {
            let checks: Vec<_> = checks.iter().map(|id| (*id, "fail")).collect();
            let bad = verified("fail", &checks);
            assert_eq!(report.judge(at, Some(1), 6.0, Some(&bad)), Ok(()));
        }
    }

    /// The first `many` saves take a second.
    fn slow(many: usize) -> impl Fn(&mut EngineReport) {
        move |report| {
            for save in &mut report.saves[..many] {
                save.took_ms = Some(READY_MS);
            }
        }
    }

    #[test]
    fn the_gate_takes_20_good_clips_and_19_within_a_second() {
        let (verdict, by, line) = gate(slow(1));
        assert_eq!((verdict, by), (Verdict::Pass, vec![]));
        assert_eq!(
            line,
            "GATE PASSED; 20 saves, one every 20 s: 20 of 20 clips pass (20 needed), 19 of 20 were \
             ready less than 1 s after the press (19 needed)"
        );
        let (verdict, by, line) = gate(slow(2));
        assert_eq!((verdict, by), (Verdict::Fail, vec!["time"]));
        assert!(line.starts_with("GATE FAILED by the time; "), "{line}");
        assert!(line.contains("20 of 20 clips pass (20 needed), 18 of 20 were"));
        // One clip that isn't good, or isn't there.
        let (verdict, by, line) = gate(bad(4, &["cadence.drops_dups"]));
        assert_eq!((verdict, by), (Verdict::Fail, vec!["clips"]));
        assert!(line.starts_with("GATE FAILED by the clips; "), "{line}");
        assert!(line.contains("19 of 20 clips pass"), "{line}");
        let lost = |r: &mut EngineReport| {
            r.saves[4].lose(Refusal::engines("no clip after 25 s"));
            slow(1)(r);
        };
        assert_eq!(gate(lost).1, ["clips", "time"]);
        // A clip that kairo-verify can't read.
        let (verdict, by, _) = gate(|r| {
            let unreadable = json!({"kairo_verify": 1, "verdict": "error", "error": "no moov"});
            r.judge(8, Some(3), 0.1, Some(&unreadable)).unwrap();
            assert_eq!(r.saves[8].message.as_deref(), Some("no moov"));
            let row = r.saves[8].row();
            let word = "FAIL: kairo-verify can't read the clip";
            assert!(row.ends_with(word), "{row}");
        });
        assert_eq!((verdict, by), (Verdict::Fail, vec!["clips"]));
    }

    #[test]
    fn an_engine_that_fails_by_itself_fails_the_gate() {
        // Whatever its clips are: it was told to end, and did it badly or not at all.
        let crash = Some(0xC000_0005_u32.cast_signed());
        for (code, killed, why) in [
            (
                crash,
                false,
                "it ended with an error when it was told to end",
            ),
            (
                Some(1),
                false,
                "it ended with an error when it was told to end",
            ),
            (Some(1), true, "it didn't end when it was told to"),
            (None, true, "it didn't end when it was told to"),
        ] {
            let (verdict, by, line) = gate(|r| {
                let engine = r.engine.as_mut().unwrap();
                (engine.exit_code, engine.killed) = (code, killed);
                engine.ended(Ok(()));
            });
            assert_eq!((verdict, by), (Verdict::Fail, vec!["engine"]), "{code:?}");
            let start = format!("GATE FAILED by the engine ({why}); ");
            assert!(line.starts_with(&start), "{line}");
        }
        // It ended after five saves. The fifteen that never were aren't slow ones.
        let (verdict, by, line) = gate(|r| {
            r.saves.truncate(5);
            r.engine.as_mut().unwrap().failed = Some("it ended by itself");
        });
        assert_eq!((verdict, by), (Verdict::Fail, vec!["engine"]));
        assert!(line.contains(": 5 of 20 clips pass"), "{line}");
        // With all the rest that can be wrong.
        let (_, by, line) = gate(|r| {
            r.engine.as_mut().unwrap().failed = Some("it ended by itself");
            bad(4, &["av.offset"])(r);
            slow(2)(r);
        });
        assert_eq!(by, ["engine", "clips", "time"]);
        let start = "GATE FAILED by the engine (it ended by itself) and the clips and the time; ";
        assert!(line.starts_with(start), "{line}");
        // The first thing that it did wrong is the one that is said.
        let mut engine = EngineFacts {
            failed: Some("it was never ready to save"),
            ..EngineFacts::default()
        };
        engine.ended(Ok(()));
        assert_eq!(engine.failed, Some("it was never ready to save"));
    }

    /// A warning of `source.stability`'s, as kairo-verify writes it.
    fn stability(missed: u32, unlogged: u32) -> Value {
        let (share, most) = (f64::from(missed) / 5_400.0, 0.001);
        json!({"id": "source.stability", "status": "warn", "detail": "rerun",
            "value": {"frames": 5_400, "missed": missed, "unlogged": unlogged, "share": share},
            "limit": {"max_share": most}})
    }

    /// The clip of the save at `at` has this verdict, this failing check if any, and this warning.
    fn warned(
        at: usize,
        failing: Option<(&str, &str)>,
        warning: Value,
    ) -> impl Fn(&mut EngineReport) {
        let verdict = if failing.is_some() { "fail" } else { "pass" };
        let mut clip = verified(verdict, &[]);
        let checks = clip["checks"].as_array_mut().unwrap();
        if let Some((id, detail)) = failing {
            checks.push(json!({"id": id, "status": "fail", "detail": detail}));
        }
        checks.push(warning);
        move |report| report.judge(at, Some(1), 6.0, Some(&clip)).unwrap()
    }

    const EVENLY: &str = "the testbed ran evenly until the recorder started, then missed frames";
    const SILENT: &str = "Mic: never above -90 dBFS, so no microphone was recorded";

    /// Changes the report, and the reason that is then given.
    type Spoiled = (Box<dyn Fn(&mut EngineReport)>, &'static str);

    #[test]
    fn what_something_else_spoiled_is_no_pass_and_no_failure() {
        let drops = Some(("cadence.drops_dups", "12 drops"));
        let silent = Some(("audio.routing", SILENT));
        let short = |reason: &'static str| {
            move |r: &mut EngineReport| {
                bad(7, &["duration", "content.window"])(r);
                let clip = r.saves[7].clip.as_mut().unwrap();
                clip.shortened = Some(json!({"askedMs": 30_000, "reason": reason}));
                r.saves[7].not_counted = r.saves[7].excuse();
            }
        };
        let lost = |why| move |r: &mut EngineReport| r.saves[7].lose(Refusal::others(why));
        let unread = |code: Option<i32>, why: &'static str| {
            move |r: &mut EngineReport| {
                let judged = r.judge(7, code, 120.0, None).unwrap_err();
                assert_eq!((judged.reason, r.saves[7].problem), (why, Some(why)));
                assert_eq!(r.saves[7].verdict(), None);
            }
        };
        let nothing = json!({"id": "x", "status": "pass"});
        let spoiled: Vec<Spoiled> = vec![
            // The testbed missed too much of it, or its log does; whether the clip failed or not.
            (Box::new(warned(7, None, stability(6, 0))), EVENLY),
            (Box::new(warned(7, drops, stability(6, 0))), EVENLY),
            (Box::new(warned(7, drops, stability(0, 1))), EVENLY),
            (Box::new(warned(7, silent, stability(6, 0))), EVENLY),
            (Box::new(warned(7, silent, nothing)), NO_SIGNAL),
            (Box::new(short("paused")), PAUSED),
            (Box::new(lost("the disk is full")), "the disk is full"),
            (
                Box::new(unread(None, "kairo-verify ran past its limit")),
                "kairo-verify ran past its limit",
            ),
            (
                Box::new(unread(Some(1), "kairo-verify wrote no report")),
                "kairo-verify wrote no report",
            ),
        ];
        for (change, why) in &spoiled {
            let (verdict, by, line) = gate(change);
            assert_eq!((verdict, by), (Verdict::NotJudged, vec![]), "{why}");
            let start = format!("GATE NOT JUDGED: {why} (1 of 20 saves); ");
            assert!(line.starts_with(&start), "{line}");
            // Being slow doesn't count then either: with one more slow one the time is still kept.
            let (verdict, ..) = gate(|r| {
                r.saves[7].took_ms = Some(READY_MS);
                slow(1)(r);
                change(r);
            });
            assert_eq!(verdict, Verdict::NotJudged, "{why}");
            // Another clip is bad by itself: that one counts.
            let (verdict, by, _) = gate(|r| {
                change(r);
                bad(8, &["av.offset"])(r);
            });
            assert_eq!((verdict, by), (Verdict::Fail, vec!["clips"]), "{why}");
        }
        // Each reason once, with its saves.
        let (_, _, line) = gate(|r| {
            for at in [3, 4, 5] {
                warned(at, drops, stability(400, 0))(r);
            }
            r.saves[9].lose(Refusal::others("kairo-cli ran past its limit"));
        });
        let both =
            format!("kairo-cli ran past its limit (1 of 20 saves) and {EVENLY} (3 of 20 saves)");
        assert!(
            line.starts_with(&format!("GATE NOT JUDGED: {both}; ")),
            "{line}"
        );
        // The rows say it too.
        let mut report = run(20, 20);
        warned(7, None, stability(6, 0))(&mut report);
        let row = report.saves[7].row();
        assert!(
            row.ends_with("PASS (not counted: the testbed missed frames)"),
            "{row}"
        );
        warned(7, drops, stability(6, 0))(&mut report);
        let row = report.saves[7].row();
        let word = "FAIL: cadence.drops_dups (not counted: the testbed missed frames)";
        assert!(row.ends_with(word), "{row}");
    }

    #[test]
    fn what_is_the_recorders_own_stays_a_failure() {
        let drops = Some(("cadence.drops_dups", "12 drops"));
        let mut skipped = stability(6, 0);
        skipped["status"] = json!("skip");
        for (what, change) in [
            // Barcodes that advance at another rate than the testbed drew: the clip's own clock.
            ("its clock", warned(7, drops, stability(5, 0))),
            ("the check didn't run", warned(7, drops, skipped)),
            (
                "another track is silent",
                warned(7, Some(("audio.routing", "Game: no beep")), json!({})),
            ),
        ] {
            let (verdict, by, _) = gate(change);
            assert_eq!((verdict, by), (Verdict::Fail, vec!["clips"]), "{what}");
        }
        // The microphone was silent, and something else is wrong too.
        let more = verified("fail", &[("audio.routing", "fail"), ("av.offset", "fail")]);
        let more = more.to_string().replace("audio.routing says fail", SILENT);
        let more: Value = serde_json::from_str(&more).unwrap();
        let (verdict, ..) = gate(|r| r.judge(7, Some(1), 6.0, Some(&more)).unwrap());
        assert_eq!(verdict, Verdict::Fail);
        // It is short for any other reason than a pause.
        for reason in ["justStarted", "restarted", "memoryLimit", "stopped", "new"] {
            let (verdict, ..) = gate(|r| {
                let clip = r.saves[7].clip.as_mut().unwrap();
                clip.shortened = Some(json!({"askedMs": 30_000, "reason": reason}));
                bad(7, &["duration"])(r);
            });
            assert_eq!(verdict, Verdict::Fail, "{reason}");
        }
        // The words and fields that this reads are kairo-verify's.
        let checks = include_str!("../../kairo-verify/src/checks/content.rs");
        for part in [
            &format!("format!(\"{DEAD_MIC}{{"),
            "\"unlogged\": st.unlogged, \"share\": share,",
            "json!({\"max_share\": max,",
        ] {
            assert!(checks.contains(part), "{part}");
        }
    }

    #[test]
    fn a_run_that_shows_nothing_of_the_recorder_is_not_judged() {
        // Whatever the clips and the engine are.
        for why in [
            "the testbed ended during the run",
            "another kairo-engine started meanwhile",
            "the PC is locked",
        ] {
            let (verdict, by, line) = gate(|r| {
                bad(8, &["av.offset"])(r);
                r.engine.as_mut().unwrap().failed = Some("it ended by itself");
                r.spoiled = Some(why);
            });
            assert_eq!((verdict, by), (Verdict::NotJudged, vec![]));
            assert!(
                line.starts_with(&format!("GATE NOT JUDGED: {why}; ")),
                "{line}"
            );
        }
        // Nobody looked at the seventh save.
        let (verdict, _, line) = gate(|r| r.saves[7].covers_the_save_before = Some(false));
        assert_eq!(verdict, Verdict::NotJudged);
        let why = "GATE NOT JUDGED: a clip doesn't cover the save before it; ";
        assert!(line.starts_with(why), "{line}");
        // Nobody saw how the engine ends: a pass says that it does so well.
        let killed = |r: &mut EngineReport| {
            let engine = r.engine.as_mut().unwrap();
            (engine.exit_code, engine.killed) = (Some(1), true);
            engine.ended(Err("kairo-cli ran past its limit"));
        };
        let (verdict, _, line) = gate(killed);
        assert_eq!(verdict, Verdict::NotJudged);
        let why = "GATE NOT JUDGED: nobody saw the engine end: kairo-cli ran past its limit; ";
        assert!(line.starts_with(why), "{line}");
        let both = |r: &mut EngineReport| {
            killed(r);
            bad(8, &["av.offset"])(r);
        };
        assert_eq!(gate(both).0, Verdict::Fail);
        // It came to no save, and that wasn't the engine's doing.
        let (verdict, _, line) = gate(|r| {
            r.reason = ended_early(Some(2)).why.to_owned();
            r.saves.clear();
        });
        assert_eq!(verdict, Verdict::NotJudged);
        assert!(line.contains("older than the harness?; 20 saves"), "{line}");
        assert!(line.contains(": 0 of 20 clips pass"), "{line}");
    }

    #[test]
    fn the_recorder_starts_beside_an_even_testbed_only() {
        let even = |basis, misses| {
            Judgement::Steady(Steady {
                basis,
                frames: 5_398,
                display_share: 1.0,
                median_step_hns: 55_568.0,
                step_hns: 55_568.0,
                misses,
            })
        };
        let good = even(Basis::Display, 2);
        assert_eq!(may_start(Some(&good)), Ok(()));
        let facts = Evenness::new(30, &good).unwrap();
        assert_eq!((facts.frames, facts.missed, facts.uneven), (5_398, 2, None));
        assert_eq!(facts.share(), "0.037%");
        // Without the times of its frames kairo-verify can't tell what any clip should show.
        let blind = may_start(Some(&even(Basis::Present, 0))).unwrap_err();
        let why = "the testbed can't tell when its frames were shown";
        assert_eq!((blind.code, blind.text().as_str()), (exit::REFUSED, why));
        let missed = Judgement::Unsteady(Unsteady {
            reason: "the testbed misses frames",
            due: 5_400,
            missed: 54,
            shown: 5_346,
        });
        let refused = may_start(Some(&missed)).unwrap_err();
        assert_eq!(
            (refused.code, refused.text().as_str()),
            (
                exit::REFUSED,
                "the testbed wasn't steady before the recorder started, so run it again: the \
                 testbed misses frames: 5400 frames due, 54 missed, 5346 displayed"
            )
        );
        let facts = Evenness::new(30, &missed).unwrap();
        assert_eq!(facts.uneven, Some("the testbed misses frames"));
        assert_eq!((facts.share().as_str(), facts.seconds), ("1.000%", 30));
        for nothing in [Judgement::NoClock, Judgement::Ended("stdin".to_owned())] {
            assert!(may_start(Some(&nothing)).is_err());
            assert_eq!(Evenness::new(30, &nothing), None);
        }
        assert!(may_start(None).is_err());
    }

    #[test]
    fn any_other_run_says_that_it_is_not_the_gate() {
        let line = |mut report: EngineReport| {
            report.conclude();
            assert!(!report.gate && report.rules.len() == 1);
            assert_eq!(report.verdict, Some(Verdict::Pass));
            report.result.unwrap()
        };
        assert_eq!(
            line(run(1, 20)),
            "PASSED; 1 save: 1 of 1 clips pass (1 needed), the slowest ready after 400 ms. This is \
             not the gate, which takes 20 saves"
        );
        assert!(line(run(20, 30)).contains("a clip may not cover the save before it"));
        let mut own = run(20, 20);
        own.request.engine_args = vec!["--encoder".to_owned(), "mf".to_owned()];
        own.gate = own.request.not_the_gate().is_none();
        assert!(line(own).contains("without options of its own"));
        assert_eq!(run(20, 29).request.not_the_gate(), None);
        let opening = run(20, 20).request.opening("engine-1");
        let first = "engine-1: 20 saves, one every 20 s, 30 s each: the gate\n";
        assert!(opening.starts_with(first) && opening.contains("microphone"));
        let opening = run(1, 20).request.opening("engine-1");
        let first = "engine-1: 1 save, 30 s each: not the gate, which takes 20 saves\n";
        assert!(opening.starts_with(first), "{opening}");
        // One slow save is no failure there, however slow.
        let mut slow = run(1, 20);
        slow.saves[0].took_ms = Some(9_000.0);
        assert!(line(slow).contains("the slowest ready after 9000 ms"));
    }

    #[test]
    fn the_report_keeps_what_the_output_does_not_name() {
        let mut report = run(20, 20);
        report.adapter = Some(AdapterFacts {
            luid: "00000000-0000abcd".to_owned(),
            dxgi_index: 0,
            device: "1002:7550".to_owned(),
            log_device: None,
            matches: None,
        });
        let bad = verified(
            "fail",
            &[
                ("av.offset", "fail"),
                ("av.offset_tight", "warn"),
                ("cadence.judder", "warn"),
            ],
        );
        report.judge(2, Some(1), 6.0, Some(&bad)).unwrap();
        let evenness = |missed| {
            Some(Evenness {
                seconds: 30,
                frames: 5_400,
                missed,
                uneven: None,
            })
        };
        report.testbed_alone = evenness(0);
        report.testbed_beside_the_engine = evenness(54);
        let another = "another kairo-engine started meanwhile";
        report.engine.as_mut().unwrap().not_told = Some(another);
        report.damaged_clips = 2;
        report.phase(Phase::Setup, 0.25, PhaseOutcome::Ok);
        report.phase(Phase::Stop, 20.0, PhaseOutcome::Timeout);
        report.skip_the_rest();
        report.conclude();
        let phases: Vec<&str> = report.phases.iter().map(|p| p.name).collect();
        assert_eq!(phases, Phase::ALL.map(Phase::name));
        let mut lines = report.request.opening(&report.run_id) + HEAD + "\n";
        for save in &report.saves {
            lines += &(save.row() + "\n");
        }
        lines += &report.summary();
        assert!(lines.contains("  30.25  FAIL: av.offset\n"), "{lines}");
        assert!(lines.contains("\nother warnings, in how many clips: cadence.judder 1\n"));
        for line in [
            "the testbed missed 0.000% of its frames before the engine started, and 1.000% beside it",
            "the engine was killed without being told to end: another kairo-engine started meanwhile",
            "clips that the engine had kept as damaged: 2, deleted like all others; what it said of \
             them is in harness.json",
        ] {
            assert!(lines.contains(&format!("\n{line}\n")), "{lines}");
        }
        assert!(
            lines.contains("sound within 10 ms of the picture 19\n"),
            "{lines}"
        );
        // pc shows the last 40 lines of the job's output, and the verdict is the last one.
        assert!(lines.lines().count() <= 40, "{lines}");
        assert_eq!(lines.lines().last(), report.result.as_deref());
        let json: Value = serde_json::from_str(&report.json()).unwrap();
        for private in ["Example Game", "abcd", "7550", ".mp4", ":\\"] {
            assert!(!lines.contains(private), "{private}");
        }
        // The clip's name isn't even in the report, since it has the game's in it.
        assert!(!report.json().contains("Example Game"));
        // What pc reads.
        assert_eq!(
            (&json["kairo_harness"], &json["verb"]),
            (&json!(1), &json!("engine"))
        );
        assert_eq!(json["verdict"], "fail");
        assert!(json["result"].as_str().unwrap().starts_with("GATE FAILED"));
        let findings = &json["saves"][2]["judged"]["failing"];
        assert_eq!(findings[0]["detail"], "av.offset says fail");
        assert_eq!(json["saves"][2]["clip"]["missing_sound"][0]["track"], "mic");
        let dir = std::env::temp_dir().join(format!("kairo-harness-engine-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        report.write(&dir).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join(REPORT)).unwrap(),
            report.json()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
