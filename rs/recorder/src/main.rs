// src/main.rs
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

const MAGIC: &[u8; 8] = b"MOQFILE\0";
const VERSION: u16 = 1;

#[derive(Parser)]
#[command(name = "moq-file", about = "Record and package MoQ broadcasts")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Record {
        relay_url: String,
        broadcast_name: String,

        /// Finished recording path. Defaults to <broadcast_name>.moq.
        #[arg(short, long)]
        output: Option<PathBuf>,

        /// Reserved for track filtering; currently parsed but unused.
        #[arg(long = "include-track")]
        include_track: Vec<String>,

        /// Reserved for track filtering; currently parsed but unused.
        #[arg(long = "exclude-track")]
        exclude_track: Vec<String>,
    },
}

/// Index entry: timestamp (Unix milliseconds or native MoQ timestamp),
/// object offset within the frames file, and object length.
#[derive(Clone, Copy, Debug)]
struct IndexEntry {
    timestamp: u64,
    offset: u64,
    length: u64,
}

/// Append-only temporary files for one track.
struct TrackFiles {
    frames: BufWriter<File>,
    index: BufWriter<File>,
    frames_offset: u64,
}

impl TrackFiles {
    fn create(dir: &Path, safe_track_id: &str, broadcast: &str) -> Result<Self> {
        fs::create_dir_all(dir)?;

        let stem = format!("{safe_track_id}.{broadcast}");
        let frames_path = dir.join(format!("{stem}.frames.moq"));
        let index_path = dir.join(format!("{stem}.index.moq"));

        let frames = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&frames_path)
            .with_context(|| format!("opening {}", frames_path.display()))?;

        let frames_offset = frames.metadata()?.len();

        let index = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&index_path)
            .with_context(|| format!("opening {}", index_path.display()))?;

        Ok(Self {
            frames: BufWriter::new(frames),
            index: BufWriter::new(index),
            frames_offset,
        })
    }

    /// Append one complete serialized object. The frame area stores a big-endian
    /// u64 length followed by the object bytes; the index points to that record.
    fn append_object(&mut self, timestamp: u64, object: &[u8]) -> Result<IndexEntry> {
        let length = u64::try_from(object.len()).context("object too large")?;
        let offset = self.frames_offset;

        self.frames.write_all(&length.to_be_bytes())?;
        self.frames.write_all(object)?;
        self.frames_offset = self
            .frames_offset
            .checked_add(8)
            .and_then(|n| n.checked_add(length))
            .context("frames file offset overflow")?;

        // Fixed-width, big-endian index entry: timestamp, object offset, object length.
        self.index.write_all(&timestamp.to_be_bytes())?;
        self.index.write_all(&offset.to_be_bytes())?;
        self.index.write_all(&length.to_be_bytes())?;

        Ok(IndexEntry {
            timestamp,
            offset,
            length,
        })
    }

    fn flush(&mut self) -> Result<()> {
        self.frames.flush()?;
        self.index.flush()?;
        Ok(())
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Record {
            relay_url,
            broadcast_name,
            output,
            include_track: _,
            exclude_track: _,
        } => {
            let output = output.unwrap_or_else(|| {
                PathBuf::from(format!("{}.moq", safe_filename(&broadcast_name)))
            });

            println!("Relay: {relay_url}");
            println!("Broadcast: {broadcast_name}");
            println!("Output: {}", output.display());
            println!("Track filters are reserved and currently unused.");

            // The file appender and CLI are ready. The next module connects using
            // moq-tokio, discovers the broadcast, and calls append_object for each
            // received object. Finalization writes metadata and integrity data.
            bail!("MoQ subscriber integration is the next implementation step");
        }
    }
}

fn safe_filename(input: &str) -> String {
    let cleaned: String = input
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '\0' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();

    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "broadcast".to_owned()
    } else {
        cleaned
    }
}
