// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-devrun run`: one job in the owner's session (docs/PLAN.md §3.1).
//!
//! The job's processes live in a kill-on-close job object. They are stopped when the time limit
//! passes, when a game starts or another program's fullscreen window comes to the front
//! ([`kairo_core::stops`]) or, if the job asks, at the owner's first keyboard or mouse input. A job
//! doesn't start at all while there is such a game or window.
//!
//! Otherwise the job ends with its program, and nothing that happens later changes how it ended.
//! What the program leaves running gets [`GRACE`] to finish and is then ended, or at once if one of
//! the stops above comes first. The result file is written atomically, so whoever polls for
//! `<id>.result.json` never reads half a file.
//!
//! No clip of an engine run (`pc harness engine`) outlives it: the owner's microphone is in them.
//! They go after its job, and what a crash or a sign-out left goes before the next job, whichever
//! that is.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use kairo_core::job::{
    self, ABORT_EXIT_CODE, Covers, EndReason, JobFile, JobResult, Priority, WindowMode,
};
use kairo_core::layout::Layout;
use kairo_core::stops::{self, Front, Games, Look, Lookout, Stop, Verdict};
use kairo_core::time;
use kairo_window::platform::foreground_window;
use windows::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CREATE_NEW_CONSOLE, CREATE_NO_WINDOW, NORMAL_PRIORITY_CLASS,
};

use crate::app::{EXIT_BUSY, EXIT_FAILED};
use crate::platform::Job;
use crate::spawn::{self, StartError, Started};
use crate::stage::Stage;
use crate::{devlog, platform};

/// One job at a time on the PC, across sessions.
const RUN_MUTEX: &str = r"Global\Kairo.Devrun.Run";
/// The running job's job object, by which the watch agent, in the same session, tells the job's own
/// fullscreen window from the owner's.
pub const JOB_OBJECT: &str = r"Local\Kairo.Devrun.Job";
/// How often the job is checked: well inside the 2-second budget for stopping after input.
const POLL: Duration = Duration::from_millis(100);
/// How often a job looks for games and fullscreen windows.
const LOOK: Duration = Duration::from_millis(stops::LOOK_EVERY_MS);
/// How long what a job's program leaves running may go on, for a helper that still writes a file.
/// Others would stay for much longer: Microsoft's compiler starts VCTIP.EXE, which sends its usage
/// data, and that one stays for about 15 minutes.
const GRACE: Duration = Duration::from_secs(10);
/// How long a result waits for ended processes to be gone. One that is stuck in a driver never is.
const GONE: Duration = Duration::from_secs(2);
/// How long the result of a stopped job waits for its program to end, for the same reason.
const ENDS: Duration = Duration::from_secs(10);

/// Runs the job in `job_file` and writes its result. Exit code 0 when a result was written.
pub fn main(layout: &Layout, job_file: &str) -> ExitCode {
    let started_utc = time::now_utc();
    let bytes = match fs::read(job_file) {
        Ok(bytes) => bytes,
        Err(error) => {
            devlog::event(layout, "run", &format!("cannot read {job_file}: {error}"));
            return ExitCode::from(EXIT_FAILED);
        }
    };
    let job = match job::parse_job(&bytes) {
        Ok(job) => job,
        Err(error) => {
            let message = format!("invalid job file {job_file}: {error}");
            return match job::peek_job_id(&bytes) {
                Some(id) => refuse(layout, &id, EndReason::InvalidJob, &message, started_utc),
                None => {
                    devlog::event(layout, "run", &message);
                    ExitCode::from(EXIT_FAILED)
                }
            };
        }
    };
    match platform::session_id() {
        Ok(0) => {
            let message = "not in the owner's interactive session (session 0, e.g. SSH); \
                           start jobs through the \\Kairo\\Run task";
            return refuse(
                layout,
                &job.id,
                EndReason::NotInteractive,
                message,
                started_utc,
            );
        }
        Ok(_) => {}
        Err(error) => {
            let message = format!("cannot read the session id: {error}");
            return refuse(
                layout,
                &job.id,
                EndReason::InternalError,
                &message,
                started_utc,
            );
        }
    }
    // Held until this function returns. A second job is refused without touching any file:
    // it may have the same id as the running one.
    let _lock = match platform::NamedMutex::create(RUN_MUTEX) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            let message = format!("job {} not run: another job is still running", job.id);
            devlog::event(layout, "run", &message);
            return ExitCode::from(EXIT_BUSY);
        }
        Err(error) => {
            let message = format!("cannot take the run lock: {error}");
            return refuse(
                layout,
                &job.id,
                EndReason::InternalError,
                &message,
                started_utc,
            );
        }
    };
    let message = format!(
        "job {} starts: {} with {} arguments (max {} s, abort on input: {}, on a game: {})",
        job.id,
        program_name(&job.cmd),
        job.cmd.len().saturating_sub(1),
        job.max_seconds,
        job.abort_on_input,
        !job.game_stops_off_owner_present
    );
    devlog::event(layout, "run", &message);
    let result = execute(layout, &job, &mut look);
    let message = format!(
        "job {} ended: {:?}, exit code {:?}",
        result.id, result.reason, result.exit_code
    );
    devlog::event(layout, "run", &message);
    finish(layout, &result)
}

/// The program's file name only: a job's arguments, and the folder of its program, can name the
/// owner's account or a monitor (CLAUDE.md), so the devrun log never holds them.
fn program_name(cmd: &[String]) -> &str {
    cmd.first()
        .and_then(|program| program.rsplit(['\\', '/']).next())
        .unwrap_or("")
}

/// Jobs whose old logs are pruned, by id prefix, with how many earlier ones to keep: builds,
/// `pc cli` calls and each kind of harness run (tools/mac/remote/build.ps1, cli.ps1 and
/// `pc harness` name them `<prefix><UTC>`, so their ids sort by time). Only ids with a digit after
/// the prefix count, so `harness-displays` is never pruned. The elevated side never deletes
/// anything in the logs folder, which the owner's account can write (M1 contract, Builds), so this
/// owner-side process does.
const PRUNED: [(&str, usize); 8] = [
    ("build-", 10),
    ("cli-", 3),
    ("harness-", 5),
    ("corpus-", 2),
    ("probe-", 5),
    ("sweep-", 5),
    ("compare-", 5),
    (ENGINE, 5),
];

