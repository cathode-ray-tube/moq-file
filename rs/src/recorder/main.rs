use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use moq_net::broadcast::{Listed, TracksEvent};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{BufWriter, Read, Write},
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    task::Poll,
};
use tokio::task::JoinSet;

const MAGIC: &[u8; 8] = b"MOQFILE\0";
const VERSION: u16 = 1;
const CATALOG_TRACK: &str = "catalog.json";
const CATALOG_FORMAT: &str = "hang-catalog-json";
const UNTYPED_TIMESTAMP: u64 = u64::MAX;

#[derive(Parser)]
#[command(name = "moq-file", about = "Record a MoQ broadcast")]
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

        #[arg(long = "include-track")]
        include_track: Vec<String>,

        #[arg(long = "exclude-track")]
        exclude_track: Vec<String>,
    },
}

#[derive(Clone, Copy, Debug)]
struct IndexEntry {
    timestamp: u64,
    offset: u64,
    length: u64,
}

struct TrackFiles {
    frames: BufWriter<File>,
    index: BufWriter<File>,
    frames_offset: u64,
}

impl TrackFiles {
    fn create(dir: &Path, track_name: &str) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let stem = safe_component(track_name);

        let frames_path = dir.join(format!("{stem}.frames.moq"));
        let index_path = dir.join(format!("{stem}.index.moq"));

        let frames = File::create(&frames_path)
            .with_context(|| format!("creating {}", frames_path.display()))?;
        let index = File::create(&index_path)
            .with_context(|| format!("creating {}", index_path.display()))?;

        Ok(Self {
            frames: BufWriter::new(frames),
            index: BufWriter::new(index),
            frames_offset: 0,
        })
    }

    /// A stored frame is timestamp:u64, payload length:u64, payload bytes.
    /// The timestamp and length are big-endian; u64::MAX represents no timestamp.
    fn append_frame(&mut self, timestamp: Option<u64>, payload: &[u8]) -> Result<IndexEntry> {
        let timestamp = timestamp.unwrap_or(UNTYPED_TIMESTAMP);
        let payload_len = u64::try_from(payload.len()).context("frame payload too large")?;
        let record_len = 16u64
            .checked_add(payload_len)
            .context("frame record length overflow")?;
        let offset = self.frames_offset;

        self.frames.write_all(&timestamp.to_be_bytes())?;
        self.frames.write_all(&payload_len.to_be_bytes())?;
        self.frames.write_all(payload)?;

        self.index.write_all(&timestamp.to_be_bytes())?;
        self.index.write_all(&offset.to_be_bytes())?;
        self.index.write_all(&record_len.to_be_bytes())?;

        self.frames_offset = offset
            .checked_add(record_len)
            .context("frames offset overflow")?;

        Ok(IndexEntry {
            timestamp,
            offset,
            length: record_len,
        })
    }

    fn flush(&mut self) -> Result<()> {
        self.frames.flush()?;
        self.index.flush()?;
        Ok(())
    }
}

struct CatalogFile {
    file: BufWriter<File>,
    length: u64,
}

impl CatalogFile {
    fn create(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let file = File::create(path)
            .with_context(|| format!("creating {}", path.display()))?;

        Ok(Self {
            file: BufWriter::new(file),
            length: 0,
        })
    }

    /// Catalog messages use the same timestamp/length/payload framing as frames.
    fn append(&mut self, timestamp: Option<u64>, payload: &[u8]) -> Result<()> {
        let timestamp = timestamp.unwrap_or(UNTYPED_TIMESTAMP);
        let payload_len = u64::try_from(payload.len()).context("catalog message too large")?;

        self.file.write_all(&timestamp.to_be_bytes())?;
        self.file.write_all(&payload_len.to_be_bytes())?;
        self.file.write_all(payload)?;

        self.length = self
            .length
            .checked_add(16)
            .and_then(|n| n.checked_add(payload_len))
            .context("catalog section length overflow")?;

        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        self.file.flush()?;
        Ok(())
    }
}

#[derive(serde::Serialize)]
struct Section {
    offset: u64,
    length: u64,
}

#[derive(serde::Serialize)]
struct TrackMetadata {
    name: String,
    index: Section,
    frames: Section,
}

#[derive(serde::Serialize)]
struct Metadata {
    catalog_format: String,
    catalog: Section,
    tracks: Vec<TrackMetadata>,
    integrity: Section,
}

struct RecordedTrack {
    name: String,
    index_path: PathBuf,
    frames_path: PathBuf,
    index_length: u64,
    frames_length: u64,
}

