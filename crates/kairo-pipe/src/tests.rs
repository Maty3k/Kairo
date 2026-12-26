// SPDX-License-Identifier: GPL-3.0-or-later
//! Both ends of the pipe against each other: a named pipe on Windows, a Unix socket elsewhere.
//! [`Raw`] is a client that sends what it likes, and [`scripted`] an engine that does.

use std::fmt::Debug;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use std::{env, fs, process, thread};

use kairo_core::rpc::{self, MAX_FRAME_LEN};
use kairo_rpc::{
    BufferStatus, Call, ClipFailed, EngineInfo, FailedReason, HelloParams, Method, NOT_READY,
    Notification, PROTOCOL, PROTOCOL_MISMATCH, ProtocolVersion, ShutdownParams, StatusParams,
    Topic,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::runtime::{Builder, Runtime};
use tokio::time::timeout;

use super::*;
use crate::platform::Connection;
use crate::server::PATIENCE;
use crate::session::Engine;
use crate::wire::Wire;

/// More than anything here takes, unless it hangs.
pub const LIMIT: Duration = Duration::from_secs(20);

/// An address that no other test has.
pub fn new_address() -> String {
    static USED: AtomicU32 = AtomicU32::new(0);
    let number = USED.fetch_add(1, Ordering::Relaxed);
    let name = format!("kairo-pipe-{}-{number}", process::id());
    if cfg!(windows) {
        return format!(r"\\.\pipe\{name}");
    }
    env::temp_dir().join(name).to_str().unwrap().to_owned()
}

pub fn new_runtime() -> Runtime {
    Builder::new_current_thread().enable_all().build().unwrap()
}

/// The messages in one of the contract's folders, with their names.
fn fixtures(folder: &str) -> Vec<(String, Value)> {
    let folder = format!(
        "{}/../kairo-rpc/fixtures/{folder}",
        env!("CARGO_MANIFEST_DIR")
    );
    let files = fs::read_dir(folder).unwrap().map(|file| {
        let path = file.unwrap().path();
        let message = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        (
            path.file_name().unwrap().to_str().unwrap().to_owned(),
            message,
        )
    });
    files.collect()
}

/// The message in one file.
fn fixture(folder: &str, name: &str) -> Value {
    let file = format!("{name}.json");
    let found = fixtures(folder).into_iter().find(|(name, _)| *name == file);
    found.unwrap().1
}

/// The result in the contract's example of an answer.
fn result<M: Method>() -> M::Result {
    serde_json::from_value(fixture("responses", M::NAME)["result"].take()).unwrap()
}

fn info() -> EngineInfo {
    result::<HelloParams>().engine
}

fn saved() -> Notification {
    let mut message = fixture("notifications", "clip.saved");
    let news = Notification::parse("clip.saved", message["params"].take());
    news.unwrap().unwrap()
}

fn buffer(bytes: u64) -> Notification {
    Notification::BufferStatus(BufferStatus {
        buffered_ms: 1,
        capacity_ms: 2,
        bytes,
    })
}

/// Such news as messages, from 0 bytes on.
fn buffers(count: u64) -> Vec<Value> {
    let message = |bytes| serde_json::from_slice(&buffer(bytes).to_bytes()).unwrap();
    (0..count).map(message).collect()
}

/// What a client says first, and that it wants all news.
fn hello() -> HelloParams {
    HelloParams {
        protocol: PROTOCOL,
        client: None,
        topics: Some(vec![Topic::BufferStatus]),
    }
}

/// A made-up engine that ends with its test.
struct Running(Arc<Fake>);

impl Deref for Running {
    type Target = Arc<Fake>;

    fn deref(&self) -> &Arc<Fake> {
        &self.0
    }
}

impl Drop for Running {
    /// The engine and its server hold each other, so nothing else ends them, and a socket's file
    /// would stay in the temp folder.
    fn drop(&mut self) {
        if !thread::panicking() {
            self.close();
        }
    }
}

/// A made-up engine and its server. It answers with the contract's examples.
struct Fake {
    address: String,
    server: Mutex<Option<Server>>,
    on_save: Box<dyn Fn(&Fake) + Send + Sync>,
    /// What it was asked to do.
    asked: Mutex<Vec<String>>,
}

impl Fake {
    /// Starts one, with what it does during a save.
    fn start(on_save: impl Fn(&Self) + Send + Sync + 'static) -> Running {
        Self::patient(PATIENCE, on_save)
    }

    /// The same, with how long it waits for a client that doesn't read.
    fn patient(patience: Duration, on_save: impl Fn(&Self) + Send + Sync + 'static) -> Running {
        Self::start_on(&mut Builder::new_current_thread(), patience, on_save)
    }

    /// The same, with what the server's threads are like.
    fn start_on(
        runtime: &mut Builder,
        patience: Duration,
        on_save: impl Fn(&Self) + Send + Sync + 'static,
    ) -> Running {
        let fake = Arc::new(Self {
            address: new_address(),
            server: Mutex::default(),
            on_save: Box::new(on_save),
            asked: Mutex::default(),
        });
        let engine = Engine {
            info: info(),
            service: fake.clone(),
            patience,
        };
        let server = Server::start_on(runtime, &fake.address, engine).unwrap();
        *fake.server.lock().unwrap() = Some(server);
        Running(fake)
    }

    fn tell(&self, news: Notification) {
        self.server.lock().unwrap().as_ref().unwrap().tell(news);
    }

    /// Closes the server, and says how long that took.
    fn close(&self) -> Duration {
        let server = self.server.lock().unwrap().take();
        let began = Instant::now();
        if let Some(server) = server {
            server.close();
        }
        began.elapsed()
    }

    fn client(&self) -> Client {
        Client::connect(&self.address, &hello(), LIMIT).unwrap()
    }
}

impl Service for Fake {
    fn status(&self) -> EngineStatus {
        result::<StatusParams>()
    }

    fn save(&self, save: ClipSaveParams) -> Result<JobRef, RpcError> {
        self.asked.lock().unwrap().push(format!("{save:?}"));
        (self.on_save)(self);
        Ok(result::<ClipSaveParams>())
    }

    fn shutdown(&self) {
        self.asked.lock().unwrap().push("shutdown".to_owned());
    }
}

/// A client that sends what it likes.
struct Raw {
    pipe: Connection,
    runtime: Runtime,
}

impl Raw {
    fn new(address: &str) -> Self {
        let runtime = new_runtime();
        let pipe = runtime.block_on(platform::connect(address)).unwrap();
        Self { pipe, runtime }
    }

    /// One that has said hello.
    fn greeted(address: &str, topics: &[&str]) -> Self {
        let mut raw = Self::new(address);
        let hello = json!({"protocol": PROTOCOL, "topics": topics});
        raw.call(1, HelloParams::NAME, hello);
        assert_eq!(raw.next().unwrap()["id"], 1);
        raw
    }

    /// Sends bytes as they are.
    fn send(&mut self, bytes: &[u8]) {
        let sending = async { timeout(LIMIT, self.pipe.write_all(bytes)).await };
        self.runtime.block_on(sending).unwrap().unwrap();
    }

    fn call(&mut self, id: u64, method: &str, params: Value) {
        self.send(&frame(&rpc::request(id, method, params)));
    }

    /// The next message, or `None` once the server has hung up.
    fn next(&mut self) -> Option<Value> {
        let reading = async {
            let length = self.pipe.read_u32().await.ok()?;
            let mut message = vec![0; length as usize];
            self.pipe.read_exact(&mut message).await.ok()?;
            Some(serde_json::from_slice(&message).unwrap())
        };
        let read = self
            .runtime
            .block_on(async { timeout(LIMIT, reading).await });
        read.unwrap()
    }

    /// Everything up to and with the answer to a call.
    fn until(&mut self, id: u64) -> Vec<Value> {
        let mut messages = vec![];
        while messages.last().is_none_or(|last: &Value| last["id"] != id) {
            messages.push(self.next().unwrap());
        }
        messages
    }
}

/// The code of the engine's own error.
fn code<T: Debug>(refused: Result<T, CallError>) -> i64 {
    match refused {
        Err(CallError::Refused(error)) => error.code,
        other => panic!("{other:?}"),
    }
}

fn frame(message: &[u8]) -> Vec<u8> {
    let mut frame = vec![];
    rpc::write_frame(&mut frame, message).unwrap();
    frame
}

/// An engine that says what it likes, and its address. It takes one client. Each time that says
/// something, it sends the next of `answers`, and after the last it hangs up.
fn scripted(answers: Vec<Vec<Value>>) -> String {
    let address = new_address();
    let runtime = new_runtime();
    let inside = runtime.enter();
    let mut places = platform::places(&address, 1).unwrap();
    drop(inside);
    #[cfg(unix)]
    let file = address.clone();
    thread::spawn(move || {
        runtime.block_on(async {
            let mut wire = Wire::new(places[0].next().await.unwrap());
            // Nobody else comes, and this thread may not live to tidy up.
            #[cfg(unix)]
            fs::remove_file(file).unwrap();
            for answers in answers {
                wire.next().await.unwrap().unwrap();
                for answer in answers {
                    wire.send(answer.to_string().as_bytes()).await.unwrap();
                }
            }
            places[0].finish(LIMIT).await;
            places[0].hang_up();
        });
    });
    address
}

#[test]
fn a_server_answers_every_request_in_the_fixtures() {
    let fake = Fake::start(|_| {});
    let mut asked = vec![];
    for folder in ["requests", "newer/requests"] {
        for (name, request) in fixtures(folder) {
            let mut raw = Raw::greeted(&fake.address, &[]);
            raw.send(&frame(request.to_string().as_bytes()));
            let method = request["method"].as_str().unwrap();
            let answer = fixture("responses", method);
            assert_eq!(raw.next(), Some(answer), "{folder}/{name}");
            match Call::parse(method, request["params"].clone()).unwrap() {
                Call::ClipSave(save) => asked.push(format!("{save:?}")),
                Call::Shutdown(_) => asked.push("shutdown".to_owned()),
                Call::Hello(_) | Call::Status(_) => {}
            }
        }
    }
    assert_eq!(asked.len(), 7);
    assert_eq!(*fake.asked.lock().unwrap(), asked);
}

#[test]
fn a_client_reads_every_answer_error_and_news_in_the_fixtures() {
    let greeting = vec![fixture("responses", HelloParams::NAME)];
    for newer in ["", "newer/"] {
        for (name, message) in fixtures(&format!("{newer}responses")) {
            // The first call has the id 1, as the fixtures of a hello, and the second one 2.
            let mut answers = vec![vec![message.clone()]];
            if message["id"] == 2 {
                answers.insert(0, greeting.clone());
            }
            let address = scripted(answers);
            let connect = || Client::connect(&address, &hello(), LIMIT).unwrap();
            let read = if name.starts_with(HelloParams::NAME) {
                let mut client = Client::open(&address, LIMIT).unwrap();
                json!(client.call(&hello(), LIMIT).unwrap())
            } else if name.starts_with(StatusParams::NAME) {
                json!(connect().call(&StatusParams {}, LIMIT).unwrap())
            } else if name.starts_with(ClipSaveParams::NAME) {
                json!(connect().call(&ClipSaveParams::default(), LIMIT).unwrap())
            } else {
                json!(connect().call(&ShutdownParams::default(), LIMIT).unwrap())
            };
            assert_eq!(read == message["result"], newer.is_empty(), "{newer}{name}");
        }
        for (name, message) in fixtures(&format!("{newer}errors")) {
            let address = scripted(vec![greeting.clone(), vec![message.clone()]]);
            let mut client = Client::connect(&address, &hello(), LIMIT).unwrap();
            let error = serde_json::from_value(message["error"].clone()).unwrap();
            let refused = client.call(&StatusParams {}, LIMIT);
            assert_eq!(refused, Err(CallError::Refused(error)), "{newer}{name}");
        }
        for (name, message) in fixtures(&format!("{newer}notifications")) {
            let status = fixture("responses", StatusParams::NAME);
            // News comes while the client waits for an answer, and after it.
            let answers = vec![message.clone(), status, message.clone()];
            let address = scripted(vec![greeting.clone(), answers]);
            let mut client = Client::connect(&address, &hello(), LIMIT).unwrap();
            client.call(&StatusParams {}, LIMIT).unwrap();
            let method = message["method"].as_str().unwrap();
            let news = Notification::parse(method, message["params"].clone()).unwrap();
            for _ in 0..2 {
                if news.is_some() {
                    assert_eq!(client.news(LIMIT), Ok(news.clone()), "{newer}{name}");
                }
            }
            // The client passes over what it doesn't know, up to the end of the connection.
            assert_eq!(client.news(LIMIT), Err(CallError::Closed), "{newer}{name}");
        }
    }
}

#[test]
fn news_goes_to_those_who_said_hello_and_asked_for_it() {
    let fake = Fake::start(|_| {});
    let mut silent = Raw::new(&fake.address);
    let mut greeted = Raw::greeted(&fake.address, &["levels"]);
    let mut asked = Raw::greeted(&fake.address, &["levels", "buffer.status"]);
    let (mut clips, mut all) = (vec![], vec![]);
    for (_, message) in fixtures("notifications") {
        let method = message["method"].as_str().unwrap();
        let news = Notification::parse(method, message["params"].clone());
        fake.tell(news.unwrap().unwrap());
        if method != "buffer.status" {
            clips.push(message.clone());
        }
        all.push(message);
    }
    // What they were told comes before the answer to a later call.
    for (raw, mut told) in [
        (&mut silent, vec![]),
        (&mut greeted, clips),
        (&mut asked, all),
    ] {
        raw.call(1, HelloParams::NAME, json!({"protocol": PROTOCOL}));
        told.push(fixture("responses", HelloParams::NAME));
        assert_eq!(raw.until(1), told);
    }
    // The last hello asked for nothing.
    fake.tell(buffer(0));
    asked.call(2, StatusParams::NAME, json!({}));
    assert_eq!(asked.until(2).len(), 1);
}

#[test]
fn the_answer_to_a_save_comes_before_its_news() {
    // The news comes from inside the call, and from another thread as soon as the save has begun.
    let (begun, saves) = mpsc::channel();
    let fake = Fake::start(move |fake| {
        fake.tell(saved());
        begun.send(()).unwrap();
    });
    let other = Arc::clone(&fake);
    thread::spawn(move || saves.iter().for_each(|()| other.tell(saved())));
    let mut raw = Raw::greeted(&fake.address, &[]);
    for id in 2..200 {
        raw.call(id, ClipSaveParams::NAME, json!({"lengthS": 30}));
        assert_eq!(raw.next().unwrap()["id"], id);
        for _ in 0..2 {
            assert_eq!(raw.next().unwrap()["method"], "clip.saved");
        }
    }
}

#[test]
fn a_client_that_does_not_read_is_cut_off_and_holds_up_nobody() {
    let fake = Fake::start(|_| {});
    let mut stuck = Raw::greeted(&fake.address, &["buffer.status"]);
    let mut client = fake.client();
    let mut longest = Duration::ZERO;
    // Far more than what Windows or a socket keeps for one that doesn't read.
    for bytes in 0..4_000 {
        let began = Instant::now();
        fake.tell(buffer(bytes));
        assert_eq!(client.news(LIMIT), Ok(Some(buffer(bytes))));
        longest = longest.max(began.elapsed());
    }
    // That is how long the server waited for the other one.
    assert!(longest < PATIENCE, "{longest:?}");
    client.call(&StatusParams {}, LIMIT).unwrap();
    // With this one there are 9, so its place is free again.
    let _others: Vec<Client> = (0..7).map(|_| fake.client()).collect();
    let mut told = 0;
    while stuck.next().is_some() {
        told += 1;
    }
    assert!(told < 4_000);
}

#[test]
fn a_client_that_takes_too_long_over_one_message_is_cut_off() {
    let fake = Fake::patient(Duration::from_millis(100), |_| {});
    let mut stuck = Raw::greeted(&fake.address, &[]);
    let _silent: Vec<Raw> = (0..7).map(|_| Raw::new(&fake.address)).collect();
    // Far less news than may wait, but none of it fits into what Windows or a socket keeps.
    for _ in 0..3 {
        fake.tell(Notification::ClipFailed(ClipFailed {
            job_id: String::new(),
            reason: FailedReason::DiskFull,
            message: "x".repeat(500_000),
        }));
    }
    // With this one there are 9, so its place is free again.
    fake.client();
    assert!((0..3).any(|_| stuck.next().is_none()));
}

#[test]
fn a_client_may_be_256_pieces_of_news_behind() {
    for (news, all) in [(256, true), (257, false)] {
        let fake = Fake::start(move |fake| (0..news).for_each(|_| fake.tell(saved())));
        let mut client = fake.client();
        client.call(&ClipSaveParams::default(), LIMIT).unwrap();
        for _ in 0..if all { news } else { 0 } {
            assert_eq!(client.news(LIMIT), Ok(Some(saved())));
        }
        let after = client.call(&StatusParams {}, LIMIT);
        assert_eq!(after.is_ok(), all, "{news} pieces of news: {after:?}");
    }
}

#[test]
fn a_client_keeps_the_newest_256_pieces_of_news() {
    let greeting = vec![fixture("responses", HelloParams::NAME)];
    let mut answers = buffers(300);
    answers.push(fixture("responses", StatusParams::NAME));
    let address = scripted(vec![greeting, answers]);
    let mut client = Client::connect(&address, &hello(), LIMIT).unwrap();
    client.call(&StatusParams {}, LIMIT).unwrap();
    for bytes in 300 - 256..300 {
        assert_eq!(client.news(LIMIT), Ok(Some(buffer(bytes))));
    }
    assert_eq!(client.news(LIMIT), Err(CallError::Closed));
}

#[test]
fn a_ninth_client_waits_for_a_place() {
    let fake = Fake::start(|_| {});
    let mut clients: Vec<Client> = (0..8).map(|_| fake.client()).collect();
    let ninth = |limit| Client::connect(&fake.address, &hello(), limit).map(drop);
    let refused = ninth(Duration::from_millis(300));
    assert_eq!(refused, Err(CallError::TimedOut));
    for client in &mut clients {
        client.call(&StatusParams {}, LIMIT).unwrap();
    }
    clients.pop();
    assert_eq!(ninth(LIMIT), Ok(()));
}

#[test]
fn broken_input_gets_an_error_and_ends_nothing_but_its_own_connection() {
    let fake = Fake::start(|_| {});
    let code = |raw: &mut Raw| raw.next().unwrap()["error"]["code"].as_i64().unwrap();

    // Too long: an error, and the end.
    for length in [MAX_FRAME_LEN as u32 + 1, u32::MAX] {
        let mut raw = Raw::greeted(&fake.address, &[]);
        raw.send(&[&length.to_be_bytes(), &b"{}"[..]].concat());
        assert_eq!(code(&mut raw), rpc::INVALID_REQUEST);
        assert_eq!(raw.next(), None);
    }

    // Everything else gets an error, and the connection goes on.
    let mut raw = Raw::new(&fake.address);
    for (message, expected) in [
        ("", rpc::PARSE_ERROR),
        ("not JSON", rpc::PARSE_ERROR),
        ("[]", rpc::INVALID_REQUEST),
        (r#"{"id": 1}"#, rpc::INVALID_REQUEST),
        (
            r#"{"jsonrpc": "2.0", "id": 1, "method": "engine.status"}"#,
            NOT_READY,
        ),
        (
            r#"{"jsonrpc": "2.0", "id": 1, "method": "engine.fly"}"#,
            NOT_READY,
        ),
    ] {
        raw.send(&frame(message.as_bytes()));
        assert_eq!(code(&mut raw), expected, "{message}");
    }

    // A call in pieces, then three at once, one of them unknown and one as long as may be.
    for byte in frame(&hello().request(1)) {
        raw.send(&[byte]);
    }
    assert_eq!(raw.next().unwrap()["id"], 1);
    let status = rpc::request(2, StatusParams::NAME, json!({}));
    let unknown = rpc::request(3, "engine.fly", json!({}));
    let mut long = rpc::request(4, StatusParams::NAME, json!({}));
    long.resize(MAX_FRAME_LEN, b' ');
    raw.send(&[frame(&status), frame(&unknown), frame(&long)].concat());
    assert_eq!(raw.next(), Some(fixture("responses", StatusParams::NAME)));
    assert_eq!(code(&mut raw), rpc::METHOD_NOT_FOUND);
    assert_eq!(raw.next().unwrap()["id"], 4);

    // Half a header and half a message, and then nothing. Others don't notice.
    let mut halves = [Raw::new(&fake.address), Raw::new(&fake.address)];
    halves[0].send(&[0, 0]);
    halves[1].send(&frame(&status)[..20]);
    fake.client().call(&StatusParams {}, LIMIT).unwrap();
    // Gone before its answers.
    for _ in 0..50 {
        let mut raw = Raw::new(&fake.address);
        raw.send(&frame(&status).repeat(10));
    }
    drop((raw, halves));
    // None of them has kept its place.
    let _all: Vec<Client> = (0..8).map(|_| fake.client()).collect();
}

#[test]
fn a_call_that_panics_gets_an_error_and_costs_no_place() {
    let fake = Fake::start(|_| panic!("a bug, on purpose"));
    for _ in 0..2 {
        let mut clients: Vec<Client> = (0..8).map(|_| fake.client()).collect();
        for client in &mut clients {
            let refused = client.call(&ClipSaveParams::default(), LIMIT);
            let bug = RpcError::new(rpc::INTERNAL_ERROR, "a bug in the engine");
            assert_eq!(refused, Err(CallError::Refused(bug)));
            client.call(&StatusParams {}, LIMIT).unwrap();
        }
    }
}

/// The one thing outside of a call that can panic: Windows has no thread left for the flush.
#[cfg(windows)]
#[test]
fn a_place_stays_when_hanging_up_panics() {
    // No program has room for such a stack.
    let mut runtime = Builder::new_current_thread();
    runtime.thread_stack_size(1 << 50);
    let without_a_thread = runtime.build().unwrap();
    let begun = std::panic::catch_unwind(|| without_a_thread.spawn_blocking(|| {}));
    assert!(begun.is_err());
    let fake = Fake::start_on(&mut runtime, PATIENCE, |_| {});
    for _ in 0..20 {
        fake.client().call(&StatusParams {}, LIMIT).unwrap();
    }
    fake.close();
    Server::start(&fake.address, info(), fake.clone())
        .unwrap()
        .close();
}

#[test]
fn hanging_up_waits_until_everything_is_read() {
    let greeting = vec![fixture("responses", HelloParams::NAME)];
    let address = scripted(vec![greeting, buffers(300)]);
    let mut late = Raw::greeted(&address, &[]);
    late.call(2, StatusParams::NAME, json!({}));
    // By now the engine has sent it all and hangs up. Windows would throw away what isn't read.
    thread::sleep(Duration::from_millis(300));
    for news in buffers(300) {
        assert_eq!(late.next(), Some(news));
    }
    assert_eq!(late.next(), None);
}

#[test]
fn close_sends_what_is_queued_to_all_and_frees_the_address() {
    // On a busy machine, all of them together can need more than the usual 2 s.
    let fake = Fake::patient(LIMIT, |_| {});
    let clients: Vec<Client> = (0..8).map(|_| fake.client()).collect();
    (0..200).for_each(|bytes| fake.tell(buffer(bytes)));
    let reading: Vec<_> = clients
        .into_iter()
        .map(|mut client| {
            thread::spawn(move || {
                for bytes in 0..200 {
                    assert_eq!(client.news(LIMIT), Ok(Some(buffer(bytes))));
                }
                assert_eq!(client.news(LIMIT), Err(CallError::Closed));
                let gone = client.call(&StatusParams {}, LIMIT);
                assert_eq!(gone, Err(CallError::Closed));
                client
            })
        })
        .collect();
    // It doesn't wait for longer than they need.
    let took = fake.close();
    assert!(took < LIMIT / 2, "{took:?}");
    // The clients still hold their ends, and the next engine can start all the same.
    let _clients: Vec<Client> = reading.into_iter().map(|it| it.join().unwrap()).collect();
    Server::start(&fake.address, info(), fake.clone())
        .unwrap()
        .close();
    let nobody = Client::connect(&fake.address, &hello(), LIMIT).map(drop);
    assert_eq!(nobody, Err(CallError::NotRunning));
}

#[test]
fn close_does_not_wait_long_for_a_client_that_does_not_read() {
    let fake = Fake::start(|_| {});
    // One has more waiting than fits into its pipe, and the other a little that it hasn't read.
    let mut stuck = Raw::greeted(&fake.address, &["buffer.status"]);
    let mut slow = Raw::greeted(&fake.address, &[]);
    let mut client = fake.client();
    for bytes in 0..1_500 {
        fake.tell(buffer(bytes));
        client.news(LIMIT).unwrap();
    }
    fake.tell(saved());
    drop(client);
    let took = fake.close();
    assert!(took < Duration::from_secs(3), "{took:?}");
    Server::start(&fake.address, info(), fake.clone())
        .unwrap()
        .close();
    while stuck.next().is_some() {}
    while slow.next().is_some() {}
}

#[test]
fn close_does_not_wait_for_a_call_that_hangs() {
    let (begun, hangs) = mpsc::channel();
    let (go_on, held) = mpsc::channel::<()>();
    let held = Mutex::new(held);
    let fake = Fake::patient(Duration::from_millis(100), move |_| {
        begun.send(()).unwrap();
        let _ = held.lock().unwrap().recv();
    });
    let mut raw = Raw::greeted(&fake.address, &[]);
    raw.call(2, ClipSaveParams::NAME, json!({"lengthS": 30}));
    hangs.recv_timeout(LIMIT).unwrap();
    // On a thread of its own, so that this test ends in any case.
    let (closed, closing) = mpsc::channel();
    let closer = Arc::clone(&fake);
    thread::spawn(move || closed.send(closer.close()));
    closing.recv_timeout(LIMIT).unwrap();
    // Once the call returns, it is all as after any other end.
    drop(go_on);
    assert_eq!(raw.next().unwrap()["id"], 2);
    assert_eq!(raw.next(), None);
    let began = Instant::now();
    while let Err(error) = Server::start(&fake.address, info(), fake.clone()).map(Server::close) {
        assert!(began.elapsed() < LIMIT, "{error}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_client_that_comes_while_the_server_closes_finds_nobody() {
    let fake = Fake::start(|_| {});
    fake.close();
    let over = AtomicBool::new(false);
    let began = Instant::now();
    thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                while !over.load(Ordering::Relaxed) && began.elapsed() < LIMIT {
                    let opened = Client::open(&fake.address, LIMIT).map(drop);
                    let expected = matches!(opened, Ok(()) | Err(CallError::NotRunning));
                    assert!(expected, "{opened:?}");
                }
            });
        }
        for _ in 0..50 {
            let server = Server::start(&fake.address, info(), fake.clone()).unwrap();
            thread::sleep(Duration::from_millis(2));
            server.close();
        }
        over.store(true, Ordering::Relaxed);
    });
}

