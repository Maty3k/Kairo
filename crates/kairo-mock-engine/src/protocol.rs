// SPDX-License-Identifier: GPL-3.0-or-later
//! What the mock says, in the types of the engine's contract (`kairo-rpc`): a pretend engine that
//! records a game which isn't there, and one connection's side of the protocol. The scenarios of
//! PLAN §3.1 and research 12 §7.1 will belong to this crate, not to the contract.

use std::mem;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use kairo_core::ring::MAX_CLIP_SECONDS;
use kairo_core::rpc::{self, Incoming, Response, RpcError};
use kairo_core::time;
use kairo_rpc::{
    BEFORE_HELLO, BufferStatus, Call, ClipFailed, ClipLength, ClipSaveParams, ClipSaved, Empty,
    EngineInfo, EngineState, EngineStatus, ErrorData, FailedReason, Game, HelloParams, HelloResult,
    JobRef, Method, Notification, PROTOCOL, Shortened, ShortenedReason, ShutdownParams,
    StatusParams, Topic,
};

/// The key bindings `clip.save` can name, and their lengths in seconds.
const BINDINGS: [(&str, u32); 2] = [("short", 30), ("long", 120)];
/// What the buffer already holds when the mock starts: at first a 10 s clip gets its full length,
/// and a 30 s one comes out shortened.
const HEAD_START: Duration = Duration::from_secs(20);
/// What the buffer's footage weighs: PLAN §2.2's Recommended preset, 95 MB for 30 s.
const BYTES_PER_MS: u64 = 3_180;
const GAME: &str = "Mock Game";

/// The pretend engine, shared by all connections.
#[derive(Debug)]
pub struct Engine {
    info: EngineInfo,
    began: Instant,
    /// Whether every save fails.
    fail_saves: bool,
    saves: Mutex<Saves>,
}

#[derive(Debug, Default)]
struct Saves {
    /// How many there have been, for their ids.
    count: u64,
    /// How the ones in flight will end.
    ending: Vec<Notification>,
}

impl Engine {
    /// An engine that starts now.
    pub fn new(fail_saves: bool) -> Self {
        Self {
            info: EngineInfo {
                name: env!("CARGO_PKG_NAME").to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                pid: std::process::id(),
                started_at: time::now_utc(),
            },
            began: Instant::now(),
            fail_saves,
            saves: Mutex::default(),
        }
    }

    /// Ends the saves in flight, and says how each ended.
    pub fn finish_saves(&self) -> Vec<Notification> {
        mem::take(&mut lock(&self.saves).ending)
    }

    /// What is new for the clients: how the saves in flight ended, and the state of the buffer.
    pub fn news(&self) -> Vec<Notification> {
        let mut news = self.finish_saves();
        news.push(Notification::BufferStatus(self.buffer()));
        news
    }

    fn buffer(&self) -> BufferStatus {
        let capacity_ms = MAX_CLIP_SECONDS * 1_000;
        let recorded = (HEAD_START + self.began.elapsed()).as_millis();
        let buffered_ms = u32::try_from(recorded).map_or(capacity_ms, |ms| ms.min(capacity_ms));
        BufferStatus {
            buffered_ms,
            capacity_ms,
            bytes: u64::from(buffered_ms) * BYTES_PER_MS,
        }
    }

    fn status(&self) -> EngineStatus {
        EngineStatus {
            state: EngineState::Recording,
            buffer: self.buffer(),
            game: Some(Game {
                name: GAME.to_owned(),
            }),
            saves_in_flight: u32::try_from(lock(&self.saves).ending.len()).unwrap_or(u32::MAX),
            session_locked: false,
            display_on: true,
        }
    }

    /// Begins a save. It ignores `qpc`, which the Mac doesn't have: every clip ends now.
    fn save(&self, params: &ClipSaveParams) -> Result<JobRef, RpcError> {
        let seconds = match params.length()? {
            ClipLength::Seconds(seconds) => seconds,
            ClipLength::Binding(id) => BINDINGS
                .iter()
                .find_map(|&(binding, seconds)| (binding == id).then_some(seconds))
                .ok_or_else(|| ErrorData::NotFound.error("there is no such key binding"))?,
        };
        let mut saves = lock(&self.saves);
        saves.count += 1;
        let job_id = format!("job-{}", saves.count);
        let ending = if self.fail_saves {
            Notification::ClipFailed(ClipFailed {
                job_id: job_id.clone(),
                reason: FailedReason::DiskFull,
                message: "the mock was started with --fail-saves".to_owned(),
            })
        } else {
            let clip_id = format!("clip-{}", saves.count);
            let buffered_ms = self.buffer().buffered_ms;
            Notification::ClipSaved(saved(job_id.clone(), clip_id, seconds * 1_000, buffered_ms))
        };
        saves.ending.push(ending);
        Ok(JobRef { job_id })
    }
}

