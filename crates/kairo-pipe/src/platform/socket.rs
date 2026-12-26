// SPDX-License-Identifier: GPL-3.0-or-later
//! The stand-in on the Mac and Linux: a Unix socket. Clients find `kairo-mock-engine` there, and a
//! `Server` on one is for tests, so that they run where most of the work happens.

use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::{UnixListener, UnixStream};

/// A client's end of a connection.
pub type Connection = UnixStream;

/// Where the engine listens: here `kairo-mock-engine`'s socket, in this user's temp folder.
pub fn address() -> io::Result<String> {
    let socket = env::temp_dir().join("kairo-engine.sock").into_os_string();
    let socket = socket.into_string();
    socket.map_err(|_| io::Error::other("the temp folder's name isn't valid Unicode"))
}

struct Socket {
    listener: UnixListener,
    path: PathBuf,
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// A place for one client after another. A client that finds none free waits in the socket's queue.
pub struct Place {
    socket: Arc<Socket>,
    client: Option<UnixStream>,
}

/// The places of a new socket. Fails if there is anything at its path.
pub fn places(address: &str, count: usize) -> io::Result<Vec<Place>> {
    let socket = Arc::new(Socket {
        listener: UnixListener::bind(address)?,
        path: address.into(),
    });
    let place = |_| Place {
        socket: Arc::clone(&socket),
        client: None,
    };
    Ok((0..count).map(place).collect())
}

impl Place {
    /// Waits for the next client.
    pub async fn next(&mut self) -> io::Result<&mut UnixStream> {
        let (client, _) = self.socket.listener.accept().await?;
        Ok(self.client.insert(client))
    }

    /// Nothing to wait for: a client can read what it hasn't even after the end.
    pub async fn finish(&self, _limit: Duration) {}

    /// Ends the connection.
    pub fn hang_up(&mut self) {
        self.client = None;
    }
}

/// Opens a connection. It tries again when a server ends first, so it needs a time limit.
pub async fn connect(address: &str) -> io::Result<UnixStream> {
    loop {
        match UnixStream::connect(address).await {
            // Linux says this to a client that still waited in the queue of a server that ended
            // (net/unix/af_unix.c, unix_release_sock). The next try finds nobody.
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {}
            opened => return opened,
        }
    }
}
