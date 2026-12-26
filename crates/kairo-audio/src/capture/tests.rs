// SPDX-License-Identifier: GPL-3.0-or-later
//! Real recordings on CI's runner (`KAIRO_CI_DESKTOP`, set by Windows CI's test step). It has no
//! sound device and no microphone, but Windows records what a process plays all the same: here the
//! test's own, which plays nothing. Without the variable they are skipped, so that a plain
//! `cargo test` never opens the owner's microphone.

use std::sync::atomic::AtomicU32;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel, sync_channel};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_INVALIDARG, FILETIME};
use windows::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};

use super::*;
use crate::outbox::Outbox;

/// How long a test waits for something that has to come.
const LIMIT: Duration = Duration::from_secs(10);
/// How long one test may take.
const TEST_LIMIT: Duration = Duration::from_secs(60);

/// CI's runner, for one test at a time. A test that hangs ends the program.
fn runner() -> Option<(MutexGuard<'static, ()>, Sender<()>)> {
    static ALONE: Mutex<()> = Mutex::new(());
    if std::env::var_os("KAIRO_CI_DESKTOP").is_none() {
        eprintln!("skipped: KAIRO_CI_DESKTOP isn't set");
        return None;
    }
    let alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let (running, done) = channel();
    thread::spawn(move || {
        if done.recv_timeout(TEST_LIMIT) == Err(RecvTimeoutError::Timeout) {
            eprintln!("a sound test hangs");
            std::process::exit(101);
        }
    });
    Some((alone, running))
}

fn this_process() -> Source {
    Source::Game {
        pid: std::process::id(),
    }
}

/// Records this process as `start` does, with made-up news and another time to its refresh.
fn start_with(to: SyncSender<Event>, news: &Arc<AtomicBool>, refresh_hns: i64) -> Running {
    let news = Arc::clone(news);
    let work = move |line: &Line| record(this_process(), line, &news, refresh_hns);
    keeper::start(to, LOOK, work).unwrap()
}

/// What a row of packets said.
#[derive(Default)]
struct Row {
    first_hns: i64,
    end_hns: i64,
    frames: u32,
    gaps: u32,
    lost_frames: u32,
}

/// Waits for `Open` and takes the next `packets` packets, with a `pause` before each. All are
/// silent, and each starts where the one before it and what was dropped in between end, or says
/// that something is missing.
fn record_silence(from: &Receiver<Event>, packets: usize, pause: Duration) -> Row {
    let opened = from.recv_timeout(LIMIT).unwrap();
    assert_eq!(opened, Event::Open { channels: 2 });
    let mut row = Row::default();
    let hns = |frames: u32| i64::from(frames) * 10_000_000 / 48_000;
    for n in 0..packets {
        // Even a pause of nothing would give the rest of this thread's turn away.
        if !pause.is_zero() {
            thread::sleep(pause);
        }
        let Event::Packet {
            ts_hns,
            data,
            discontinuity,
            timestamp_error,
            lost_frames,
        } = from.recv_timeout(LIMIT).unwrap()
        else {
            panic!("no packet");
        };
        assert!(!timestamp_error);
        assert!(data.iter().all(|s| *s == 0.0), "nobody played anything");
        let frames = data.len() as u32 / 2;
        if n == 0 {
            assert!(!discontinuity || lost_frames > 0, "nothing is before it");
            row.first_hns = ts_hns;
        } else if !discontinuity {
            let off = ts_hns - row.end_hns - hns(lost_frames);
            assert!(off.abs() <= hns(frames) / 2, "packet {n} is {off} off");
        }
        row.frames += frames;
        row.gaps += u32::from(discontinuity);
        row.lost_frames += lost_frames;
        row.end_hns = ts_hns + hns(frames);
    }
    row
}

#[test]
fn what_a_process_plays_comes_as_packets_with_times() {
    let Some(_runner) = runner() else { return };
    let (to, from) = sync_channel(100);
    let before = now_hns();
    let _running = start(this_process(), to).unwrap();
    let row = record_silence(&from, 200, Duration::ZERO);
    let ms = |hns: i64| hns / 10_000;
    let (length, age) = (ms(row.end_hns - row.first_hns), ms(now_hns() - row.end_hns));
    eprintln!("200 packets: {length} ms, {} gaps, {age} ms old", row.gaps);
    let sound = i64::from(row.frames + row.lost_frames) / 48;
    assert!(
        row.gaps > 0 || (sound - length).abs() < 10,
        "{sound} ms at 48 kHz"
    );
    assert!(
        row.gaps <= 20,
        "a slow machine loses a little, not that much"
    );
    // The times are on the picture's clock.
    assert!(ms(row.first_hns - before) > -50 && (0..1_000).contains(&age));
}

