// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-engine.exe` itself: the order of its start, and what the [`Follower`] needs of Windows.
//! `shell` has the order of its end.

#![cfg(windows)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;
use std::time::Duration;

use kairo_audio::Event as Heard;
use kairo_audio::capture::{Running, start as listen};
use kairo_capture::capture::{self, Source, request_borderless};
use kairo_capture::interval::rule_hns;
use kairo_capture::report::Ended;
use kairo_core::time;
use kairo_core::timeline::{FrameRate, HNS_PER_SECOND};
use kairo_encode::settings::VideoSettings;
use kairo_gpu::Gpu;
use kairo_pipe::Server;
use kairo_rpc::EngineInfo;
use kairo_window::platform::{now_hns, opt_out_of_power_throttling};

use super::follow::{Follower, Outside, Refused, Sounds, Started};
use super::one::Recorder;
use super::rules::picture_size;
use super::{Tell, say, takes_files};
use crate::cli::{self, Device, RecordConfig};
use crate::log::{self, Event, Log};
use crate::parts::{OpenPictures, Pictures, Settings, Sources};
use crate::pipeline::News;
use crate::platform::OnlyEngine;
use crate::service::{Clients, Control};
use crate::shell::Shell;
use crate::target::{self, Chooser, Found};

/// Pictures a second (docs/PLAN.md §2.2, "Recommended").
const RATE: FrameRate = FrameRate::Fps60;
/// The picture's bits a second on average and at most, for every size (docs/PLAN.md §2.2).
const BIT_RATE: u32 = 25_000_000;
const PEAK: u32 = 40_000_000;
/// How long Windows may take to say whether captures need its yellow border. Then they have it.
const CONSENT_LIMIT: Duration = Duration::from_secs(5);
/// How many events a source of sound may be ahead of the mixer: 2.5 seconds, where `Sound::start`
/// asks for more than one.
const EVENTS: usize = 250;
/// How often a monitor is looked for that has gone.
const MONITOR_EVERY_HNS: i64 = 2 * HNS_PER_SECOND;
/// How long the log may take when the program can't start.
const FLUSH_LIMIT: Duration = Duration::from_secs(1);

/// Records until it is told to stop, and gives the exit code.
pub fn run(config: &RecordConfig) -> u8 {
    let log = Log::open(&log::folder());
    start(config, &log).unwrap_or_else(|refused| {
        say(refused.why());
        let code = refused.code();
        log.write(Event::NotStarted { code });
        log.flush(FLUSH_LIMIT);
        code
    })
}

fn start(config: &RecordConfig, log: &Log) -> Result<u8, Refused> {
    // Before anything of FFmpeg's.
    kairo_encode::mux::quiet();
    let address = kairo_pipe::address();
    let address = address.map_err(|e| Refused::Other(format!("the pipe's name: {}", e.kind())))?;
    // Before everything that ends before it.
    let _only = OnlyEngine::take(&address, log).map_err(Refused::Other)?;
    look_at_folder(config.setup.out.clone(), log.clone());
    kairo_display::make_dpi_aware();
    opt_out_of_power_throttling();
    let shell = Shell::new().map_err(Refused::Other)?;
    let (tell, news) = mpsc::channel();
    let follower = Arc::new(follow(config, log, tell)?);
    let control = Control::new(Arc::clone(&follower) as _, log.clone());
    let code = shell.run(&control, news, pipe(&address, &control, log));
    Ok(follower.exit_code().unwrap_or(code))
}

/// The pipe for the app and `kairo-cli`, or none and a word about why. The engine then ends
/// (`Shell::run`). The pipe's name isn't said, since it has the user's ID.
fn pipe(address: &str, control: &Arc<Control>, log: &Log) -> Option<Box<dyn Clients>> {
    let info = EngineInfo {
        name: "kairo-engine".to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        pid: std::process::id(),
        started_at: time::now_utc(),
    };
    match Server::start(address, info, Arc::clone(control) as _) {
        Ok(server) => Some(Box::new(server)),
        Err(e) => {
            let error = e.raw_os_error();
            let why = match error {
                // ERROR_ACCESS_DENIED, or ERROR_PIPE_BUSY if it has as many places as ours.
                Some(5 | 231) => "another program has it".to_owned(),
                Some(error) => format!("Windows' error {error}"),
                None => e.kind().to_string(),
            };
            say(&format!("the engine's pipe can't be made: {why}"));
            log.write(Event::NoPipe { error });
            None
        }
    }
}