struct Session {
    subscriber_origin: moq_net::origin::Producer,
    connection_task: tokio::task::JoinHandle<Result<()>>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Record {
            relay_url,
            broadcast_name,
            output,
            include_track,
            exclude_track,
        } => {
            let output = output.unwrap_or_else(|| {
                PathBuf::from(format!("{}.moq", safe_component(&broadcast_name)))
            });

            let session = connect_to_relay(&relay_url).await?;
            let result = record_broadcast(
                session.subscriber_origin.clone(),
                &broadcast_name,
                &output,
                &include_track,
                &exclude_track,
            )
            .await;

            session.connection_task.abort();
            result?;
        }
    }

    Ok(())
}

async fn connect_to_relay(relay_url: &str) -> Result<Session> {
    let subscriber_origin = moq_tokio::origin::spawn(moq_net::Hop::random());
    let url = url::Url::parse(relay_url)
        .with_context(|| format!("parsing relay URL `{relay_url}`"))?;

    let client = moq_tokio::connect::Config::default()
        .init(moq_tokio::quic::Config::default())
        .context("initializing subscriber client")?
        .with_subscriber(subscriber_origin.clone());

    let connection = client.connect(url);

    let connection_task = tokio::spawn(async move {
        connection
            .closed()
            .await
            .context("relay connection closed")
    });

    Ok(Session {
        subscriber_origin,
        connection_task,
    })
}

async fn record_broadcast(
    origin: moq_net::origin::Producer,
    broadcast_name: &str,
    output: &Path,
    include_track: &[String],
    exclude_track: &[String],
) -> Result<()> {
    let consumer = origin.consume();
    let broadcast = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        consumer.routed_broadcast(broadcast_name),
    )
    .await
    .context("timed out waiting for broadcast")?
    .with_context(|| format!("resolving broadcast `{broadcast_name}`"))?;

    let parent = output.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let stem = output
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("broadcast");
    let temp_dir = parent.join(format!(".{}.moq-tmp", safe_component(stem)));
    fs::create_dir_all(&temp_dir)?;

    let catalog_path = temp_dir.join("catalog.moq");
    let mut catalog = CatalogFile::create(&catalog_path)?;

    let mut listing = broadcast.tracks().map_err(|e| anyhow!(e.to_string()))?;
    let mut tasks = JoinSet::new();
    let mut started = HashSet::new();
    let mut recorded = Vec::new();

    loop {
        let event = kio::wait(|waiter| listing.poll_next(waiter)).await;

        match event {
            Ok(Some(TracksEvent::Added {
                name,
                info: Listed::Track(_),
                ..
            })) => {
                let name = name.to_string();

                if !started.insert(name.clone()) {
                    continue;
                }

                if name != CATALOG_TRACK
                    && !include_track.is_empty()
                    && !include_track.iter().any(|v| v == &name)
                {
                    continue;
                }

                if name != CATALOG_TRACK && exclude_track.iter().any(|v| v == &name) {
                    continue;
                }

                let track = broadcast
                    .track(&name)
                    .map_err(|e| anyhow!("looking up track `{name}`: {e}"))?;

                if name == CATALOG_TRACK {
                    let catalog_path = catalog_path.clone();
                    tasks.spawn(async move {
                        record_catalog_track(track, catalog_path).await
                    });
                } else {
                    let track_dir = temp_dir.clone();
                    tasks.spawn(async move {
                        record_media_track(track, &name, &track_dir).await
                    });
                }
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(err) => return Err(anyhow!("reading broadcast track listing: {err}")),
        }

        while let Some(joined) = tasks.try_join_next() {
            match joined.context("track recorder task panicked")?? {
                TrackResult::Catalog => {}
                TrackResult::Media(track) => recorded.push(track),
            }
        }
    }

    while let Some(joined) = tasks.join_next().await {
        match joined.context("track recorder task panicked")?? {
            TrackResult::Catalog => {}
            TrackResult::Media(track) => recorded.push(track),
        }
    }

    catalog.flush()?;
    assemble(output, &catalog_path, catalog.length, recorded)?;
    let _ = fs::remove_dir_all(&temp_dir);

    Ok(())
}

enum TrackResult {
    Catalog,
    Media(RecordedTrack),
}

async fn record_catalog_track(
    track: moq_net::track::Track,
    path: PathBuf,
) -> Result<TrackResult> {
    let mut subscriber = track
        .subscribe(None)
        .await
        .context("subscribing to catalog track")?;
    let mut catalog = CatalogFile::create(&path)?;

    while let Some(mut group) = subscriber.recv_group().await.context("receiving catalog group")? {
        loop {
            match group.read_frame().await.context("reading catalog frame")? {
                Some(frame) => catalog.append(Some(frame.timestamp.value()), &frame.payload)?,
                None => break,
            }
        }
    }

    catalog.flush()?;
    Ok(TrackResult::Catalog)
}

