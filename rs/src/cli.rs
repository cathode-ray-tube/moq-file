use anyhow::{bail, Result};
use clap::{ArgAction, Parser, Subcommand};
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
        /// Sign the output using ed25519, mldsa44, mldsa65, or mldsa87.
        #[arg(long, value_name = "ALGORITHM")]
        signing_algorithm: Option<String>,
        /// A 64-character hex seed or path to a labeled seed file.
        #[arg(long, requires = "signing_algorithm", value_name = "SEED_OR_FILE")]
        signing_seed: Option<String>,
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
        /// Verify section hashes and any signature.
        #[arg(long, default_value_t = true, action = ArgAction::Set)]
        verify: bool,
        /// Trusted public key as hexadecimal bytes.
        #[arg(long, value_name = "HEX", requires = "verify")]
        public_key: Option<String>,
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
            signing_algorithm,
            signing_seed,
        } => {
            if signing_seed.is_some() && signing_algorithm.is_none() {
                bail!("--signing-seed requires --signing-algorithm");
            }

            record(RecordOptions {
                relay_url,
                broadcast_name,
                output,
                include_tracks,
                exclude_tracks,
                signing_algorithm,
                signing_seed,
            })
            .await
        }
        Command::Replay {
            relay_url,
            file,
            broadcast_name,
            include_tracks,
            exclude_tracks,
            verify,
            public_key,
        } => {
            if !verify && public_key.is_some() {
                bail!("--public-key cannot be used when --verify is false");
            }

            replay(ReplayOptions {
                relay_url,
                file,
                broadcast_name,
                include_tracks,
                exclude_tracks,
                verify,
                public_key,
            })
            .await
        }
    }
}