#[test]
fn a_receiver_that_is_slow_learns_how_much_it_missed() {
    let Some(_runner) = runner() else { return };
    let (to, from) = sync_channel(1);
    let _running = start(this_process(), to).unwrap();
    // Room for one packet, and about five come in each pause. On a busy machine three at once.
    let row = record_silence(&from, 20, Duration::from_millis(50));
    eprintln!("{} frames were dropped, {} gaps", row.lost_frames, row.gaps);
    assert!(row.lost_frames > 0);
}

#[test]
fn a_recording_is_opened_anew_and_goes_on_with_a_flag() {
    let Some(_runner) = runner() else { return };
    let (to, from) = sync_channel(1_000);
    let _running = start_with(to, &Arc::default(), 3_000_000);
    // 3 s with one every 0.3 s. No `Closed` comes, or this would end here.
    let row = record_silence(&from, 300, Duration::ZERO);
    let lost_hns = row.end_hns - row.first_hns - i64::from(row.frames) * 10_000_000 / 48_000;
    let each = lost_hns as f64 / 10_000.0 / f64::from(row.gaps.max(1));
    eprintln!("{} gaps, {each:.1} ms each", row.gaps);
    assert!((6..=20).contains(&row.gaps));
}

#[test]
fn news_about_the_devices_ends_a_recording_and_another_one_starts() {
    let Some(_runner) = runner() else { return };
    let (to, from) = sync_channel(1_000);
    let news = Arc::default();
    let _running = start_with(to, &news, REFRESH_HNS);
    record_silence(&from, 5, Duration::ZERO);
    news.store(true, Ordering::Relaxed);
    let end = Instant::now() + LIMIT;
    let why = loop {
        match from.recv_timeout(LIMIT).unwrap() {
            Event::Closed { why } => break why,
            _ => assert!(Instant::now() < end, "nobody looks at the news"),
        }
    };
    assert_eq!(why, "Windows has no sound output any more");
    record_silence(&from, 5, Duration::ZERO);
}

#[test]
fn recording_takes_next_to_no_processor_time() {
    let Some(_runner) = runner() else { return };
    let (to, from) = sync_channel(1_000);
    let (spent, took) = channel();
    let work = move |line: &Line| {
        let end = record(this_process(), line, &Arc::default(), REFRESH_HNS);
        let mut times = [FILETIME::default(); 4];
        let [made, ended, kernel, user] = &mut times;
        // SAFETY: Windows writes the four times of this thread into ours.
        unsafe { GetThreadTimes(GetCurrentThread(), made, ended, kernel, user) }.unwrap();
        let hns = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
        spent.send(hns(times[2]) + hns(times[3])).unwrap();
        end
    };
    let running = keeper::start(to, LOOK, work).unwrap();
    record_silence(&from, 200, Duration::ZERO);
    drop(running);
    let took = Duration::from_nanos(took.recv_timeout(LIMIT).unwrap() * 100);
    eprintln!("{took:?} of processor time for 2 s of sound");
    // One that never waits takes all of the 2 s.
    assert!(took < Duration::from_millis(500));
}

#[test]
fn what_windows_says_about_a_packet_is_passed_on() {
    let bytes = [0.5_f32, -0.5].map(f32::to_le_bytes).concat();
    let said = |flags| {
        let packet = packet(&bytes, 1, &BufferInfo::new(flags, 0, 70));
        assert_eq!((packet.ts_hns, packet.frames), (70, 1));
        assert!(now_hns() - packet.read_hns < 10_000_000);
        (packet.data, packet.discontinuity, packet.timestamp_error)
    };
    let sound = vec![0.5, -0.5];
    // Microsoft's `_AUDCLNT_BUFFERFLAGS`: a gap, silence, a wrong time.
    assert_eq!(said(0), (sound.clone(), false, false));
    assert_eq!(said(1), (sound.clone(), true, false));
    assert_eq!(said(2), (vec![0.0, 0.0], false, false));
    assert_eq!(said(4), (sound, false, true));
}

#[test]
fn a_recording_is_opened_anew_after_ten_minutes_in_a_quiet_moment_or_a_minute_later() {
    /// When it is due, in seconds, if what is recorded from second `quiet` on is quiet.
    fn due(quiet: i64) -> Option<f64> {
        let mut age = Age::default();
        // Read every 10 ms. Its times are Windows', and wrong.
        (0..70_000).find_map(|n| {
            let sample = if n < quiet * 100 { -0.004 } else { 0.003 };
            let packet = Packet {
                ts_hns: 0,
                read_hns: 90_000_000 + n * 100_000,
                frames: 1,
                data: vec![0.0, sample],
                discontinuity: false,
                timestamp_error: false,
            };
            age.is_due(&packet, REFRESH_HNS).then_some(n as f64 / 100.0)
        })
    }
    assert_eq!([0, 599].map(due), [Some(600.0); 2]);
    assert_eq!(due(600), Some(600.49));
    assert_eq!(due(620), Some(620.49));
    assert_eq!(due(1_000), Some(660.0));
}