/// Says so if clips can't be written to `folder`, on a thread of its own: a disk can take seconds to
/// wake up. The recording begins all the same, since that can change until somebody saves a clip.
/// Each save that fails says why.
fn look_at_folder(folder: PathBuf, log: Log) {
    let look = move || {
        if let Err(e) = takes_files(&folder) {
            say(&format!(
                "the folder for the clips can't be used: {}",
                e.kind()
            ));
            let error = e.raw_os_error();
            log.write(Event::NoFolder { error });
        }
    };
    // Without a thread nobody hears of it now, but of each save.
    let _ = thread::Builder::new().name("folder".to_owned()).spawn(look);
}

fn follow(config: &RecordConfig, log: &Log, tell: mpsc::Sender<News>) -> Result<Follower, Refused> {
    let first = match &config.target {
        cli::Target::Window(window) => Some(Target::Window(*window)),
        cli::Target::Monitor(path) => Some(Target::Monitor(path.clone())),
        cli::Target::Front => None,
    };
    let windows = Windows {
        config: config.clone(),
        log: log.clone(),
        chooser: Chooser::default(),
        next_look_hns: 0,
    };
    let tell = move |news| {
        let _ = tell.send(news);
    };
    Follower::start(windows, first, config.keep_seconds, now_hns, Arc::new(tell))
}

/// A window or a monitor, which is looked up anew each time: its display can change.
#[derive(Clone)]
enum Target {
    Window(isize),
    Monitor(String),
}

impl Target {
    fn find(&self) -> Result<Found, Ended> {
        match self {
            Target::Window(window) => target::window(*window),
            Target::Monitor(path) => target::monitor(path),
        }
    }

    /// Its pictures, from the moment they are opened.
    fn pictures(self) -> OpenPictures {
        Box::new(move |gpu| {
            let mut source = open(gpu, &self.find()?)?;
            source.start()?;
            Ok(Box::new(source) as Box<dyn Pictures>)
        })
    }

    /// See [`crate::parts::ReadLevels`].
    fn levels(&self) -> Option<(f64, f64)> {
        let hdr = self.find().ok()?.display.hdr;
        hdr.active
            .then_some((hdr.sdr_white_nits, hdr.max_luminance_nits))
    }

    /// The graphics card that its monitor is on, or Windows' software one.
    fn gpu(&self, device: Device) -> Result<Gpu, String> {
        match device {
            Device::Monitor => {
                let found = self.find().map_err(|ended| words(&ended))?;
                Gpu::on_adapter(found.display.adapter_luid)
            }
            Device::Software => Gpu::software(),
        }
    }
}

/// A capture that hasn't started.
fn open(gpu: &Gpu, found: &Found) -> Result<Source, Ended> {
    let settings = capture::Settings {
        target: found.target,
        interval_hns: Some(rule_hns(found.display.refresh.millihertz(), RATE)),
        // A game draws its own (docs/PLAN.md §2.2).
        cursor: found.target == capture::Target::Monitor,
    };
    Source::open(gpu, &found.display, &settings)
}

fn words(ended: &Ended) -> String {
    match ended {
        Ended::Closed => "the window or monitor isn't there".to_owned(),
        Ended::DeviceLost(why) | Ended::Failed(why) => why.clone(),
    }
}

/// What the follower needs of Windows.
struct Windows {
    config: RecordConfig,
    log: Log,
    /// For `--front`.
    chooser: Chooser,
    /// When a monitor is looked for again.
    next_look_hns: i64,
}

impl Windows {
    /// Whether it is time to look for a monitor.
    fn looks(&mut self, now_hns: i64) -> bool {
        let looks = now_hns >= self.next_look_hns;
        if looks {
            self.next_look_hns = now_hns + MONITOR_EVERY_HNS;
        }
        looks
    }
}

impl Outside for Windows {
    type Target = Target;

    fn look(&mut self, now_hns: i64, busy: bool) -> Option<Target> {
        match &self.config.target {
            cli::Target::Front => {
                let chosen = self.chooser.look(now_hns, target::fullscreen())?;
                Some(Target::Window(chosen.window))
            }
            cli::Target::Monitor(path) => {
                let monitor = Target::Monitor(path.clone());
                (!busy && self.looks(now_hns) && monitor.find().is_ok()).then_some(monitor)
            }
            // Once it has closed, there won't be another one with its handle.
            cli::Target::Window(_) => None,
        }
    }

    fn rest(&mut self) {
        self.chooser.look(0, None);
    }

    fn over(&mut self) {
        self.chooser.ended();
    }

    fn is_there(&mut self, target: &Target) -> bool {
        match target {
            Target::Window(window) => target::is_window(*window),
            Target::Monitor(_) => {
                !self.looks(now_hns()) || !matches!(target.find(), Err(Ended::Closed))
            }
        }
    }