/// Whether `id` is one of the timed jobs named `prefix` and a UTC stamp.
fn timed(id: &str, prefix: &str) -> bool {
    id.strip_prefix(prefix)
        .is_some_and(|stamp| stamp.starts_with(|c: char| c.is_ascii_digit()))
}

/// Deletes the result and output logs of all but the newest `keep` jobs whose ids are `prefix`
/// and a UTC stamp.
fn prune_logs(layout: &Layout, prefix: &str, keep: usize) {
    let Ok(entries) = fs::read_dir(layout.logs_dir()) else {
        return;
    };
    let mut ids: Vec<String> = entries
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter_map(|name| {
            [".result.json", ".out.log", ".err.log"]
                .iter()
                .find_map(|suffix| name.strip_suffix(suffix).map(str::to_owned))
        })
        .filter(|id| timed(id, prefix))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    let old = ids.len().saturating_sub(keep);
    for id in &ids[..old] {
        for path in [
            layout.job_result_file(id),
            layout.job_stdout_file(id),
            layout.job_stderr_file(id),
        ] {
            let _ = fs::remove_file(path);
        }
    }
}

/// The id prefix of the engine runs (`pc harness engine`), whose clips hold the owner's microphone.
const ENGINE: &str = "engine-";

/// Deletes the clips of the engine run `id`, and says whether there were any. `kairo-harness`
/// deletes each once it is judged, but it can't once its job was stopped. All that is in their
/// folder goes, whatever its name. It tries until `until`, since a stopped program may hold a file
/// for a moment. Each file goes on its own first: one that is held then keeps no other.
fn delete_clips(layout: &Layout, id: &str, until: Instant) -> io::Result<bool> {
    let clips = format!(r"{}\{id}\clips", layout.logs_dir());
    loop {
        // Not through a link, which a junction is too.
        if fs::symlink_metadata(&clips).is_ok_and(|clips| clips.is_dir()) {
            for clip in fs::read_dir(&clips).into_iter().flatten().flatten() {
                let _ = fs::remove_file(clip.path());
            }
        }
        match fs::remove_dir_all(&clips) {
            Ok(()) => return Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) if Instant::now() >= until => return Err(error),
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// Deletes the clips that earlier engine runs left, because the PC went down or the owner signed
/// out before this process could.
fn delete_leftover_clips(layout: &Layout) {
    for run in fs::read_dir(layout.logs_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        let real = run.file_type().is_ok_and(|kind| kind.is_dir());
        let id = run.file_name().into_string().ok();
        let Some(id) = id.filter(|id| real && timed(id, ENGINE)) else {
            continue;
        };
        // Whatever holds one of them won't let go soon.
        let message = match delete_clips(layout, &id, Instant::now()) {
            Ok(false) => continue,
            Ok(true) => format!("deleted the clips that {id} had left"),
            Err(error) => format!("cannot delete the clips that {id} left: {error}"),
        };
        devlog::event(layout, "run", &message);
    }
}

/// One look at the PC. The job, once it runs, tells its own windows from other programs'.
type Eyes<'a> = &'a mut dyn FnMut(Option<&Job>) -> Look;

/// Looks for real. It opens no process: the programs' names come from a snapshot, and the job
/// object lists its own processes.
fn look(job: Option<&Job>) -> Look {
    let before = foreground_window().ok();
    let ours = job.map_or_else(|| Ok(Vec::new()), Job::process_ids);
    // Asked twice, because the job's own window may close, and its process end, before the list is
    // read: off the list, it would pass for another program's. Then this look gets no answer.
    let front = foreground_window().ok();
    let front = front.filter(|front| before.as_ref() == Some(front));
    Look {
        front: front.map(|window| match window {
            None => Front::Nothing,
            Some(window) => Front::Window {
                pid: window.pid,
                fullscreen: window.fullscreen,
            },
        }),
        running: platform::running_programs().ok(),
        ours: ours.ok().map(|mut ours| {
            ours.push(std::process::id());
            ours
        }),
    }
}

/// The committed list of games and the owner's own. Theirs may be missing, but not unreadable: they
/// count on it.
fn games(layout: &Layout) -> Result<Games, Failure> {
    let path = layout.own_games_file();
    let mut games = Games::known();
    let why = match fs::read(&path) {
        Ok(bytes) => match job::decode_text(&bytes) {
            Some(list) => {
                games.add_own(&list);
                return Ok(games);
            }
            None => "it is not UTF-8 or UTF-16 text".to_owned(),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(games),
        Err(error) => error.to_string(),
    };
    Err(Failure {
        reason: EndReason::Blind,
        message: format!("did not start the job: cannot read {path}: {why}"),
    })
}

/// Waits for a look that saw everything and found nothing in the way. An error if there is
/// something, or if no look saw everything for 2 seconds.
fn wait_until_clear(lookout: &mut Lookout, eyes: Eyes) -> Result<(), Failure> {
    let mut stop = Stop::Blind("both which window is in front and which programs run");
    for _ in 0..stops::BLIND_AFTER {
        match lookout.judge(&eyes(None)) {
            Verdict::Clear => return Ok(()),
            Verdict::Missed => thread::sleep(LOOK),
            Verdict::Stop(found) => {
                stop = found;
                break;
            }
        }
    }
    Err(Failure {
        reason: stop.reason(),
        message: format!("did not start the job: {stop}"),
    })
}

/// Runs a valid job to its end. Never fails: problems become the result's `reason`, with the
/// details in `<id>.err.log`.
fn execute(layout: &Layout, job: &JobFile, eyes: Eyes) -> JobResult {
    let started_utc = time::now_utc();
    let _ = fs::create_dir_all(layout.logs_dir());
    let _ = fs::remove_file(layout.job_result_file(&job.id));
    delete_leftover_clips(layout);
    for (prefix, keep) in PRUNED {
        if timed(&job.id, prefix) {
            prune_logs(layout, prefix, keep);
        }
    }
    let mut extras = Extras::default();
    let (reason, exit_code) = match supervise(layout, job, eyes, &mut extras) {
        Ok(outcome) => outcome,
        Err(failure) => {
            add_note(layout, &job.id, &failure.message);
            (failure.reason, None)
        }
    };
    // An engine that is stuck in a driver holds its clip for as long as it takes to end. `pc run`
    // waits 30 s past the job's limit, which is enough for this and all that came before.
    if timed(&job.id, ENGINE)
        && let Err(error) = delete_clips(layout, &job.id, Instant::now() + ENDS)
    {
        let message = format!("cannot delete the clips: {error}");
        add_note(layout, &job.id, &message);
        devlog::event(layout, "run", &format!("job {}: {message}", job.id));
    }
    let mut result = JobResult::new(&job.id, exit_code, reason, started_utc, time::now_utc());
    result.covers = extras.covers;
    result.leftovers_ended = extras.leftovers_ended;
    result
}

/// What a result says beside the reason and the exit code, however the job ended.
#[derive(Default)]
struct Extras {
    covers: Option<Covers>,
    leftovers_ended: Option<u32>,
}

struct Failure {
    reason: EndReason,
    message: String,
}

fn internal(message: String) -> Failure {
    Failure {
        reason: EndReason::InternalError,
        message,
    }
}

fn supervise(
    layout: &Layout,
    job: &JobFile,
    eyes: Eyes,
    extras: &mut Extras,
) -> Result<(EndReason, Option<u32>), Failure> {
    let stdout_file = layout.job_stdout_file(&job.id);
    let stderr_file = layout.job_stderr_file(&job.id);
    let stderr = File::create(&stderr_file)
        .map_err(|error| internal(format!("cannot create {stderr_file}: {error}")))?;
    let stdout = File::create(&stdout_file)
        .map_err(|error| internal(format!("cannot create {stdout_file}: {error}")))?;
    let Some((program, args)) = job.cmd.split_first() else {
        return Err(Failure {
            reason: EndReason::InvalidJob,
            message: "`cmd` is empty".to_owned(),
        });
    };
    let cwd = job.cwd.clone().unwrap_or_else(|| layout.root().to_owned());
    let console = match job.window {
        WindowMode::Hidden => CREATE_NO_WINDOW,
        WindowMode::Visible => CREATE_NEW_CONSOLE,
    };
    // Always a class: a process created without one inherits a below-normal parent's
    // (CreateProcess docs), and kairo-devrun may itself run below normal (a CI runner does).
    // The job's own children inherit the job's class either way.
    let priority = match job.priority {
        Priority::Normal => NORMAL_PRIORITY_CLASS,
        Priority::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
    };
    let mut lookout = if job.game_stops_off_owner_present {
        None
    } else {
        Some(Lookout::new(games(layout)?))
    };
    if let Some(lookout) = &mut lookout {
        wait_until_clear(lookout, eyes)?;
    }
    // Input counts from before the covers appear: the owner may touch the mouse to be rid of them.
    let input_at_start = platform::last_input_tick();
    let (stage, covered) = Stage::set(job).map_err(|why| Failure {
        reason: EndReason::CoverFailed,
        message: format!("did not start the job: cannot cover a display: {why}"),
    })?;
    extras.covers = covered;
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    let started = spawn::start_in_job(&mut command, (console | priority).0, Some(JOB_OBJECT));
    let Started {
        mut child,
        job: processes,
    } = started.map_err(|error| match error {
        StartError::Spawn(error) => Failure {
            reason: EndReason::SpawnFailed,
            message: format!("cannot start {program} in {cwd}: {error}"),
        },
        StartError::Job(message) => internal(message),
    })?;
    let deadline = Instant::now() + Duration::from_secs(job.max_seconds);
    let mut next_look = Instant::now();
    // The program's exit code, and when it ended.
    let mut ended: Option<(u32, Instant)> = None;
    loop {
        let mut stop = None;
        let mut why = None;
        if Instant::now() >= deadline {
            stop = Some(EndReason::Timeout);
        } else if job.abort_on_input
            && job::input_since(input_at_start, platform::last_input_tick())
        {
            stop = Some(EndReason::Input);
        } else if let Some(lookout) = &mut lookout
            && Instant::now() >= next_look
        {
            next_look = Instant::now() + LOOK;
            if let Verdict::Stop(found) = lookout.judge(&eyes(Some(&processes))) {
                stop = Some(found.reason());
                why = Some(found);
            }
        }
        // After the look, which takes a moment: a program that ended meanwhile wasn't stopped.
        if ended.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => ended = Some((exit_code(status), Instant::now())),
                Ok(None) => {}
                Err(error) => {
                    let _ = processes.terminate(ABORT_EXIT_CODE);
                    return Err(internal(format!("cannot check the program: {error}")));
                }
            }
        }
        if let Some((code, since)) = ended {
            let left = processes.active_processes().unwrap_or(0);
            if left == 0 {
                return Ok((EndReason::Exited, Some(code)));
            }
            // A stop only cuts the grace short.
            if stop.is_some() || since.elapsed() >= GRACE {
                let ids = processes.process_ids().unwrap_or_default();
                let _ = processes.terminate(ABORT_EXIT_CODE);
                drop(stage);
                wait_until_gone(&processes, &ids);
                extras.leftovers_ended = Some(left);
                return Ok((EndReason::Exited, Some(code)));
            }
        } else if let Some(reason) = stop {
            let _ = processes.terminate(ABORT_EXIT_CODE);
            // Before the wait: a program that is stuck in a driver can take long to end.
            drop(stage);
            if let Some(why) = why {
                add_note(layout, &job.id, &format!("stopped the job: {why}"));
            }
            let code = wait_for_end(&mut child, ENDS).unwrap_or_else(|| {
                let message = "the program is stopped but hasn't ended: it may be stuck in a \
                               driver, and then only a restart of the PC ends it";
                add_note(layout, &job.id, message);
                ABORT_EXIT_CODE
            });
            return Ok((reason, Some(code)));
        }
        thread::sleep(POLL);
    }
}

/// Waits until `child` has ended, but at most `limit`, and gives its exit code.
fn wait_for_end(child: &mut Child, limit: Duration) -> Option<u32> {
    let until = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(exit_code(status)),
            Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(10)),
            Ok(None) | Err(_) => return None,
        }
    }
}

