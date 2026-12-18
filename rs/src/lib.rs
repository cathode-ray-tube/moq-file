pub mod cli;

mod container;
mod format;
mod record;
mod replay;
mod util;

use std::path::PathBuf;

/// Options for recording a MoQ broadcast.
#[derive(Debug, Clone)]
pub struct RecordOptions {
    pub relay_url: String,
    pub broadcast_name: String,
    /// Defaults to `recordings/<hex-encoded-broadcast-name>.moq`.
    pub output: Option<PathBuf>,
    pub include_tracks: Vec<String>,
    pub exclude_tracks: Vec<String>,
}

/// Options for replaying a recording to a MoQ relay.
#[derive(Debug, Clone)]
pub struct ReplayOptions {
    pub relay_url: String,
    pub file: PathBuf,
    /// Defaults to the recording file's stem.
    pub broadcast_name: Option<String>,
    pub include_tracks: Vec<String>,
    pub exclude_tracks: Vec<String>,
}

/// Record a broadcast. Stops on Ctrl-C, finishes the current group, and writes
/// the completed recording to the requested output path.
pub async fn record(options: RecordOptions) -> anyhow::Result<()> {
    record::record_impl(options).await
}

/// Replay a recording to a relay.
pub async fn replay(options: ReplayOptions) -> anyhow::Result<()> {
    replay::replay_impl(options).await
}
