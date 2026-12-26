// SPDX-License-Identifier: GPL-3.0-or-later
//! The engine's end of the pipe: eight places, and at each one client after another.

use std::future::{self, Future};
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kairo_core::rpc::{self, Response, RpcError};
use kairo_rpc::{EngineInfo, Notification};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::broadcast::{self, Receiver, Sender};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};

use crate::Service;
use crate::platform::{self, Place};
use crate::session::{Engine, Session};
use crate::wire::Wire;

/// How many clients there can be at once.
const PLACES: usize = 8;
/// How much news can wait for a client.
const WAITING: usize = 256;
/// How long the server waits for a client that doesn't read.
pub const PATIENCE: Duration = Duration::from_secs(2);
/// How long a place rests when it couldn't wait for a client.
const REST: Duration = Duration::from_millis(100);

/// The engine's end of the pipe, on a thread of its own. It serves 8 clients at once, and one more
/// waits until a place is free. A client keeps its place until it goes, even if it says nothing.
///
/// **A client that doesn't read** holds up nobody else. Windows keeps 64 KiB for it, and 256 pieces
/// of news can wait here. When a message has found no room for 2 s, or more news than that waits,
/// the server hangs up. The client may come back.
///
/// Dropping the server is like [`Server::close`], but doesn't wait for the end.
pub struct Server {
    news: Sender<Notification>,
    thread: JoinHandle<()>,
    patience: Duration,
}

impl Server {
    /// Starts to listen at an address, such as [`crate::address`]. Fails if somebody already does.
    pub fn start(address: &str, engine: EngineInfo, service: Arc<dyn Service>) -> io::Result<Self> {
        let engine = Engine {
            info: engine,
            service,
            patience: PATIENCE,
        };
        Self::start_on(&mut Builder::new_current_thread(), address, engine)
    }

    /// The same, but the caller says how patient it is and what its threads are like.
    pub(crate) fn start_on(
        runtime: &mut Builder,
        address: &str,
        engine: Engine,
    ) -> io::Result<Self> {
        let runtime = runtime.enable_io().enable_time().build()?;
        let patience = engine.patience;
        let places = {
            let _inside = runtime.enter();
            platform::places(address, PLACES)?
        };
        let (news, told) = broadcast::channel(WAITING);
        let address = address.to_owned();
        let thread = thread::Builder::new()
            .name("kairo-pipe".to_owned())
            .spawn(move || run(runtime, &address, places, engine, told))?;
        Ok(Self {
            news,
            thread,
            patience,
        })
    }

    /// Tells the news to every client that gets such news. It never waits. Any thread may call it,
    /// also from inside a call to [`Service`]: the answer to that call goes out first.
    pub fn tell(&self, news: Notification) {
        // It fails when the thread has ended, and nobody listens any more.
        let _ = self.news.send(news);
    }

    /// Sends what is still waiting, hangs up and ends the thread. This takes as long as the
    /// clients need to read it, and at most about 2 s. Then the address is free.
    ///
    /// It also waits for a call to [`Service`] that is running, but not more than 5 s in all: the
    /// engine can end even if a call hangs. The thread and the address then stay until that call
    /// returns or the program ends. Don't call this from inside one, which would wait for itself.
    pub fn close(self) {
        drop(self.news);
        // Once for clients that don't read, and the rest for all that ends after them.
        let limit = 2 * self.patience + Duration::from_secs(1);
        let began = Instant::now();
        while !self.thread.is_finished() && began.elapsed() < limit {
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// The thread. `told` closes with the server, after the last news.
fn run(
    runtime: Runtime,
    address: &str,
    places: Vec<Place>,
    engine: Engine,
    mut told: Receiver<Notification>,
) {
    let engine = Arc::new(engine);
    let patience = engine.patience;
    runtime.block_on(async {
        let mut kept = JoinSet::new();
        for place in places {
            kept.spawn(keep(place, Arc::clone(&engine), told.resubscribe()));
        }
        closed(&mut told).await;
        let all = async { while kept.join_next().await.is_some() {} };
        let _ = timeout(patience, all).await;
        // Whoever is left doesn't read.
        kept.shutdown().await;
        // A client that comes or goes right now can leave a place open until the runtime hears of
        // it, and for good if the runtime ends first (measured on a busy machine: after 18 of
        // 12,000 closings). So this tries the address until nobody has it.
        let _ = timeout(patience, platform::connect(address)).await;
    });
    // With a limit, because a drop waits as long as the thread of a `Place::finish` does.
    runtime.shutdown_timeout(patience);
}

/// Serves one client after another until the server closes.
async fn keep(mut place: Place, engine: Arc<Engine>, mut news: Receiver<Notification>) {
    loop {
        match either(closed(&mut news), place.next()).await {
            Either::First(()) => return,
            Either::Second(Ok(client)) => {
                caught(serve(client, &engine, &mut news)).await;
                caught(place.finish(engine.patience)).await;
                place.hang_up();
            }
            Either::Second(Err(_)) => sleep(REST).await,
        }
    }
}

/// Does something for one client. If it panics, that client's turn is over, and the place stays.
/// Without this, nobody would get in after eight of them, and another program could take the
/// address. One that panics is `spawn_blocking`, when Windows has no thread for it.
async fn caught(work: impl Future<Output = ()>) {
    let mut work = pin!(work);
    future::poll_fn(|context| {
        let polled = panic::catch_unwind(AssertUnwindSafe(|| work.as_mut().poll(context)));
        polled.unwrap_or(Poll::Ready(()))
    })
    .await;
}

/// Waits until the server closes. News from before a client's time is not for it.
async fn closed(news: &mut Receiver<Notification>) {
    while !matches!(news.recv().await, Err(RecvError::Closed)) {}
}

/// Answers a client and tells it the news, until it leaves, has to go or the server closes. It does
/// one thing at a time: a call's answer is out before it looks for the news that the call caused.
async fn serve<S>(stream: S, engine: &Engine, news: &mut Receiver<Notification>)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut wire = Wire::new(stream);
    let mut session = Session::default();
    loop {
        let message = match either(news.recv(), wire.next()).await {
            Either::First(Ok(news)) => session.wants(&news).then(|| news.to_bytes()),
            // It got the last news before the server closed, or is too far behind.
            Either::First(Err(RecvError::Closed | RecvError::Lagged(_))) => return,
            Either::Second(Ok(Some(message))) => {
                let answer = session.answer(engine, &message);
                answer.map(|answer| answer.to_bytes())
            }
            Either::Second(Err(error)) if error.kind() == io::ErrorKind::InvalidData => {
                let error = RpcError::new(rpc::INVALID_REQUEST, error.to_string());
                let answer = Response::failure(Value::Null, error).to_bytes();
                let _ = timeout(engine.patience, wire.send(&answer)).await;
                return;
            }
            Either::Second(Ok(None) | Err(_)) => return,
        };
        if let Some(message) = message {
            let sent = timeout(engine.patience, wire.send(&message)).await;
            if !matches!(sent, Ok(Ok(()))) {
                return;
            }
        }
    }
}

/// What [`either`] waited for.
enum Either<A, B> {
    First(A),
    Second(B),
}

/// Waits for whichever is ready first, or for the first if both are, and drops the other.
async fn either<A: Future, B: Future>(a: A, b: B) -> Either<A::Output, B::Output> {
    let (mut a, mut b) = (pin!(a), pin!(b));
    future::poll_fn(|context| match a.as_mut().poll(context) {
        Poll::Ready(a) => Poll::Ready(Either::First(a)),
        Poll::Pending => b.as_mut().poll(context).map(Either::Second),
    })
    .await
}