/// Waits a moment until the job's ended processes, `ids`, are gone, so that they hold no file that
/// whoever reads the result needs next. The job stops counting a process a little before Windows has
/// taken it apart and off its list.
fn wait_until_gone(processes: &Job, ids: &[u32]) {
    let until = Instant::now() + GONE;
    let listed = || {
        platform::running_programs()
            .is_ok_and(|running| running.iter().any(|program| ids.contains(&program.pid)))
    };
    while (processes.active_processes().unwrap_or(0) > 0 || listed()) && Instant::now() < until {
        thread::sleep(Duration::from_millis(10));
    }
}

/// The exit code as Windows reports it: an unsigned 32-bit value.
fn exit_code(status: ExitStatus) -> u32 {
    status
        .code()
        .map_or(ABORT_EXIT_CODE, |code| code.cast_unsigned())
}

/// Reports a job that never started, in the files the caller is waiting for.
fn refuse(
    layout: &Layout,
    id: &str,
    reason: EndReason,
    message: &str,
    started_utc: String,
) -> ExitCode {
    devlog::event(layout, "run", &format!("job {id} not run: {message}"));
    let _ = fs::create_dir_all(layout.logs_dir());
    let _ = fs::remove_file(layout.job_stderr_file(id));
    add_note(layout, id, message);
    let result = JobResult::new(id, None, reason, started_utc, time::now_utc());
    finish(layout, &result)
}