async fn record_media_track(
    track: moq_net::track::Track,
    name: &str,
    dir: &Path,
) -> Result<TrackResult> {
    let mut subscriber = track
        .subscribe(None)
        .await
        .with_context(|| format!("subscribing to track `{name}`"))?;

    let mut files = TrackFiles::create(dir, name)?;

    while let Some(mut group) = subscriber
        .recv_group()
        .await
        .with_context(|| format!("receiving group on `{name}`"))?
    {
        loop {
            match group
                .read_frame()
                .await
                .with_context(|| format!("reading frame on `{name}`"))?
            {
                Some(frame) => {
                    files.append_frame(Some(frame.timestamp.value()), &frame.payload)?;
                }
                None => break,
            }
        }
    }

    files.flush()?;

    let stem = safe_component(name);
    let index_path = dir.join(format!("{stem}.index.moq"));
    let frames_path = dir.join(format!("{stem}.frames.moq"));

    Ok(TrackResult::Media(RecordedTrack {
        name: name.to_owned(),
        index_length: fs::metadata(&index_path)?.len(),
        frames_length: fs::metadata(&frames_path)?.len(),
        index_path,
        frames_path,
    }))
}

fn assemble(
    output: &Path,
    catalog_path: &Path,
    catalog_length: u64,
    mut tracks: Vec<RecordedTrack>,
) -> Result<()> {
    tracks.sort_by(|a, b| a.name.cmp(&b.name));

    let mut sections: Vec<(String, PathBuf, u64)> = Vec::new();
    sections.push((
        "catalog".to_owned(),
        catalog_path.to_owned(),
        catalog_length,
    ));

    for track in &tracks {
        sections.push((
            format!("{}.index", track.name),
            track.index_path.clone(),
            track.index_length,
        ));
        sections.push((
            format!("{}.frames", track.name),
            track.frames_path.clone(),
            track.frames_length,
        ));
    }

    let mut offset = 0u64;
    let mut catalog_section = Section {
        offset: 0,
        length: 0,
    };
    let mut track_meta = Vec::new();

    for track in &tracks {
        let index_offset = offset;
        offset += track.index_length;
        let frames_offset = offset;
        offset += track.frames_length;

        track_meta.push(TrackMetadata {
            name: track.name.clone(),
            index: Section {
                offset: index_offset,
                length: track.index_length,
            },
            frames: Section {
                offset: frames_offset,
                length: track.frames_length,
            },
        });
    }

    // The catalog is the first data section.
    catalog_section.length = catalog_length;
    catalog_section.offset = 0;

    let integrity_offset = offset + catalog_length;
    let integrity_length = 4u64
        .checked_add((sections.len() as u64) * 32)
        .and_then(|n| n.checked_add(32))
        .context("integrity section size overflow")?;

    let metadata = Metadata {
        catalog_format: CATALOG_FORMAT.to_owned(),
        catalog: catalog_section,
        tracks: track_meta,
        integrity: Section {
            offset: integrity_offset,
            length: integrity_length,
        },
    };

    let metadata_bytes = serde_json::to_vec(&metadata)?;
    let metadata_len = u64::try_from(metadata_bytes.len())?;

    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut out = BufWriter::new(File::create(output)?);

    out.write_all(MAGIC)?;
    out.write_all(&VERSION.to_be_bytes())?;
    out.write_all(&metadata_len.to_be_bytes())?;
    out.write_all(&metadata_bytes)?;

    let mut hashes = Vec::new();

    // Catalog first, then index/frames pairs.
    let mut ordered_paths = Vec::new();
    ordered_paths.push((catalog_path.to_owned(), catalog_length));
    for track in &tracks {
        ordered_paths.push((track.index_path.clone(), track.index_length));
        ordered_paths.push((track.frames_path.clone(), track.frames_length));
    }

    for (path, _) in &ordered_paths {
        hashes.push(hash_file(path)?);
    }

    for (path, _) in &ordered_paths {
        let mut input = File::open(path)?;
        std::io::copy(&mut input, &mut out)?;
    }

    let mut root_hasher = Sha256::new();
    for hash in &hashes {
        root_hasher.update(hash);
    }
    let root = root_hasher.finalize();

    out.write_all(&(hashes.len() as u32).to_be_bytes())?;
    for hash in &hashes {
        out.write_all(hash)?;
    }
    out.write_all(&root)?;
    out.flush()?;

    Ok(())
}

fn hash_file(path: &Path) -> Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];

    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }

    Ok(hasher.finalize().into())
}

fn safe_component(input: &str) -> String {
    let mut out = String::new();
    for byte in input.as_bytes() {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }

    if out.is_empty() {
        "empty".to_owned()
    } else {
        out
    }
}