/// Locks, even if a thread has panicked while it held the lock.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The clip that a save gives: as long as asked, or as long as the buffer.
fn saved(job_id: String, clip_id: String, asked_ms: u32, buffered_ms: u32) -> ClipSaved {
    // 2026-12-26T19:31:07.250Z gives 2026-12-26_19-31-07.
    let now = time::now_utc().replace('T', "_").replace(':', "-");
    let stamp = now.split('.').next().unwrap_or_default();
    ClipSaved {
        job_id,
        clip_id,
        file_name: format!("{stamp}_{GAME}.mp4"),
        duration_ms: asked_ms.min(buffered_ms),
        shortened: (buffered_ms < asked_ms).then_some(Shortened {
            asked_ms,
            reason: ShortenedReason::JustStarted,
        }),
        missing_sound: Vec::new(),
    }
}

/// What the server does after a frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Sends this response.
    Reply(Response),
    /// Sends nothing: the frame was a notification.
    Nothing,
    /// Sends this response, then shuts the mock down.
    Shutdown(Response),
}

/// One connection's state.
#[derive(Debug, Default)]
pub struct Session {
    /// Whether an `engine.hello` succeeded.
    greeted: bool,
    /// The topics it asked for.
    topics: Vec<Topic>,
}

impl Session {
    /// Answers one frame.
    pub fn handle(&mut self, engine: &Engine, payload: &[u8]) -> Outcome {
        let (id, method, params) = match rpc::parse_incoming(payload) {
            Err(rejection) => return Outcome::Reply(rejection.into_response()),
            Ok(Incoming::Notification { .. }) => return Outcome::Nothing,
            Ok(Incoming::Call { id, method, params }) => (id, method, params),
        };
        if !self.greeted && !BEFORE_HELLO.contains(&method.as_str()) {
            let error = ErrorData::NotReady.error("call engine.hello first");
            return Outcome::Reply(Response::failure(id, error));
        }
        Outcome::Reply(match Call::parse(&method, params) {
            Err(error) => Response::failure(id, error),
            Ok(Call::Hello(params)) => HelloParams::respond(id, Ok(self.hello(engine, params))),
            Ok(Call::Status(_)) => StatusParams::respond(id, Ok(engine.status())),
            Ok(Call::ClipSave(params)) => ClipSaveParams::respond(id, engine.save(&params)),
            Ok(Call::Shutdown(_)) => {
                return Outcome::Shutdown(ShutdownParams::respond(id, Ok(Empty {})));
            }
        })
    }

    fn hello(&mut self, engine: &Engine, params: HelloParams) -> HelloResult {
        self.greeted = true;
        self.topics = params.topics.unwrap_or_default();
        HelloResult {
            protocol: PROTOCOL,
            engine: engine.info.clone(),
            features: Vec::new(),
            safe_mode: None,
        }
    }

    /// Whether this client gets a notification: how a save ended goes to everyone who has said
    /// hello, and the state of the buffer to those who asked for it.
    pub fn wants(&self, notification: &Notification) -> bool {
        match notification {
            Notification::ClipSaved(_) | Notification::ClipFailed(_) => self.greeted,
            Notification::BufferStatus(_) => self.topics.contains(&Topic::BufferStatus),
        }
    }
}

#[cfg(test)]
mod tests {
    use kairo_rpc::{NOT_FOUND, NOT_READY, PROTOCOL_MISMATCH, ProtocolVersion};
    use serde_json::{Value, json};

    use super::*;

    /// A call; null params are left out, as JSON-RPC wants.
    fn frame(id: u64, method: &str, params: Value) -> Vec<u8> {
        let mut call = json!({"jsonrpc": "2.0", "id": id, "method": method});
        if !params.is_null() {
            call["params"] = params;
        }
        call.to_string().into_bytes()
    }

    fn hello(major: u32, minor: u32, topics: Value) -> Vec<u8> {
        frame(
            1,
            HelloParams::NAME,
            json!({
                "client": {"name": "kairo-ui", "version": "0.1.0"},
                "protocol": {"major": major, "minor": minor},
                "topics": topics,
            }),
        )
    }