#[test]
fn nobody_listens_where_an_engine_was_killed() {
    let address = new_address();
    let connect = || Client::connect(&address, &hello(), LIMIT).map(drop);
    assert_eq!(connect(), Err(CallError::NotRunning));
    // Windows' pipes go with their program. A socket's file stays behind.
    #[cfg(unix)]
    {
        drop(std::os::unix::net::UnixListener::bind(&address).unwrap());
        assert_eq!(connect(), Err(CallError::NotRunning));
        fs::remove_file(&address).unwrap();
    }
}

#[test]
fn an_address_has_one_server() {
    let fake = Fake::start(|_| {});
    assert!(Server::start(&fake.address, info(), fake.clone()).is_err());
    fake.client().call(&StatusParams {}, LIMIT).unwrap();
}

#[test]
fn an_engine_of_another_major_version_can_still_be_stopped() {
    let fake = Fake::start(|_| {});
    let newer = HelloParams {
        protocol: ProtocolVersion {
            major: PROTOCOL.major + 1,
            minor: 0,
        },
        ..hello()
    };
    let refused = Client::connect(&fake.address, &newer, LIMIT).map(drop);
    assert_eq!(code(refused), PROTOCOL_MISMATCH);
    let mut client = Client::open(&fake.address, LIMIT).unwrap();
    assert_eq!(code(client.call(&newer, LIMIT)), PROTOCOL_MISMATCH);
    // That was no greeting.
    assert_eq!(code(client.call(&StatusParams {}, LIMIT)), NOT_READY);
    client.call(&ShutdownParams::default(), LIMIT).unwrap();
    assert_eq!(*fake.asked.lock().unwrap(), ["shutdown"]);
}

