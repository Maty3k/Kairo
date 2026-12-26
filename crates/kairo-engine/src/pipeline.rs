// SPDX-License-Identifier: GPL-3.0-or-later
//! The recorder as the control side sees it: what it can be asked, and what it tells. The hotkey
//! and the pipe only know this, so a later version can move the recorder into a second process.

use kairo_rpc::{BufferStatus, ClipFailed, ClipSaved, EngineStatus};

/// The recorder. Nothing here waits: the hotkey's thread calls it.
pub trait Pipeline: Send + Sync {
    /// Starts to save the last `seconds` before `pressed_hns`, QPC time in 100 ns. It ends in
    /// exactly one [`News::Saved`] or [`News::Failed`] with this `job_id`.
    fn save(&self, job_id: String, seconds: u32, pressed_hns: i64);

    /// What it is doing.
    fn status(&self) -> EngineStatus;

    /// Puts recording on hold for this reason, or takes the reason away. It records while there is
    /// none.
    fn hold(&self, why: Hold, on: bool);

    /// Stops recording and finishes the saves it has begun. [`News::Stopped`] is the last news.
    fn stop(&self);
}

/// Why recording is on hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// The PC is locked.
    Locked,
    /// The screens are off.
    DisplayOff,
}

/// What the recorder tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum News {
    /// It does something else now.
    Status(EngineStatus),
    /// How full the replay buffer is, at most twice a second.
    Buffer(BufferStatus),
    /// A save gave a clip.
    Saved(ClipSaved),
    /// A save gave no clip.
    Failed(ClipFailed),
    /// It has stopped, and every save has ended.
    Stopped,
}