    /// The reply's result, or its error code.
    fn answer(outcome: Outcome) -> Result<Value, i64> {
        match outcome {
            Outcome::Reply(response) => response.into_result().map_err(|error| error.code),
            other => panic!("expected a reply, got {other:?}"),
        }
    }

    /// A connection that has said hello.
    fn greeted(engine: &Engine, topics: Value) -> Session {
        let mut session = Session::default();
        let ProtocolVersion { major, minor } = PROTOCOL;
        answer(session.handle(engine, &hello(major, minor, topics))).unwrap();
        session
    }

    #[test]
    fn greets_a_client_that_speaks_the_same_major_version() {
        let engine = Engine::new(false);
        let mut session = Session::default();
        // A newer minor version only adds, so it is welcome.
        let result = answer(session.handle(
            &engine,
            &hello(PROTOCOL.major, PROTOCOL.minor + 6, json!(["levels"])),
        ))
        .unwrap();
        assert_eq!(
            result,
            json!({
                "protocol": PROTOCOL,
                "engine": {
                    "name": "kairo-mock-engine",
                    "version": env!("CARGO_PKG_VERSION"),
                    "pid": std::process::id(),
                    "startedAt": engine.info.started_at,
                },
                "features": [],
            })
        );
        // It may ask again, for other topics.
        let status = Notification::BufferStatus(engine.buffer());
        for (topics, wants) in [(json!(["buffer.status"]), true), (Value::Null, false)] {
            let again = hello(PROTOCOL.major, 0, topics);
            assert!(answer(session.handle(&engine, &again)).is_ok());
            assert_eq!(session.wants(&status), wants);
        }
    }

    #[test]
    fn another_major_version_is_a_protocol_mismatch() {
        let engine = Engine::new(false);
        let mut session = Session::default();
        let Outcome::Reply(response) =
            session.handle(&engine, &hello(PROTOCOL.major + 1, 0, json!([])))
        else {
            panic!("expected a reply");
        };
        let error = response.into_result().unwrap_err();
        assert_eq!(error.code, PROTOCOL_MISMATCH);
        let data = json!({"kind": "protocolMismatch", "engine": PROTOCOL});
        assert_eq!(error.data, Some(data));
        // The session still waits for a handshake.
        let status = frame(2, "engine.status", Value::Null);
        assert_eq!(answer(session.handle(&engine, &status)), Err(NOT_READY));
    }

    #[test]
    fn other_calls_wait_for_the_handshake() {
        let engine = Engine::new(false);
        let mut session = Session::default();
        let calls = [
            frame(2, "engine.status", json!({})),
            frame(2, "clip.save", json!({"lengthS": 10})),
            frame(2, "library.list", json!({})),
        ];
        for call in &calls {
            assert_eq!(answer(session.handle(&engine, call)), Err(NOT_READY));
        }
        let mut session = greeted(&engine, json!([]));
        assert!(answer(session.handle(&engine, &calls[0])).is_ok());
        assert!(answer(session.handle(&engine, &calls[1])).is_ok());
        let unknown = answer(session.handle(&engine, &calls[2]));
        assert_eq!(unknown, Err(rpc::METHOD_NOT_FOUND));
    }