    fn start(&mut self, target: &Target, tell: Tell) -> Result<Started, Refused> {
        let found = target.find();
        let found = found.map_err(|ended| Refused::Gone(words(&ended)))?;
        let setup = &self.config.setup;
        let device = setup.device;
        let gpu = target.gpu(device).map_err(Refused::Device)?;
        // Before the first capture. Windows is asked only once, and a capture works without it too.
        let borderless = request_borderless(CONSENT_LIMIT) == "allowed";
        if !borderless && let Target::Window(_) = target {
            say(
                "Windows draws its yellow border around the window. Its settings can allow a \
                 capture without it: Privacy & security, Screenshot borders",
            );
            self.log.write(Event::Border);
        }
        let shape = open(&gpu, &found).map(|source| source.shape());
        let shape = shape.map_err(|ended| match ended {
            Ended::Closed => Refused::Gone(words(&ended)),
            _ => Refused::Device(words(&ended)),
        })?;
        let monitor = &found.display.rect;
        let size = picture_size(
            (shape.width, shape.height),
            (monitor.width(), monitor.height()),
        );
        let (new, pictures, levels) = (target.clone(), target.clone(), target.clone());
        let settings = Settings {
            gpu,
            new_gpu: Box::new(move || new.gpu(device)),
            video: VideoSettings {
                encoder: setup.encoder,
                frames: setup.frames,
                size,
                rate: RATE,
                bit_rate: BIT_RATE,
                peak: PEAK,
            },
            keep_seconds: self.config.keep_seconds,
            folder: setup.out.clone(),
            log: self.log.clone(),
        };
        let (game, from_game) = Ear::new(found.pid.map(|pid| kairo_audio::Source::Game { pid }));
        let (mic, from_mic) = Ear::new(Some(kairo_audio::Source::Microphone));
        let sources = Sources {
            pictures: Box::new(move || pictures.clone().pictures()),
            levels: Box::new(move || levels.levels()),
            game: from_game,
            mic: from_mic,
        };
        let recorder = Recorder::start(settings, sources, move |news| tell(news));
        let recorder = recorder.map_err(Refused::Other)?;
        let mut ears = Ears(game.into_iter().chain(mic).collect());
        ears.open();
        Ok(Started {
            recording: Arc::new(recorder),
            sounds: Box::new(ears),
        })
    }
}

/// The sources of sound of one recording.
struct Ears(Vec<Ear>);

impl Sounds for Ears {
    fn open(&mut self) {
        self.0.iter_mut().for_each(Ear::open);
    }

    fn close(&mut self) {
        self.0.iter_mut().for_each(Ear::close);
    }
}

/// The game's sound or the microphone.
struct Ear {
    source: kairo_audio::Source,
    to: SyncSender<Heard>,
    running: Option<Running>,
}

impl Ear {
    /// One that is still closed, and what will come from it. Without a source nothing ever will,
    /// and the recorder sees that.
    fn new(source: Option<kairo_audio::Source>) -> (Option<Ear>, Receiver<Heard>) {
        let (to, from) = mpsc::sync_channel(EVENTS);
        let ear = source.map(|source| Ear {
            source,
            to,
            running: None,
        });
        (ear, from)
    }

    fn open(&mut self) {
        match listen(self.source, self.to.clone()) {
            Ok(running) => self.running = Some(running),
            Err(why) => self.closed(why),
        }
    }

    fn close(&mut self) {
        // Its thread ends with this, so nothing comes after the word that it is closed.
        self.running = None;
        self.closed("recording is on hold".to_owned());
    }

    fn closed(&self, why: String) {
        // If there is no room, the recorder is behind, and leaves out what is on hold by itself.
        let _ = self.to.try_send(Heard::Closed { why });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GitHub's machine has no microphone. A closed source says so, whatever it has said before, and
    /// can be opened again.
    #[test]
    fn a_source_that_is_closed_says_so_and_then_nothing_more() {
        if std::env::var_os("KAIRO_CI_DESKTOP").is_none() {
            eprintln!("skipped: KAIRO_CI_DESKTOP isn't set, and a microphone would be opened");
            return;
        }
        let (ear, from) = Ear::new(Some(kairo_audio::Source::Microphone));
        let mut ears = Ears(ear.into_iter().collect());
        for _ in 0..2 {
            ears.open();
            let first = from.recv_timeout(Duration::from_secs(10)).unwrap();
            ears.close();
            let last = from.try_iter().last();
            let why = "recording is on hold".to_owned();
            assert_eq!(last, Some(Heard::Closed { why }), "after {first:?}");
            thread::sleep(Duration::from_millis(500));
            assert!(from.try_recv().is_err());
        }
    }

    #[test]
    fn a_monitor_has_no_sound_of_its_own() {
        let (ear, from) = Ear::new(None);
        assert!(ear.is_none());
        assert_eq!(from.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }
}