/// Explains in `<id>.err.log`, after the program's own errors, why it could not run or was stopped.
fn add_note(layout: &Layout, id: &str, message: &str) {
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(layout.job_stderr_file(id));
    if let Ok(mut log) = log {
        let _ = log.write_all(format!("kairo-devrun: {message}\n").as_bytes());
    }
}

/// Writes the result; exit code 0 if it was written.
fn finish(layout: &Layout, result: &JobResult) -> ExitCode {
    match write_result(layout, result) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let message = format!("cannot write the result of job {}: {error}", result.id);
            devlog::event(layout, "run", &message);
            ExitCode::from(EXIT_FAILED)
        }
    }
}

/// Writes `<id>.result.json` through a temporary file and a rename, so it appears complete.
fn write_result(layout: &Layout, result: &JobResult) -> io::Result<()> {
    let path = layout.job_result_file(&result.id);
    let temporary = format!("{path}.tmp");
    let mut json = serde_json::to_vec_pretty(result).map_err(io::Error::other)?;
    json.push(b'\n');
    fs::create_dir_all(layout.logs_dir())?;
    fs::write(&temporary, &json)?;
    fs::rename(&temporary, &path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kairo_core::stops::Program;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};

    fn layout(tag: &str) -> Layout {
        let root = std::env::temp_dir().join(format!("kairo-devrun-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("logs")).unwrap();
        Layout::new(root.to_string_lossy().into_owned())
    }

    fn job(id: &str, cmd: &[&str], max_seconds: u64) -> JobFile {
        JobFile {
            id: id.to_owned(),
            cmd: cmd.iter().map(|part| (*part).to_owned()).collect(),
            cwd: None,
            max_seconds,
            abort_on_input: false,
            window: WindowMode::Hidden,
            priority: Priority::Normal,
            keep_screens_on: false,
            cover_displays: Vec::new(),
            game_stops_off_owner_present: false,
        }
    }

    /// Eyes that see everything and find nothing in the way, whatever this PC's desktop shows.
    fn clear(_: Option<&Job>) -> Look {
        Look {
            front: Some(Front::Nothing),
            running: Some(Vec::new()),
            ours: Some(Vec::new()),
        }
    }

    fn game(name: &str) -> Look {
        let program = Program {
            pid: 4_000_000,
            name: name.to_owned(),
        };
        Look {
            running: Some(vec![program]),
            ..clear(None)
        }
    }

    /// Another program's fullscreen window.
    fn fullscreen() -> Look {
        Look {
            front: Some(Front::Window {
                pid: 4_000_000,
                fullscreen: true,
            }),
            ..clear(None)
        }
    }

    fn blind() -> Look {
        Look {
            front: None,
            running: None,
            ours: None,
        }
    }

    fn errors(layout: &Layout, id: &str) -> String {
        fs::read_to_string(layout.job_stderr_file(id)).unwrap()
    }

    #[test]
    fn runs_a_job_and_captures_its_output() {
        let layout = layout("echo");
        let result = execute(
            &layout,
            &job("echo", &["cmd", "/c", "echo kairo-ok"], 60),
            &mut clear,
        );
        assert_eq!(result.reason, EndReason::Exited);
        assert_eq!(result.exit_code, Some(0));
        assert!(!result.aborted);
        let out = fs::read_to_string(layout.job_stdout_file("echo")).unwrap();
        assert!(out.contains("kairo-ok"), "{out}");
    }

    #[test]
    fn below_normal_priority_reaches_the_job_and_its_children() {
        // cmd starts PowerShell, a grandchild of kairo-devrun, which prints its own class.
        let print = "[Diagnostics.Process]::GetCurrentProcess().PriorityClass";
        for (priority, expected) in [
            (Priority::BelowNormal, "BelowNormal"),
            (Priority::Normal, "Normal"),
        ] {
            let layout = layout(expected);
            let mut low = job(
                "priority",
                &["cmd", "/c", "powershell", "-NoProfile", "-Command", print],
                60,
            );
            low.priority = priority;
            let result = execute(&layout, &low, &mut clear);
            assert_eq!(result.reason, EndReason::Exited);
            let out = fs::read_to_string(layout.job_stdout_file("priority")).unwrap();
            assert_eq!(out.trim(), expected, "{priority:?}");
        }
    }

    #[test]
    fn the_log_names_the_program_only() {
        let cmd = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        let cargo = cmd(&[r"C:\Users\someone\.cargo\bin\cargo.exe", "build"]);
        assert_eq!(program_name(&cargo), "cargo.exe");
        assert_eq!(program_name(&cmd(&["cmd", "/c", "echo"])), "cmd");
        assert_eq!(program_name(&[]), "");
    }

    #[test]
    fn prunes_all_but_the_newest_logs_of_each_timed_kind() {
        let layout = layout("prune");
        fs::write(layout.job_result_file("harness-displays"), "x").unwrap();
        for n in 0..14 {
            for path in [
                layout.job_result_file(&format!("build-2026110{}-0000{n:02}", n % 2)),
                layout.job_stdout_file(&format!("cli-20261101-0000{n:02}")),
                layout.job_result_file(&format!("harness-20261101-0000{n:02}")),
                layout.job_stderr_file(&format!("corpus-20261101-0000{n:02}")),
                layout.job_result_file(&format!("probe-20261101-0000{n:02}")),
                layout.job_result_file(&format!("sweep-20261101-0000{n:02}")),
                layout.job_stdout_file(&format!("compare-20261101-0000{n:02}")),
                layout.job_stderr_file(&format!("engine-20261101-0000{n:02}")),
                layout.job_stdout_file(&format!("hello{n}")),
            ] {
                fs::write(path, "x").unwrap();
            }
        }
        for (prefix, keep) in PRUNED {
            prune_logs(&layout, prefix, keep);
        }
        let mut left: Vec<String> = fs::read_dir(layout.logs_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        let builds = left.iter().filter(|n| n.starts_with("build-")).count();
        let clis: Vec<&String> = left.iter().filter(|n| n.starts_with("cli-")).collect();
        assert_eq!(builds, 10);
        assert_eq!(
            clis,
            [
                "cli-20261101-000011.out.log",
                "cli-20261101-000012.out.log",
                "cli-20261101-000013.out.log"
            ]
        );
        // Five harness runs are kept, five of each other kind but corpus runs too, and `pc harness
        // displays`'s job is never pruned.
        let harness = left
            .iter()
            .filter(|n| n.starts_with("harness-2026"))
            .count();
        assert_eq!(harness, 5);
        for kind in ["probe-", "sweep-", "compare-", "engine-"] {
            assert_eq!(left.iter().filter(|n| n.starts_with(kind)).count(), 5);
        }
        assert!(left.contains(&"harness-displays.result.json".to_owned()));
        // Two corpus runs, the newest.
        let corpora: Vec<&String> = left.iter().filter(|n| n.starts_with("corpus-")).collect();
        assert_eq!(
            corpora,
            [
                "corpus-20261101-000012.err.log",
                "corpus-20261101-000013.err.log"
            ]
        );
        // Other jobs' logs are never touched.
        assert_eq!(left.iter().filter(|n| n.starts_with("hello")).count(), 14);
        // The newest builds by id are the ones kept.
        assert!(left.contains(&"build-20261101-000013.result.json".to_owned()));
        assert!(!left.contains(&"build-20261100-000000.result.json".to_owned()));
    }

    #[test]
    fn reports_the_exit_code() {
        let layout = layout("exit7");
        let result = execute(
            &layout,
            &job("exit7", &["cmd", "/c", "exit 7"], 60),
            &mut clear,
        );
        assert_eq!(result.reason, EndReason::Exited);
        assert_eq!(result.exit_code, Some(7));
    }

    #[test]
    fn stops_the_whole_tree_at_the_time_limit() {
        let layout = layout("timeout");
        let begin = Instant::now();
        // cmd starts ping as a grandchild; the job object must stop both.
        let cmd = ["cmd", "/c", "ping", "-n", "30", "127.0.0.1"];
        let result = execute(&layout, &job("timeout", &cmd, 1), &mut clear);
        assert_eq!(result.reason, EndReason::Timeout);
        assert!(result.aborted);
        assert_eq!(result.exit_code, Some(ABORT_EXIT_CODE));
        assert!(
            begin.elapsed() < Duration::from_secs(15),
            "{:?}",
            begin.elapsed()
        );
    }

    /// Where the run `id` has its clips.
    fn clips_of(layout: &Layout, id: &str) -> PathBuf {
        Path::new(&layout.logs_dir()).join(id).join("clips")
    }

    /// What is in there, if it is there.
    fn clips(layout: &Layout, id: &str) -> Option<Vec<String>> {
        let clips = fs::read_dir(clips_of(layout, id)).ok()?;
        let name = |clip: io::Result<fs::DirEntry>| clip.unwrap().file_name().into_string();
        let mut names: Vec<String> = clips.map(|clip| name(clip).unwrap()).collect();
        names.sort();
        Some(names)
    }

    /// Opens a clip as FFmpeg and the C library open files: others may read and write it, but not
    /// delete it.
    fn hold(clip: &Path) -> io::Result<File> {
        OpenOptions::new().read(true).share_mode(3).open(clip)
    }

    #[test]
    fn an_engine_runs_clips_go_with_its_job() {
        let layout = layout("clips");
        for (id, seconds, reason, kept) in [
            // Stopped while ping, a grandchild, still writes the clip.
            ("engine-20261226-120000", 3, EndReason::Timeout, false),
            ("engine-20261226-120001", 60, EndReason::Exited, false),
            ("harness-20261226-120000", 60, EndReason::Exited, true),
        ] {
            let folder = clips_of(&layout, id);
            let clip = folder.join("clip.mp4");
            fs::create_dir_all(folder.parent().unwrap()).unwrap();
            fs::write(folder.with_file_name("harness.json"), "{}").unwrap();
            let pings = if seconds == 3 { 30 } else { 2 };
            let (dir, file) = (folder.display(), clip.display());
            let write = format!("md {dir} & ping -n {pings} 127.0.0.1 > {file}");
            let mut there = false;
            let result = execute(
                &layout,
                &job(id, &["cmd", "/c", &write], seconds),
                &mut |job| {
                    there |= clip.exists();
                    clear(job)
                },
            );
            assert_eq!(result.reason, reason, "{id}");
            assert!(there, "{id}: it wrote no clip");
            assert_eq!(folder.exists(), kept, "{id}");
            assert!(folder.with_file_name("harness.json").exists(), "{id}");
            assert_eq!(errors(&layout, id), "", "{id}");
        }
    }

    #[test]
    fn a_clip_that_something_still_holds_is_tried_again() {
        let layout = layout("held");
        let id = "engine-20261226-120002";
        let clip = clips_of(&layout, id).join("clip.mp4");
        fs::create_dir_all(clip.parent().unwrap()).unwrap();
        fs::write(&clip, "clip").unwrap();
        let held = hold(&clip).unwrap();
        // Longer than an ended program takes to go, as when it is stuck in a driver.
        let holder = thread::spawn(move || {
            thread::sleep(2 * GONE);
            drop(held);
        });
        execute(&layout, &job(id, &["cmd", "/c", "exit 0"], 60), &mut clear);
        assert_eq!(clips(&layout, id), None);
        assert_eq!(errors(&layout, id), "");
        holder.join().unwrap();
        assert!(!delete_clips(&layout, id, Instant::now()).unwrap());
    }

    #[test]
    fn a_clip_that_stays_held_keeps_no_other_and_is_said() {
        let layout = layout("stays");
        let id = "engine-20261226-120003";
        let folder = clips_of(&layout, id);
        let clip = folder.join("b.mp4");
        let three = "echo a>a.mp4& echo b>b.mp4& echo c>c.mp4& ping -n 4 127.0.0.1 >nul";
        let write = format!("md {0} & cd /d {0} && ({three})", folder.display());
        let mut held = None;
        let result = execute(&layout, &job(id, &["cmd", "/c", &write], 60), &mut |job| {
            if held.is_none() && folder.join("c.mp4").exists() {
                held = hold(&clip).ok();
            }
            clear(job)
        });
        assert!(held.is_some(), "nothing held it");
        assert_eq!(result.reason, EndReason::Exited);
        assert_eq!(clips(&layout, id).unwrap(), ["b.mp4"]);
        let errors = errors(&layout, id);
        let said = "kairo-devrun: cannot delete the clips: ";
        assert!(errors.starts_with(said), "{errors}");
        let log = fs::read_to_string(layout.devrun_log_file()).unwrap();
        assert!(log.contains(&format!("job {id}: cannot delete")), "{log}");
    }

    #[test]
    fn what_a_crash_left_goes_before_the_next_job_whichever_that_is() {
        let layout = layout("left-clips");
        let [gone, held, notes, other] = [
            "engine-20261226-120000",
            "engine-20261226-120001",
            "engine-notes",
            "harness-20261226-120000",
        ];
        for id in [gone, held, notes, other] {
            let folder = clips_of(&layout, id);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.with_file_name("harness.json"), "{}").unwrap();
            // The engine had kept one as damaged, and was still writing the last.
            for name in ["a (damaged).mp4", "b.mp4", ".kairo-12-7-c.mp4.tmp"] {
                fs::write(folder.join(name), "clip").unwrap();
            }
        }
        // One that a player has open.
        let open = hold(&clips_of(&layout, held).join("b.mp4")).unwrap();
        let next = |id: &str| {
            let result = execute(
                &layout,
                &job(id, &["cmd", "/c", "exit 0"], 60),
                &mut |job| {
                    // Before the program starts.
                    assert_eq!(clips(&layout, gone), None);
                    clear(job)
                },
            );
            assert_eq!(result.exit_code, Some(0));
            // It isn't this job's fault.
            assert_eq!(errors(&layout, id), "");
            fs::read_to_string(layout.devrun_log_file()).unwrap()
        };
        let log = next("hello");
        assert_eq!(clips(&layout, held).unwrap(), ["b.mp4"]);
        assert!(log.contains(&format!("deleted the clips that {gone} had left")));
        let stays = format!("cannot delete the clips that {held} left: ");
        assert!(log.contains(&stays), "{log}");
        drop(open);
        let log = next("cli-20261226-120000");
        assert_eq!(clips(&layout, held), None);
        assert!(log.contains(&format!("deleted the clips that {held} had left")));
        // The rest of a run stays, and whatever isn't one's.
        for id in [gone, held, notes, other] {
            let report = clips_of(&layout, id).with_file_name("harness.json");
            assert!(report.exists(), "{id}");
        }
        for id in [notes, other] {
            assert_eq!(clips(&layout, id).unwrap().len(), 3, "{id}");
        }
    }

    /// A folder that is a junction leads elsewhere, and what is there stays.
    #[test]
    fn nothing_is_deleted_beyond_a_junction() {
        let layout = layout("junction");
        let precious = Path::new(&layout.logs_dir()).join("precious");
        let kept = precious.join("clips").join("keep.mp4");
        fs::create_dir_all(kept.parent().unwrap()).unwrap();
        fs::write(&kept, "clip").unwrap();
        let junction = |at: &Path, to: &Path| {
            let cmd = Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(at)
                .arg(to)
                .output();
            assert!(cmd.unwrap().status.success());
        };
        // The clips' folder, a folder in it, and the run's own.
        let ids = ["engine-20261226-120000", "engine-20261226-120001"];
        let [first, second] = ids.map(|id| clips_of(&layout, id));
        fs::create_dir_all(first.parent().unwrap()).unwrap();
        junction(&first, &precious.join("clips"));
        fs::create_dir_all(&second).unwrap();
        junction(&second.join("link"), &precious.join("clips"));
        let run = Path::new(&layout.logs_dir()).join("engine-20261226-120002");
        junction(&run, &precious);
        delete_leftover_clips(&layout);
        assert!(kept.exists());
        assert!(!first.exists() && !second.exists());
    }

    #[test]
    fn reports_a_program_that_cannot_start() {
        let layout = layout("missing");
        let program = r"C:\kairo-test-does-not-exist\nothing.exe";
        let result = execute(&layout, &job("missing", &[program], 5), &mut clear);
        assert_eq!(result.reason, EndReason::SpawnFailed);
        assert_eq!(result.exit_code, None);
        assert!(!result.aborted);
        let note = errors(&layout, "missing");
        assert!(note.starts_with("kairo-devrun: cannot start"), "{note}");
    }

    /// Prints an error, then runs for 30 seconds.
    const LONG: [&str; 3] = [
        "cmd",
        "/c",
        "echo program-error 1>&2 & ping -n 30 127.0.0.1",
    ];

    #[test]
    fn what_comes_up_during_a_job_stops_it_within_2_seconds() {
        for (tag, seen, reason, words) in [
            (
                "game",
                game("cs2.exe"),
                EndReason::Game,
                "a game runs: cs2.exe",
            ),
            (
                "fullscreen",
                fullscreen(),
                EndReason::Fullscreen,
                "another program's fullscreen window is in front",
            ),
        ] {
            let layout = layout(tag);
            let (mut looks, mut came_up) = (0, None);
            let result = execute(&layout, &job(tag, &LONG, 60), &mut |job| {
                looks += i32::from(job.is_some());
                if looks < 3 {
                    return clear(job);
                }
                came_up.get_or_insert_with(Instant::now);
                seen.clone()
            });
            let took = came_up.unwrap().elapsed();
            assert!(took < Duration::from_secs(2), "{tag}: {took:?}");
            assert_eq!(result.reason, reason);
            assert_eq!(result.exit_code, Some(ABORT_EXIT_CODE));
            assert!(result.aborted);
            // The note comes after the program's own errors.
            let errors = errors(&layout, tag);
            let (program, note) = errors.split_once("kairo-devrun: ").unwrap();
            assert!(program.contains("program-error"), "{errors}");
            assert_eq!(note, format!("stopped the job: {words}\n"));
        }
    }

    #[test]
    fn a_job_does_not_start_while_something_is_in_the_way() {
        for (tag, seen, reason) in [
            ("no-game", game("cs2.exe"), EndReason::Game),
            ("no-fullscreen", fullscreen(), EndReason::Fullscreen),
            ("no-blind", blind(), EndReason::Blind),
        ] {
            let layout = layout(tag);
            fs::write(layout.job_stderr_file(tag), "an older run's errors\n").unwrap();
            let result = execute(
                &layout,
                &job(tag, &["cmd", "/c", "echo ran"], 60),
                &mut |job| {
                    assert!(job.is_none(), "the program started");
                    seen.clone()
                },
            );
            assert_eq!(result.reason, reason);
            assert_eq!(result.exit_code, None);
            assert!(result.aborted);
            assert_eq!(fs::read(layout.job_stdout_file(tag)).unwrap(), b"");
            let note = errors(&layout, tag);
            assert!(
                note.starts_with("kairo-devrun: did not start the job: "),
                "{note}"
            );
        }
    }

    #[test]
    fn a_missed_look_stops_nothing_but_a_blind_check_does() {
        // Before the start and during the job, every look but each fourth misses something.
        let layout = layout("missed");
        let mut looks = 0;
        let short = job("missed", &["cmd", "/c", "ping -n 4 127.0.0.1"], 60);
        let result = execute(&layout, &short, &mut |job| {
            looks += 1;
            if looks % 4 == 0 { clear(job) } else { blind() }
        });
        assert_eq!(result.reason, EndReason::Exited, "after {looks} looks");
        assert!(looks > 6, "{looks} looks prove nothing");
        // Blind from the first look of the running job on.
        let result = execute(&layout, &job("blind", &LONG, 60), &mut |job| match job {
            None => clear(job),
            Some(_) => blind(),
        });
        assert_eq!(result.reason, EndReason::Blind);
        assert!(result.aborted);
        // Two checks that miss a look in turn aren't blind, but no look sees everything: a new job
        // must not wait for one for ever.
        let mut looks = 0;
        let result = execute(&layout, &job("in-turn", &LONG, 60), &mut |job| {
            assert!(job.is_none(), "the program started");
            looks += 1;
            let mut look = clear(None);
            if looks % 2 == 0 {
                look.front = None;
            } else {
                look.running = None;
            }
            look
        });
        assert_eq!(result.reason, EndReason::Blind);
        assert_eq!(looks, stops::BLIND_AFTER);
    }

    #[test]
    fn the_jobs_own_fullscreen_window_stops_nothing() {
        let layout = layout("own");
        let mut looks = 0;
        let own = job("own", &["cmd", "/c", "ping -n 3 127.0.0.1"], 60);
        let result = execute(&layout, &own, &mut |job| {
            let Some(job) = job else {
                return clear(None);
            };
            looks += 1;
            // The job object's own answer, as the real look takes it.
            let ours = job.process_ids().unwrap();
            let Some(&pid) = ours.last() else {
                return clear(None);
            };
            Look {
                front: Some(Front::Window {
                    pid,
                    fullscreen: true,
                }),
                ours: Some(ours),
                ..clear(None)
            }
        });
        assert_eq!(result.reason, EndReason::Exited);
        assert!(looks > 2, "{looks} looks prove nothing");
    }

    /// A program that starts another one, which would run for 5 minutes, and ends with 7.
    const LEAVES_ONE: [&str; 3] = ["cmd", "/c", "start /b ping -n 300 127.0.0.1 >nul & exit 7"];

    #[test]
    fn a_job_does_not_wait_for_what_its_program_leaves_behind() {
        let layout = layout("left");
        let mut left = Vec::new();
        let began = Instant::now();
        let result = execute(&layout, &job("left", &LEAVES_ONE, 120), &mut |job| {
            if let Some(job) = job {
                let ours = job.process_ids().unwrap();
                left = platform::running_programs().unwrap();
                left.retain(|program| ours.contains(&program.pid));
            }
            clear(job)
        });
        let took = began.elapsed();
        eprintln!("the result came after {took:?}; left were {left:?}");
        assert_eq!(result.reason, EndReason::Exited);
        assert_eq!(result.exit_code, Some(7));
        assert!(!result.aborted);
        assert!(took >= GRACE, "{took:?}");
        assert!(took < GRACE + Duration::from_secs(5), "{took:?}");
        // The last look saw the program it started, and maybe the console that Windows gave them.
        let ping = |program: &Program| program.name.eq_ignore_ascii_case("ping.exe");
        assert_eq!(left.iter().filter(|program| ping(program)).count(), 1);
        assert_eq!(result.leftovers_ended, u32::try_from(left.len()).ok());
        // Now all of them are gone.
        let running = platform::running_programs().unwrap();
        assert!(!left.iter().any(|program| running.contains(program)));
    }

    #[test]
    fn a_helper_that_ends_within_the_grace_finishes_its_work() {
        let layout = layout("helper");
        let cmd = ["cmd", "/c", "start /b ping -n 4 127.0.0.1 & exit 0"];
        let began = Instant::now();
        let result = execute(&layout, &job("helper", &cmd, 120), &mut clear);
        assert!(began.elapsed() < GRACE, "{:?}", began.elapsed());
        assert_eq!(result.reason, EndReason::Exited);
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.leftovers_ended, None);
        // Four answers and the summary after them.
        let output = fs::read_to_string(layout.job_stdout_file("helper")).unwrap();
        assert!(output.matches("127.0.0.1").count() >= 6, "{output}");
    }

    #[test]
    fn a_stop_after_the_program_ended_only_cuts_the_grace_short() {
        let layout = layout("left-stops");
        // The time limit passes, or a game comes up.
        for (id, max_seconds) in [("limit", 2), ("game", 120)] {
            let mut ended = None;
            let result = execute(&layout, &job(id, &LEAVES_ONE, max_seconds), &mut |job| {
                let Some(processes) = job else {
                    return clear(job);
                };
                if ended.is_some() {
                    return if id == "game" {
                        game("cs2.exe")
                    } else {
                        clear(job)
                    };
                }
                // The first look lasts until the program, cmd, has ended, and a moment more, since
                // Windows takes it off the job's list first. On a busy PC that can take longer than
                // the limit, which then would rightly stop a program that still runs.
                let runs = |name: &str| {
                    let ours = processes.process_ids().unwrap();
                    let running = platform::running_programs().unwrap();
                    let mut ours = running.iter().filter(|p| ours.contains(&p.pid));
                    ours.any(|p| p.name.eq_ignore_ascii_case(name))
                };
                while runs("cmd.exe") || !runs("ping.exe") {
                    thread::sleep(Duration::from_millis(5));
                }
                ended = Some(Instant::now());
                thread::sleep(LOOK);
                clear(job)
            });
            // The grace begins after that look.
            let took = ended.unwrap().elapsed();
            assert!(took < GRACE, "{id}: {took:?}");
            assert_eq!(result.reason, EndReason::Exited, "{id}");
            assert_eq!(result.exit_code, Some(7), "{id}");
            assert!(!result.aborted, "{id}");
            assert!(result.leftovers_ended.is_some(), "{id}");
            // The job wasn't stopped, so nothing says that it was.
            assert_eq!(errors(&layout, id), "");
        }
    }

    /// No test can get a program stuck in a driver, so this one just isn't stopped.
    #[test]
    fn a_program_that_does_not_end_holds_no_result_up() {
        let mut child = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let limit = Duration::from_millis(300);
        let began = Instant::now();
        let running = wait_for_end(&mut child, limit);
        let took = began.elapsed();
        child.kill().unwrap();
        assert_eq!(running, None);
        assert!(took >= limit && took < limit * 10, "{took:?}");
        // Once it ends there is no need to wait any longer.
        let began = Instant::now();
        assert!(wait_for_end(&mut child, 100 * limit).is_some());
        assert!(began.elapsed() < 10 * limit, "{:?}", began.elapsed());
    }

    #[test]
    fn a_program_that_ends_during_a_look_was_not_stopped() {
        let layout = layout("ends-in-look");
        let quick = job("quick", &["cmd", "/c", "exit 5"], 60);
        // The look lasts until the program has ended, and then finds a game.
        let result = execute(&layout, &quick, &mut |job| {
            let Some(processes) = job else {
                return clear(job);
            };
            while processes.active_processes().unwrap() > 0 {
                thread::sleep(Duration::from_millis(5));
            }
            game("cs2.exe")
        });
        assert_eq!(result.reason, EndReason::Exited);
        assert_eq!(result.exit_code, Some(5));
        assert_eq!(result.leftovers_ended, None);
        assert_eq!(errors(&layout, "quick"), "");
    }

    #[test]
    fn a_test_that_needs_a_game_turns_the_looks_off() {
        let layout = layout("off");
        let mut off = job("off", &["cmd", "/c", "echo ran"], 60);
        off.game_stops_off_owner_present = true;
        let result = execute(&layout, &off, &mut |_| panic!("it looked"));
        assert_eq!(result.reason, EndReason::Exited);
    }

    #[test]
    fn the_owners_list_counts_and_a_broken_one_starts_nothing() {
        let layout = layout("list");
        fs::create_dir_all(layout.state_dir()).unwrap();
        // As Notepad may save it: UTF-16 with a byte-order mark.
        let mut list = vec![0xFF, 0xFE];
        list.extend("my game.exe\r\n".encode_utf16().flat_map(u16::to_le_bytes));
        fs::write(layout.own_games_file(), list).unwrap();
        let echo = job("list", &["cmd", "/c", "echo ran"], 60);
        let result = execute(&layout, &echo, &mut |_| game("My Game.exe"));
        assert_eq!(result.reason, EndReason::Game);
        let note = errors(&layout, "list");
        assert!(note.contains("a game on the owner's own list"), "{note}");
        assert!(!note.to_lowercase().contains("my game"), "{note}");
        // The committed list counts beside it, and other programs don't.
        let result = execute(&layout, &echo, &mut |_| game("cs2.exe"));
        assert_eq!(result.reason, EndReason::Game);
        let result = execute(&layout, &echo, &mut |_| game("explorer.exe"));
        assert_eq!(result.reason, EndReason::Exited);

        fs::write(layout.own_games_file(), [0xC3, 0x28]).unwrap();
        let result = execute(&layout, &echo, &mut |_| panic!("it looked"));
        assert_eq!(result.reason, EndReason::Blind);
        assert!(errors(&layout, "list").contains("games.txt"));
    }

    #[test]
    fn a_display_that_is_not_active_is_only_counted() {
        let layout = layout("inactive");
        let mut covered = job("inactive", &["cmd", "/c", "echo ran"], 60);
        covered.abort_on_input = true;
        covered.cover_displays = vec![r"\\?\DISPLAY#NOSUCH#1".to_owned()];
        let result = execute(&layout, &covered, &mut clear);
        assert_eq!(
            result.reason,
            EndReason::Exited,
            "{}",
            errors(&layout, "inactive")
        );
        let expected = Covers {
            shown: 0,
            inactive: 1,
        };
        assert_eq!(result.covers, Some(expected));
    }

    #[test]
    fn a_real_look_sees_this_program() {
        let look = look(None);
        let running = look.running.unwrap();
        let own = std::process::id();
        assert!(running.iter().any(|program| program.pid == own));
        assert_eq!(look.ours, Some(vec![own]));
    }

    #[test]
    fn writes_the_result_file_atomically() {
        let layout = layout("result");
        let result = JobResult::new(
            "result",
            Some(0),
            EndReason::Exited,
            time::now_utc(),
            time::now_utc(),
        );
        write_result(&layout, &result).unwrap();
        let text = fs::read_to_string(layout.job_result_file("result")).unwrap();
        let parsed: JobResult = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, result);
        assert!(
            !std::path::Path::new(&format!("{}.tmp", layout.job_result_file("result"))).exists()
        );
    }
}
