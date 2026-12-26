// SPDX-License-Identifier: GPL-3.0-or-later
//! What the calls, answers and notifications carry. The comments on the types are part of the
//! contract: they go into the TypeScript and the JSON Schema.
//!
//! For all of them:
//! - An optional field may be missing or null, and both mean the same. Rust leaves it out.
//! - An enum value this version doesn't know reads as `Unknown`. Nobody sends `Unknown`.
//! - An integer stays below 2^53, since JavaScript's numbers aren't exact above that.
//! - Nothing holds a path, a window's title or a typed key.

use kairo_core::ring::MAX_CLIP_SECONDS;
use kairo_core::rpc::{INVALID_PARAMS, RpcError};
use serde::{Deserialize, Serialize};

#[cfg(test)]
use {schemars::JsonSchema, ts_rs::TS};

/// A version of the contract. Two programs can talk when their `major` is the same: within one
/// `major`, versions only add.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema))]
pub struct ProtocolVersion {
    /// Goes up when something is changed or taken away.
    pub major: u32,
    /// Goes up when something is added.
    pub minor: u32,
}

/// The version of the contract in this crate.
pub const PROTOCOL: ProtocolVersion = ProtocolVersion { major: 0, minor: 1 };

/// Nothing yet. Later versions may add fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema))]
pub struct Empty {}

/// What `engine.hello` takes. Only `protocol` is needed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema), ts(optional_fields = nullable))]
#[serde(rename_all = "camelCase")]
pub struct HelloParams {
    /// The version the client speaks.
    pub protocol: ProtocolVersion,
    /// Which program is calling, for the engine's log.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<ClientInfo>,
    /// The notifications to send that a client has to ask for. All others come anyway.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topics: Option<Vec<Topic>>,
}

/// A program that calls the engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    /// Its name, such as `kairo-cli`.
    pub name: String,
    /// Its version.
    pub version: String,
}

/// A notification that a client has to ask for, by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum Topic {
    /// `buffer.status`.
    #[serde(rename = "buffer.status")]
    BufferStatus,
    /// One from a newer version. The engine passes over it.
    #[serde(other)]
    #[cfg_attr(test, ts(skip), schemars(skip))]
    Unknown,
}

/// What `engine.hello` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema), ts(optional_fields = nullable))]
#[serde(rename_all = "camelCase")]
pub struct HelloResult {
    /// The version the engine speaks.
    pub protocol: ProtocolVersion,
    /// The engine itself.
    pub engine: EngineInfo,
    /// What this engine can do that not every engine can. No names are defined yet.
    pub features: Vec<String>,
    /// The safe mode the engine is in after repeated crashes: 1 is the fallback encoder, 2 also
    /// the fallback capture, 3 no recording at all. Missing when all is well.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safe_mode: Option<u32>,
}

/// A running engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct EngineInfo {
    /// `kairo-engine`, or `kairo-mock-engine` for the mock.
    pub name: String,
    /// Its version.
    pub version: String,
    /// Its process id.
    pub pid: u32,
    /// When it started: RFC 3339, in UTC.
    pub started_at: String,
}

/// What `engine.status` takes: nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema))]
pub struct StatusParams {}

/// What `engine.status` answers: what the engine is doing right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema), ts(optional_fields = nullable))]
#[serde(rename_all = "camelCase")]
pub struct EngineStatus {
    /// Whether it is recording.
    pub state: EngineState,
    /// The replay buffer, as in `buffer.status`.
    pub buffer: BufferStatus,
    /// The game it records. Missing when there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub game: Option<Game>,
    /// How many saves have not ended in `clip.saved` or `clip.failed` yet.
    pub saves_in_flight: u32,
    /// The PC is locked, so nothing can be captured.
    pub session_locked: bool,
    /// The PC's screens are on. While they are off, nothing can be captured.
    pub display_on: bool,
}

/// Whether the engine is recording into its replay buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum EngineState {
    /// There is nothing to record: no game is running.
    Idle,
    /// It is recording.
    Recording,
    /// Recording is on hold: the PC is locked, its screens are off, or somebody paused it.
    Paused,
    /// It should be recording and can't: the capture or the encoder doesn't work.
    Failed,
    /// One from a newer version.
    #[serde(other)]
    #[cfg_attr(test, ts(skip), schemars(skip))]
    Unknown,
}

/// A game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct Game {
    /// Its name, as Kairo shows it.
    pub name: String,
}

/// The replay buffer. As the notification `buffer.status` it comes at most twice a second, and
/// only to a client that asked for that topic in `engine.hello`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct BufferStatus {
    /// How long a clip could be if a key were pressed now, in ms. It starts again from 0 after a
    /// pause or a restart of the recording, because a clip never spans one.
    pub buffered_ms: u32,
    /// How much the buffer holds once it is full, in ms.
    pub capacity_ms: u32,
    /// The memory it uses, in bytes.
    pub bytes: u64,
}

