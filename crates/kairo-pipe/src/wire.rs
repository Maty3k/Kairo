// SPDX-License-Identifier: GPL-3.0-or-later
//! One end of a connection: the contract's frames over a stream of bytes. `kairo_core::rpc` has the
//! same frames for a reader that may block.

use std::collections::VecDeque;
use std::io;
use std::mem;

use kairo_core::rpc::{self, MAX_FRAME_LEN};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The bytes in front of a message, which say how long it is.
const HEADER: usize = 4;

/// Sends and receives messages. Either can be dropped while it waits, as when its time is over: the
/// next one goes on where it stopped, so the frames stay in step.
pub struct Wire<S> {
    stream: S,
    /// What has come and hasn't been handed out: at most one message and what came with its end.
    come: Vec<u8>,
    /// What hasn't gone out yet.
    unsent: VecDeque<u8>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Wire<S> {
    /// A connection on which nothing has been said.
    pub fn new(stream: S) -> Self {
        Self {
            stream,
            come: Vec::new(),
            unsent: VecDeque::new(),
        }
    }

    /// The next message, or `None` once the other end has closed. `InvalidData` is a message longer
    /// than 1 MiB: nothing after it can be read.
    pub async fn next(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            if let Some(message) = self.take()? {
                return Ok(Some(message));
            }
            // It makes room as bytes come in, whatever length the header claims.
            if self.stream.read_buf(&mut self.come).await? == 0 {
                return Ok(None);
            }
        }
    }

    /// The first message, if all of it has come.
    fn take(&mut self) -> io::Result<Option<Vec<u8>>> {
        let Some(header) = self.come.first_chunk::<HEADER>() else {
            return Ok(None);
        };
        let length = usize::try_from(u32::from_be_bytes(*header)).unwrap_or(usize::MAX);
        if length > MAX_FRAME_LEN {
            let why = "a message longer than 1 MiB";
            return Err(io::Error::new(io::ErrorKind::InvalidData, why));
        }
        if self.come.len() < HEADER + length {
            return Ok(None);
        }
        let rest = self.come.split_off(HEADER + length);
        let mut message = mem::replace(&mut self.come, rest);
        message.drain(..HEADER);
        Ok(Some(message))
    }

    /// Sends a message. A named pipe takes it and returns before the other end has read it.
    pub async fn send(&mut self, message: &[u8]) -> io::Result<()> {
        rpc::write_frame(&mut self.unsent, message)?;
        self.stream.write_all_buf(&mut self.unsent).await
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::timeout;

    use super::*;
    use crate::tests::{LIMIT, new_runtime};

    #[test]
    fn the_next_send_finishes_one_that_was_dropped() {
        new_runtime().block_on(async {
            // It has room for 8 bytes until somebody reads.
            let (ours, theirs) = tokio::io::duplex(8);
            let (mut ours, mut theirs) = (Wire::new(ours), Wire::new(theirs));
            let first = timeout(Duration::from_millis(10), ours.send(b"the first"));
            assert!(first.await.is_err());
            let reading = tokio::spawn(async move {
                for expected in ["the first", "the second"] {
                    let message = theirs.next().await.unwrap().unwrap();
                    assert_eq!(message, expected.as_bytes());
                }
            });
            ours.send(b"the second").await.unwrap();
            timeout(LIMIT, reading).await.unwrap().unwrap();
        });
    }
}