#[test]
fn a_bluetooth_headset_is_known_by_the_device_behind_the_microphone() {
    // As a Windows 11 PC names one in its own log (`setupact.log`, 2023).
    let sound = "{6994ad04-93ef-11d0-a3cc-00a0c9223196}";
    let headset = format!(r"{{2}}.\\?\bthhfenum#bthhfpaudio#b&f385328&0&97#{sound}\wave");
    let usb = format!(r"{{2}}.\\?\usb#vid_046d&pid_09a6&mi_02#6&318d810e&1&0002#{sound}\global");
    assert!(is_hands_free(&headset) && is_hands_free(&headset.to_uppercase()));
    assert!(!is_hands_free(&usb));
}

#[test]
fn without_a_microphone_it_says_so_once_and_goes_on_trying() {
    let Some(_runner) = runner() else { return };
    let tries = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&tries);
    let (to, from) = sync_channel(10);
    let running = keeper::start(to, LOOK, move |line| {
        counted.fetch_add(1, Ordering::Relaxed);
        record(Source::Microphone, line, &Arc::default(), REFRESH_HNS)
    });
    let running = running.unwrap();
    let why = "there is no microphone".to_owned();
    assert_eq!(from.recv_timeout(LIMIT).unwrap(), Event::Closed { why });
    // The next tries come after 0.25 and 1 s.
    let more = from.recv_timeout(Duration::from_millis(2_500));
    assert_eq!(more, Err(RecvTimeoutError::Timeout));
    assert!(tries.load(Ordering::Relaxed) > 1);
    drop(running);
    assert_eq!(from.try_recv(), Err(TryRecvError::Disconnected));
}

#[test]
fn it_stops_within_a_second_with_everything_closed() {
    let Some(_runner) = runner() else { return };
    for source in [this_process(), Source::Microphone] {
        for ms in [0, 5, 20, 400] {
            let (to, from) = sync_channel(1_000);
            let running = start(source, to).unwrap();
            thread::sleep(Duration::from_millis(ms));
            let before = Instant::now();
            drop(running);
            let took = before.elapsed();
            eprintln!("{source:?}, after {ms} ms: stopped in {took:?}");
            assert!(took < Duration::from_secs(1));
            while from.try_recv().is_ok() {}
            assert_eq!(from.try_recv(), Err(TryRecvError::Disconnected));
        }
    }
}

#[test]
fn a_process_id_that_windows_refuses_is_a_loss_like_any_other() {
    let Some(_runner) = runner() else { return };
    let (to, from) = sync_channel(10);
    let _running = start(Source::Game { pid: 0 }, to).unwrap();
    let why = format!("opening it failed: Windows' error 0x{:08X}", E_INVALIDARG.0);
    assert_eq!(from.recv_timeout(LIMIT).unwrap(), Event::Closed { why });
}

#[test]
fn between_two_steps_it_asks_whether_it_is_wanted_and_what_is_new() {
    let out = Arc::new(Mutex::new(Outbox::new(sync_channel(1).0)));
    let news = AtomicBool::new(true);
    let step = |number| {
        let out = Arc::clone(&out);
        go_on(this_process(), &Line { number, out }, &news)
    };
    assert_eq!(step(1), Err(End::NotWanted), "another worker is heard");
    assert!(matches!(step(0), Err(End::Changed(_))));
    assert_eq!(step(0), Ok(()), "old news");
}

#[test]
fn only_news_that_matters_ends_a_recording() {
    let game = Source::Game { pid: 1 };
    let (input, output) = (Direction::Capture, Direction::Render);
    assert!(ends(Source::Microphone, input, Role::Console, true));
    assert!(ends(Source::Microphone, input, Role::Console, false));
    assert!(!ends(Source::Microphone, input, Role::Communications, true));
    assert!(!ends(Source::Microphone, output, Role::Console, true));
    assert!(ends(game, output, Role::Console, false));
    assert!(!ends(game, output, Role::Console, true));
    assert!(!ends(game, output, Role::Multimedia, false));
    assert!(!ends(game, input, Role::Console, false));
}

#[test]
fn a_refused_microphone_points_to_the_privacy_settings() {
    let why =
        |source, code: HRESULT| lost(source, "opening it", &WasapiError::Windows(code.into()));
    let privacy = "Windows' privacy settings don't let Kairo use the microphone";
    let refused = why(Source::Microphone, E_ACCESSDENIED);
    assert_eq!(refused, End::Lost(privacy.to_owned()));
    let game = why(Source::Game { pid: 1 }, E_ACCESSDENIED);
    let code = "opening it failed: Windows' error 0x80070005";
    assert_eq!(game, End::Lost(code.to_owned()));
}