    #[test]
    fn answers_every_request_in_the_contracts_fixtures() {
        let folder = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../kairo-rpc/fixtures/requests"
        );
        let engine = Engine::new(false);
        let mut requests = 0;
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let request = std::fs::read(&path).unwrap();
            match greeted(&engine, json!([])).handle(&engine, &request) {
                Outcome::Reply(response) | Outcome::Shutdown(response) => {
                    assert_eq!(response.error, None, "{path:?}");
                }
                Outcome::Nothing => panic!("{path:?} got no answer"),
            }
            requests += 1;
        }
        assert!(requests >= kairo_rpc::METHODS.len());
    }

    #[test]
    fn a_save_is_in_flight_until_its_news_goes_out() {
        let engine = Engine::new(false);
        let mut session = greeted(&engine, json!([]));
        let mut call = |method, params| answer(session.handle(&engine, &frame(2, method, params)));
        let job = call("clip.save", json!({"lengthS": 10})).unwrap();
        let status = call("engine.status", json!({})).unwrap();
        assert_eq!(status["savesInFlight"], 1);
        assert_eq!(status["state"], "recording");
        let Notification::ClipSaved(clip) = &engine.news()[0] else {
            panic!("expected clip.saved");
        };
        assert_eq!(json!({"jobId": clip.job_id}), job);
        assert_eq!((clip.duration_ms, clip.shortened), (10_000, None));
        let status = call("engine.status", json!({})).unwrap();
        assert_eq!(status["savesInFlight"], 0);
        assert!(matches!(engine.news()[..], [Notification::BufferStatus(_)]));

        let nobody = call("clip.save", json!({"bindingId": "F12"}));
        assert_eq!(nobody, Err(NOT_FOUND));
        for wrong in [json!({}), json!({"lengthS": 301})] {
            assert_eq!(call("clip.save", wrong), Err(rpc::INVALID_PARAMS));
        }
        assert_eq!(engine.news().len(), 1);
    }

    #[test]
    fn a_clip_longer_than_the_buffer_comes_out_shortened() {
        let clip =
            |asked, buffered| saved("job-1".to_owned(), "clip-1".to_owned(), asked, buffered);
        let whole = clip(30_000, 30_000);
        assert_eq!((whole.duration_ms, whole.shortened), (30_000, None));
        let short = clip(30_000, 20_004);
        let why = Shortened {
            asked_ms: 30_000,
            reason: ShortenedReason::JustStarted,
        };
        assert_eq!((short.duration_ms, short.shortened), (20_004, Some(why)));
        let name = short.file_name.as_bytes();
        assert!(short.file_name.ends_with("_Mock Game.mp4"));
        assert_eq!(
            (name[4], name[10], name[13], name[19]),
            (b'-', b'_', b'-', b'_')
        );
    }

    #[test]
    fn with_fail_saves_every_save_fails() {
        let engine = Engine::new(true);
        let job = engine.save(&ClipSaveParams {
            binding_id: Some("long".to_owned()),
            ..ClipSaveParams::default()
        });
        let Notification::ClipFailed(failed) = &engine.news()[0] else {
            panic!("expected clip.failed");
        };
        assert_eq!(job.unwrap().job_id, failed.job_id);
        assert_eq!(failed.reason, FailedReason::DiskFull);
    }

    #[test]
    fn who_gets_which_notification() {
        let engine = Engine::new(true);
        engine
            .save(&ClipSaveParams {
                length_s: Some(5),
                ..ClipSaveParams::default()
            })
            .unwrap();
        let news = engine.news();
        let wants = |session: &Session| {
            let wants = news.iter().map(|notification| session.wants(notification));
            wants.collect::<Vec<_>>()
        };
        assert_eq!(wants(&Session::default()), [false, false]);
        assert_eq!(wants(&greeted(&engine, json!(null))), [true, false]);
        let topics = json!(["levels", "buffer.status"]);
        assert_eq!(wants(&greeted(&engine, topics)), [true, true]);
    }

    #[test]
    fn shutdown_works_with_or_without_a_handshake() {
        let engine = Engine::new(false);
        for mut session in [Session::default(), greeted(&engine, json!([]))] {
            for params in [Value::Null, json!({}), json!({"reason": "update"})] {
                let outcome = session.handle(&engine, &frame(3, ShutdownParams::NAME, params));
                assert_eq!(
                    outcome,
                    Outcome::Shutdown(Response::success(json!(3), json!({})))
                );
            }
        }
        let mut session = Session::default();
        for params in [json!({"reason": 5}), json!(["update"])] {
            let reply = session.handle(&engine, &frame(3, ShutdownParams::NAME, params));
            assert_eq!(answer(reply), Err(rpc::INVALID_PARAMS));
        }
    }

    #[test]
    fn notifications_get_nothing_even_a_shutdown() {
        let engine = Engine::new(false);
        let mut session = Session::default();
        for method in kairo_rpc::METHODS {
            let notification = rpc::notification(method, json!({}));
            assert_eq!(session.handle(&engine, &notification), Outcome::Nothing);
        }
    }

    #[test]
    fn broken_frames_get_the_standard_errors() {
        let engine = Engine::new(false);
        let mut session = Session::default();
        let cases: [(&[u8], i64); 3] = [
            (b"not json", rpc::PARSE_ERROR),
            (
                br#"[{"jsonrpc":"2.0","id":1,"method":"engine.hello"}]"#,
                rpc::INVALID_REQUEST,
            ),
            (br#"{"id":1,"method":"engine.hello"}"#, rpc::INVALID_REQUEST),
        ];
        for (payload, code) in cases {
            assert_eq!(answer(session.handle(&engine, payload)), Err(code));
        }
    }
}