#[test]
fn a_client_does_not_wait_longer_than_its_limit() {
    let status = fixture("responses", StatusParams::NAME);
    let mut late = status.clone();
    late["result"]["savesInFlight"] = json!(7);
    let mut third = status.clone();
    third["id"] = json!(3);
    let greeting = vec![fixture("responses", HelloParams::NAME)];
    // It answers the second call only after the third.
    let address = scripted(vec![greeting, vec![], vec![late, third]]);
    let mut client = Client::connect(&address, &hello(), LIMIT).unwrap();
    let short = Duration::from_millis(100);
    let began = Instant::now();
    let given_up = client.call(&StatusParams {}, short);
    assert_eq!(given_up, Err(CallError::TimedOut));
    assert_eq!(client.news(short), Ok(None));
    assert!(began.elapsed() >= 2 * short);
    let answer = client.call(&StatusParams {}, LIMIT).unwrap();
    assert_eq!(json!(answer), status["result"]);
}

#[test]
fn news_that_is_there_needs_no_wait() {
    let fake = Fake::start(|_| {});
    let mut client = fake.client();
    assert_eq!(client.news(Duration::ZERO), Ok(None));
    fake.tell(saved());
    let began = Instant::now();
    let mut news = None;
    while news.is_none() && began.elapsed() < LIMIT {
        thread::sleep(Duration::from_millis(10));
        news = client.news(Duration::ZERO).unwrap();
    }
    assert_eq!(news, Some(saved()));
}

#[test]
fn a_client_says_when_the_engine_talks_nonsense() {
    let nonsense = [
        json!({"jsonrpc": "2.0", "id": 1, "result": {"protocol": "new"}}),
        json!({"jsonrpc": "2.0", "method": "clip.saved", "params": {}}),
        json!("hello"),
    ];
    for message in nonsense {
        let address = scripted(vec![vec![message]]);
        let refused = Client::connect(&address, &hello(), LIMIT).map(drop);
        assert!(matches!(refused, Err(CallError::Other(_))), "{refused:?}");
    }
}
