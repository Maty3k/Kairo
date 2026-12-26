// SPDX-License-Identifier: GPL-3.0-or-later
//! The mock's Unix socket (M1 contract): `kairo-engine.sock` in the per-user temp folder, which
//! only its owner can use, framed like the engine's pipe. Each connection gets a thread, at most
//! [`MAX_CLIENTS`] at once, until a client calls `engine.shutdown`. One more thread sends the
//! notifications, every [`TICK`].

use std::fmt;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use kairo_core::rpc::{self, Response, RpcError};
use kairo_rpc::Notification;
use serde_json::Value;

use crate::protocol::{Engine, Outcome, Session, lock};

/// The socket's file name.
pub const SOCKET_NAME: &str = "kairo-engine.sock";
/// The most connections served at once, as many as the engine pipe's instances.
pub const MAX_CLIENTS: usize = 8;
/// How long after one round of notifications the next one goes out: `buffer.status` may come at
/// most twice a second.
const TICK: Duration = Duration::from_millis(500);
/// How long a client that doesn't read can hold up the others before the mock hangs up on it.
const PATIENCE: Duration = Duration::from_secs(1);

/// Where the mock listens unless told otherwise: the per-user temp folder (`$TMPDIR` on the
/// Mac), as the UI's engine client expects.
pub fn default_socket_path() -> PathBuf {
    std::env::temp_dir().join(SOCKET_NAME)
}

/// Why the mock can't serve.
#[derive(Debug)]
pub enum ServeError {
    /// Another engine already answers on the socket.
    AlreadyRunning,
    /// Something other than a socket is at the socket's path; the mock leaves it alone.
    NotASocket,
    /// The system refused.
    Io(io::Error),
}