/// What `engine.shutdown` takes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema), ts(optional_fields = nullable))]
#[serde(rename_all = "camelCase")]
pub struct ShutdownParams {
    /// Why, for the engine's log, such as `update`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// What `clip.save` takes: either `bindingId` or `lengthS`, and when the key was pressed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema), ts(optional_fields = nullable))]
#[serde(rename_all = "camelCase")]
pub struct ClipSaveParams {
    /// The key binding whose length the clip gets. Error -32004 if there is no such binding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding_id: Option<String>,
    /// The clip's length in whole seconds, from 1 to 300.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, schemars(range(min = 1, max = MAX_CLIP_SECONDS)))]
    pub length_s: Option<u32>,
    /// When the key was pressed, which is where the clip ends however late the call arrives: QPC
    /// time in units of 100 ns, so the counter times 10,000,000 divided by its frequency. Without
    /// it, or if it lies in the future, the clip ends when the engine reads the call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qpc: Option<i64>,
}

/// How long a clip was asked to be ([`ClipSaveParams::length`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipLength<'a> {
    /// As long as this key binding says.
    Binding(&'a str),
    /// This many seconds, from 1 to [`MAX_CLIP_SECONDS`].
    Seconds(u32),
}

impl ClipSaveParams {
    /// The length asked for, or the [`INVALID_PARAMS`] to answer with if the call names none, both
    /// or a length that no clip can have.
    pub fn length(&self) -> Result<ClipLength<'_>, RpcError> {
        match (&self.binding_id, self.length_s) {
            (Some(id), None) => Ok(ClipLength::Binding(id)),
            (None, Some(seconds @ 1..=MAX_CLIP_SECONDS)) => Ok(ClipLength::Seconds(seconds)),
            (None, Some(_)) => Err(RpcError::new(
                INVALID_PARAMS,
                format!("clip.save: lengthS goes from 1 to {MAX_CLIP_SECONDS}"),
            )),
            _ => Err(RpcError::new(
                INVALID_PARAMS,
                "clip.save takes either bindingId or lengthS",
            )),
        }
    }
}

/// A job the engine has begun. A notification with the same `jobId` says how it ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct JobRef {
    /// The job's id. Compare it, and read nothing into it.
    pub job_id: String,
}

/// What `clip.saved` says: the clip's file is complete and has passed its check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema), ts(optional_fields = nullable))]
#[serde(rename_all = "camelCase")]
pub struct ClipSaved {
    /// The id that `clip.save` answered. A save that a key started has one too.
    pub job_id: String,
    /// The clip's id in the library, which stays the same when its file gets another name.
    pub clip_id: String,
    /// Its file's name, without the folder.
    pub file_name: String,
    /// How long it is, in ms. It can be up to a second longer than asked, because it starts on a
    /// keyframe.
    pub duration_ms: u32,
    /// Set exactly when the clip is shorter than asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortened: Option<Shortened>,
    /// The audio tracks where silence stands in for sound that was lost. Usually empty.
    pub missing_sound: Vec<MissingSound>,
}

/// Why a clip is shorter than asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct Shortened {
    /// The length asked for, in ms.
    pub asked_ms: u32,
    /// What made it shorter. If several things did, the one that cost the most.
    pub reason: ShortenedReason,
}

/// What can make a clip shorter than asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum ShortenedReason {
    /// Recording had only just started.
    JustStarted,
    /// Recording had been on hold (the PC locked, its screens off, or paused), and the clip has
    /// only what came after that.
    Paused,
    /// Recording had to start again (another window or picture size, or the graphics driver), and
    /// the clip has only what came after that.
    Restarted,
    /// The buffer's memory limit left no room for more.
    MemoryLimit,
    /// The picture stopped before the clip's end, as when the game closes.
    Stopped,
    /// One from a newer version.
    #[serde(other)]
    #[cfg_attr(test, ts(skip), schemars(skip))]
    Unknown,
}

/// How much sound one audio track lacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct MissingSound {
    /// The track.
    pub track: Track,
    /// How much is missing in all, in ms.
    pub missing_ms: u32,
}

/// A clip's audio tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum Track {
    /// All the others together: the track that players play.
    Mix,
    /// The game.
    Game,
    /// The microphone.
    Mic,
    /// Voice chat.
    VoiceChat,
    /// Every other program.
    EverythingElse,
    /// One from a newer version.
    #[serde(other)]
    #[cfg_attr(test, ts(skip), schemars(skip))]
    Unknown,
}

/// What `clip.failed` says: there is no clip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ClipFailed {
    /// The id that `clip.save` answered. A save that a key started has one too.
    pub job_id: String,
    /// Why, for the program that reads this.
    pub reason: FailedReason,
    /// Why, in English, for a log or a terminal. It never holds a path.
    pub message: String,
}

/// Why a save gave no clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS, JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum FailedReason {
    /// Nothing had been recorded by the time the key was pressed.
    NoFootage,
    /// The disk is full.
    DiskFull,
    /// The file couldn't be written for another reason: the folder is gone, or may not be used.
    CannotWrite,
    /// The file was written twice, and didn't pass its check either time.
    BadFile,
    /// Kairo itself went wrong.
    Internal,
    /// One from a newer version.
    #[serde(other)]
    #[cfg_attr(test, ts(skip), schemars(skip))]
    Unknown,
}
