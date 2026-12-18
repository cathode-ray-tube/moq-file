use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

use crate::{record, replay, RecordOptions, ReplayOptions};

#[derive(Parser)]
#[command(name = "moq-file", about = "Record and replay MoQ broadcasts")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Record {
        relay_url: String,
        broadcast_name: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long = "include-track", value_name = "TRACK")]
        include_tracks: Vec<String>,
        #[arg(long = "exclude-track", value_name = "TRACK")]
        exclude_tracks: Vec<String>,
    },
    Replay {
        relay_url: String,
        file: PathBuf,
        /// Defaults to the input file's stem.
        #[arg(long)]
        broadcast_name: Option<String>,
        #[arg(long = "include-track", value_name = "TRACK")]
        include_tracks: Vec<String>,
        #[arg(long = "exclude-track", value_name = "TRACK")]
        exclude_tracks: Vec<String>,
    },
}

pub async fn run() -> Result<()> {
    match Cli::parse().command {
        Command::Record {
            relay_url,
            broadcast_name,
            output,
            include_tracks,
            exclude_tracks,
        } => {
            record(RecordOptions {
                relay_url,
                broadcast_name,
                output,
                include_tracks,
                exclude_tracks,
            })
            .await
        }
        Command::Replay {
            relay_url,
            file,
            broadcast_name,
            include_tracks,
            exclude_tracks,
        } => {
            replay(ReplayOptions {
                relay_url,
                file,
                broadcast_name,
                include_tracks,
                exclude_tracks,
            })
            .await
        }
    }
}