impl fmt::Display for ServeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning => write!(f, "another engine already answers on the socket"),
            Self::NotASocket => write!(f, "something other than a socket is at the socket's path"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ServeError {}

/// A bound socket, ready to serve.
#[derive(Debug)]
pub struct Server {
    listener: UnixListener,
    socket: Socket,
}

/// The socket file this mock made, known by device and inode as well as by path, so the mock
/// never removes a file that has since become another's.
#[derive(Debug, Clone)]
struct Socket {
    path: PathBuf,
    id: (u64, u64),
}

impl Socket {
    /// Removes the socket file, if it is still this mock's.
    fn release(&self) {
        let ours = fs::symlink_metadata(&self.path)
            .is_ok_and(|metadata| (metadata.dev(), metadata.ino()) == self.id);
        if ours {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// What every connection shares.
#[derive(Debug)]
struct Shared {
    engine: Engine,
    socket: Socket,
    /// The open connections.
    clients: Mutex<Vec<Arc<Client>>>,
    /// Tells [`Server::run`] to return: `Ok` after `engine.shutdown`.
    finish: Sender<Result<(), ServeError>>,
}

impl Shared {
    /// Sends the clients what they want of the news. The list stays locked until all have it, so
    /// the last round at a shutdown can't overtake another one.
    fn tell(&self, news: fn(&Engine) -> Vec<Notification>) {
        let clients = lock(&self.clients);
        let news = news(&self.engine);
        for client in clients.iter() {
            let mut session = lock(&client.session);
            for notification in &news {
                if session.as_ref().is_some_and(|s| s.wants(notification)) {
                    client.send(&mut session, &notification.to_bytes());
                }
            }
        }
    }
}

/// A connection. Whoever writes to it holds its session, so that frames never mix, and the answer
/// to a `clip.save` is out before the news of that save.
#[derive(Debug)]
struct Client {
    stream: UnixStream,
    /// `None` once a write has failed: half a frame may be out, so no other can follow.
    session: Mutex<Option<Session>>,
}

impl Client {
    fn new(stream: UnixStream) -> Self {
        // It can fail if the client has gone already.
        let _ = stream.set_write_timeout(Some(PATIENCE));
        Self {
            stream,
            session: Mutex::new(Some(Session::default())),
        }
    }

    /// Sends a message, for whoever holds the session.
    fn send(&self, session: &mut Option<Session>, message: &[u8]) {
        if rpc::write_frame(&mut &self.stream, message).is_err() {
            *session = None;
        }
    }
}

/// One of the [`MAX_CLIENTS`] places, given back when its connection ends.
struct Place {
    client: Arc<Client>,
    shared: Arc<Shared>,
}

impl Drop for Place {
    fn drop(&mut self) {
        lock(&self.shared.clients).retain(|client| !Arc::ptr_eq(client, &self.client));
    }
}

impl Server {
    /// Binds the socket at `path`. A socket left behind by a mock that didn't shut down is
    /// replaced; a live engine, or anything that isn't a socket, is left alone.
    pub fn bind(path: &Path) -> Result<Self, ServeError> {
        let _turn = take_turn(path);
        // Look before binding: on the Mac, bind(2) follows a symlink.
        if let Ok(metadata) = fs::symlink_metadata(path) {
            if !metadata.file_type().is_socket() {
                return Err(ServeError::NotASocket);
            }
            if UnixStream::connect(path).is_ok() {
                return Err(ServeError::AlreadyRunning);
            }
            fs::remove_file(path).map_err(ServeError::Io)?;
        }
        let listener = UnixListener::bind(path).map_err(ServeError::Io)?;
        // The per-user temp folder is private already; the socket is made so too.
        let made = fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .and_then(|()| fs::symlink_metadata(path));
        match made {
            Ok(metadata) => Ok(Self {
                listener,
                socket: Socket {
                    path: path.to_owned(),
                    id: (metadata.dev(), metadata.ino()),
                },
            }),
            Err(error) => {
                let _ = fs::remove_file(path);
                Err(ServeError::Io(error))
            }
        }
    }

    /// Serves until a client calls `engine.shutdown`. The socket file is gone before that call
    /// is answered, so a new mock can start at once; connections still open are left to end
    /// with the process.
    pub fn run(self, engine: Engine) -> Result<(), ServeError> {
        let Self { listener, socket } = self;
        let (finish, finished) = mpsc::channel();
        let shared = Arc::new(Shared {
            engine,
            socket,
            clients: Mutex::default(),
            finish,
        });
        // Accepting has a thread of its own, so a shutdown needn't wake it.
        let (accepting, notifying) = (Arc::clone(&shared), Arc::clone(&shared));
        let started = start_thread("mock-accept", move || {
            let result = accept(&listener, &accepting);
            let _ = accepting.finish.send(result);
        })
        .and_then(|()| start_thread("mock-notify", move || notify(&notifying)));
        let result = match started {
            Ok(()) => finished.recv().unwrap_or(Ok(())),
            Err(error) => Err(ServeError::Io(error)),
        };
        shared.socket.release();
        result
    }
}

/// Holds a lock on the socket's folder, where the system allows one, until it is dropped.
/// Mocks starting together then take turns, so none mistakes another's new socket for a stale
/// one.
fn take_turn(path: &Path) -> Option<File> {
    let folder = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let folder = File::open(folder).ok()?;
    folder.lock().ok()?;
    Some(folder)
}

/// Starts a thread that ends by itself, or with the process.
fn start_thread(name: &str, work: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let thread = thread::Builder::new().name(name.to_owned());
    thread.spawn(work).map(drop)
}

/// Accepts connections until the listener fails.
fn accept(listener: &UnixListener, shared: &Arc<Shared>) -> Result<(), ServeError> {
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::Interrupted | ErrorKind::ConnectionAborted
                ) =>
            {
                continue;
            }
            Err(error) => return Err(ServeError::Io(error)),
        };
        // Over the limit, the connection is closed at once.
        let mut clients = lock(&shared.clients);
        if clients.len() >= MAX_CLIENTS {
            continue;
        }
        let place = Place {
            client: Arc::new(Client::new(stream)),
            shared: Arc::clone(shared),
        };
        clients.push(Arc::clone(&place.client));
        drop(clients);
        // If no thread can start, the connection and its place are dropped.
        let _ = start_thread("mock-session", move || serve(&place.client, &place.shared));
    }
    Ok(())
}

/// Tells the clients what is new, every [`TICK`].
fn notify(shared: &Shared) -> ! {
    loop {
        thread::sleep(TICK);
        shared.tell(Engine::news);
    }
}

/// Answers one connection's frames until it closes or shuts the mock down, which first lets the
/// saves in flight end.
fn serve(client: &Client, shared: &Shared) {
    loop {
        let read = rpc::read_frame(&mut &client.stream);
        let mut held = lock(&client.session);
        let Some(session) = held.as_mut() else { return };
        let payload = match read {
            Ok(Some(payload)) => payload,
            Ok(None) => return,
            Err(error) => {
                // A frame over 1 MiB: say so, then hang up, since the stream can't be read on.
                if error.kind() == ErrorKind::InvalidData {
                    let error = RpcError::new(rpc::INVALID_REQUEST, "frame larger than 1 MiB");
                    let reply = Response::failure(Value::Null, error);
                    client.send(&mut held, &reply.to_bytes());
                }
                return;
            }
        };
        match session.handle(&shared.engine, &payload) {
            Outcome::Nothing => {}
            Outcome::Reply(reply) => client.send(&mut held, &reply.to_bytes()),
            Outcome::Shutdown(reply) => {
                shared.socket.release();
                client.send(&mut held, &reply.to_bytes());
                drop(held);
                shared.tell(Engine::finish_saves);
                let _ = shared.finish.send(Ok(()));
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread::JoinHandle;
    use std::time::Instant;

    use kairo_core::rpc::Incoming;
    use kairo_rpc::{
        ClipSaveParams, HelloParams, Method, NOT_READY, PROTOCOL, ShutdownParams, StatusParams,
        Topic,
    };
    use serde_json::json;

    use super::*;

    /// A socket path of its own for each test, short enough for `sun_path`.
    fn socket_path() -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!("kairo-mock-{}-{n}.sock", std::process::id()))
    }

    fn serve_at(path: &Path) -> JoinHandle<Result<(), ServeError>> {
        let server = Server::bind(path).unwrap();
        thread::spawn(move || server.run(Engine::new(false)))
    }

    fn start() -> (PathBuf, JoinHandle<Result<(), ServeError>>) {
        let path = socket_path();
        let server = serve_at(&path);
        (path, server)
    }

    fn connect(path: &Path) -> UnixStream {
        let stream = UnixStream::connect(path).unwrap();
        // macOS refuses socket options once the mock has closed the connection, as it does
        // over the limit; reads then end at once, so no timeout is needed there.
        if let Err(error) = stream.set_read_timeout(Some(Duration::from_secs(5))) {
            assert_eq!(error.kind(), ErrorKind::InvalidInput, "{error}");
        }
        stream
    }

    /// The next frame.
    fn read(stream: &mut UnixStream) -> Vec<u8> {
        rpc::read_frame(stream).unwrap().unwrap()
    }

    /// The next frame, which has to be a notification.
    fn notification(stream: &mut UnixStream) -> Notification {
        let frame = read(stream);
        let Ok(Incoming::Notification { method, params }) = rpc::parse_incoming(&frame) else {
            panic!("not a notification: {}", String::from_utf8_lossy(&frame));
        };
        Notification::parse(&method, params).unwrap().unwrap()
    }

    /// Calls a method. The next frame has to be the answer.
    fn call<M: Method>(stream: &mut UnixStream, params: &M) -> Result<M::Result, RpcError> {
        rpc::write_frame(stream, &params.request(1)).unwrap();
        let response: Response = serde_json::from_slice(&read(stream)).unwrap();
        assert_eq!(response.id, json!(1));
        response
            .into_result()
            .map(|result| serde_json::from_value(result).unwrap())
    }

    fn hello_params(topics: &[Topic]) -> HelloParams {
        HelloParams {
            protocol: PROTOCOL,
            client: None,
            topics: Some(topics.to_vec()),
        }
    }

    fn hello(stream: &mut UnixStream) {
        call(stream, &hello_params(&[])).unwrap();
    }

    fn save(length_s: u32) -> ClipSaveParams {
        ClipSaveParams {
            length_s: Some(length_s),
            ..ClipSaveParams::default()
        }
    }

    fn shut_down_through(stream: &mut UnixStream, server: JoinHandle<Result<(), ServeError>>) {
        call(stream, &ShutdownParams::default()).unwrap();
        server.join().unwrap().unwrap();
    }

    fn shut_down(path: &Path, server: JoinHandle<Result<(), ServeError>>) {
        shut_down_through(&mut connect(path), server);
        assert!(!path.exists());
    }

    #[test]
    fn serves_the_handshake_then_shuts_down() {
        let (path, server) = start();
        let mut stream = connect(&path);
        let result = call(&mut stream, &hello_params(&[])).unwrap();
        assert_eq!(result.protocol, PROTOCOL);
        assert_eq!(result.engine.pid, std::process::id());
        shut_down(&path, server);
        // New connections find no socket; the first one is left to end on its own.
        assert!(UnixStream::connect(&path).is_err());
    }

    #[test]
    fn only_its_owner_can_use_the_socket() {
        let (path, server) = start();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        shut_down(&path, server);
    }

    #[test]
    fn connections_have_their_own_handshake() {
        let (path, server) = start();
        let (mut first, mut second) = (connect(&path), connect(&path));
        hello(&mut first);
        let early = call(&mut second, &StatusParams {}).unwrap_err();
        assert_eq!(early.code, NOT_READY);
        assert!(call(&mut first, &StatusParams {}).is_ok());
        shut_down(&path, server);
    }

    #[test]
    fn everyone_who_said_hello_hears_of_a_save_after_its_answer() {
        let (path, server) = start();
        let [mut saver, mut other, mut silent] = [(); 3].map(|()| connect(&path));
        hello(&mut saver);
        hello(&mut other);
        for _ in 0..3 {
            let job = call(&mut saver, &save(10)).unwrap();
            for stream in [&mut saver, &mut other] {
                let Notification::ClipSaved(clip) = notification(stream) else {
                    panic!("expected clip.saved");
                };
                assert_eq!(clip.job_id, job.job_id);
            }
        }
        // The next thing the one without a hello gets is the answer to it.
        hello(&mut silent);
        shut_down(&path, server);
    }

    #[test]
    fn a_shutdown_lets_the_saves_in_flight_end() {
        let (path, server) = start();
        let mut stream = connect(&path);
        hello(&mut stream);
        let jobs = [(); 2].map(|()| call(&mut stream, &save(10)).unwrap().job_id);
        shut_down_through(&mut stream, server);
        for job in jobs {
            let Notification::ClipSaved(clip) = notification(&mut stream) else {
                panic!("expected clip.saved");
            };
            assert_eq!(clip.job_id, job);
        }
    }

    #[test]
    fn the_buffers_state_comes_at_most_twice_a_second_to_those_who_asked() {
        let (path, server) = start();
        let (mut asked, mut other) = (connect(&path), connect(&path));
        call(&mut asked, &hello_params(&[Topic::BufferStatus])).unwrap();
        hello(&mut other);
        // By the mock's own clock, however late the test reads.
        let buffered = [(); 3].map(|()| match notification(&mut asked) {
            Notification::BufferStatus(buffer) => buffer.buffered_ms,
            other => panic!("expected buffer.status, got {other:?}"),
        });
        for pair in buffered.windows(2) {
            assert!(pair[1] - pair[0] >= 499, "{buffered:?}");
        }
        // Nothing has come to the other one meanwhile.
        assert!(call(&mut other, &StatusParams {}).is_ok());
        shut_down(&path, server);
    }

    #[test]
    fn a_client_that_does_not_read_holds_nobody_up_for_long() {
        let (path, server) = start();
        let (mut stuck, mut other) = (connect(&path), connect(&path));
        hello(&mut other);
        // Answers to these fill the socket, and nobody reads them.
        let status = StatusParams {}.request(1);
        rpc::write_frame(&mut stuck, &hello_params(&[]).request(1)).unwrap();
        stuck
            .set_write_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        while rpc::write_frame(&mut stuck, &status).is_ok() {}
        let job = call(&mut other, &save(10)).unwrap();
        let Notification::ClipSaved(clip) = notification(&mut other) else {
            panic!("expected clip.saved");
        };
        assert_eq!(clip.job_id, job.job_id);
        shut_down(&path, server);
    }

    #[test]
    fn replaces_a_stale_socket_but_not_a_live_engine_or_another_file() {
        // A socket left behind by a mock that was killed.
        let path = socket_path();
        drop(UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        let server = Server::bind(&path).unwrap();
        // A live engine is left alone.
        assert!(matches!(
            Server::bind(&path),
            Err(ServeError::AlreadyRunning)
        ));
        drop(server);
        fs::remove_file(&path).unwrap();
        // So is a file that isn't a socket.
        fs::write(&path, "keep me").unwrap();
        assert!(matches!(Server::bind(&path), Err(ServeError::NotASocket)));
        assert_eq!(fs::read_to_string(&path).unwrap(), "keep me");
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn leaves_a_symlink_alone_even_a_dangling_one() {
        // On the Mac, bind(2) would follow the link and make the socket at its target.
        let (path, target) = (socket_path(), socket_path());
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let bound = Server::bind(&path);
        let target_made = fs::symlink_metadata(&target).is_ok();
        let _ = fs::remove_file(&target);
        assert!(matches!(bound, Err(ServeError::NotASocket)), "{bound:?}");
        assert!(!target_made);
        assert!(
            fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn mocks_starting_together_take_turns() {
        // Over a stale socket, exactly one binds, and the others find it answering.
        for _ in 0..20 {
            let path = socket_path();
            drop(UnixListener::bind(&path).unwrap());
            let barrier = Arc::new(Barrier::new(4));
            let starts: Vec<_> = (0..4)
                .map(|_| {
                    let (path, barrier) = (path.clone(), Arc::clone(&barrier));
                    thread::spawn(move || {
                        barrier.wait();
                        Server::bind(&path)
                    })
                })
                .collect();
            let results: Vec<_> = starts.into_iter().map(|t| t.join().unwrap()).collect();
            assert_eq!(results.iter().filter(|bound| bound.is_ok()).count(), 1);
            let mut refused = results.iter().filter_map(|bound| bound.as_ref().err());
            assert!(refused.all(|error| matches!(error, ServeError::AlreadyRunning)));
            drop(results);
            fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn a_new_mock_can_start_as_soon_as_shutdown_is_answered() {
        let (path, server) = start();
        let mut stream = connect(&path);
        call(&mut stream, &ShutdownParams::default()).unwrap();
        let next = Server::bind(&path);
        assert!(next.is_ok(), "{next:?}");
        server.join().unwrap().unwrap();
        drop(next);
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn the_connection_frees_the_socket_before_it_answers_a_shutdown() {
        // One connection's handler on its own, with no `run` that could remove the file later.
        let path = socket_path();
        let server = Server::bind(&path).unwrap();
        let (finish, finished) = mpsc::channel();
        let shared = Shared {
            engine: Engine::new(false),
            socket: server.socket.clone(),
            clients: Mutex::default(),
            finish,
        };
        let (mut client, mock_end) = UnixStream::pair().unwrap();
        thread::spawn(move || serve(&Client::new(mock_end), &shared));
        call(&mut client, &ShutdownParams::default()).unwrap();
        assert!(!path.exists());
        assert!(matches!(finished.recv(), Ok(Ok(()))));
    }

    #[test]
    fn shuts_down_even_when_its_socket_file_is_gone() {
        let (path, server) = start();
        let mut stream = connect(&path);
        fs::remove_file(&path).unwrap();
        shut_down_through(&mut stream, server);
    }

    #[test]
    fn never_removes_a_socket_that_is_no_longer_its_own() {
        let (path, first) = start();
        let mut stream = connect(&path);
        // Another mock takes over the path while the first still serves a client.
        fs::remove_file(&path).unwrap();
        let second = serve_at(&path);
        shut_down_through(&mut stream, first);
        assert!(path.exists());
        hello(&mut connect(&path));
        shut_down(&path, second);
    }

    #[test]
    fn a_frame_over_one_mebibyte_gets_an_error_and_a_hang_up() {
        let (path, server) = start();
        let mut stream = connect(&path);
        let length = u32::try_from(rpc::MAX_FRAME_LEN + 1).unwrap();
        stream.write_all(&length.to_be_bytes()).unwrap();
        let frame = rpc::read_frame(&mut stream).unwrap().unwrap();
        let reply: Response = serde_json::from_slice(&frame).unwrap();
        assert_eq!(reply.id, Value::Null);
        assert_eq!(reply.into_result().unwrap_err().code, rpc::INVALID_REQUEST);
        assert_eq!(rpc::read_frame(&mut stream).unwrap(), None);
        shut_down(&path, server);
    }

    #[test]
    fn serves_at_most_eight_connections_at_once() {
        let (path, server) = start();
        let mut open: Vec<UnixStream> = (0..MAX_CLIENTS).map(|_| connect(&path)).collect();
        for stream in &mut open {
            hello(stream);
        }
        // The ninth is closed without an answer.
        let mut ninth = connect(&path);
        let _ = rpc::write_frame(&mut ninth, &hello_params(&[]).request(1));
        assert!(!matches!(rpc::read_frame(&mut ninth), Ok(Some(_))));
        // Once one closes, its place is free again.
        drop(open.pop());
        let began = Instant::now();
        let mut next = loop {
            let mut next = connect(&path);
            if rpc::write_frame(&mut next, &hello_params(&[]).request(1)).is_ok()
                && matches!(rpc::read_frame(&mut next), Ok(Some(_)))
            {
                break next;
            }
            assert!(
                began.elapsed() < Duration::from_secs(5),
                "no place came free"
            );
            thread::sleep(Duration::from_millis(20));
        };
        // Every place is taken again, so shut down through one of them.
        shut_down_through(&mut next, server);
        assert!(!path.exists());
    }
}
