use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use moq_net::track::Subscription;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};
use tokio::{sync::watch, task::JoinSet};

const MAGIC: &[u8; 7] = b"MOQFILE";
const VERSION: u32 = 1;
const CATALOG_TRACK: &str = "catalog.json";
const FLUSH_EVERY_FRAMES: u64 = 100;

#[derive(Parser)]
#[command(name = "moq-file", about = "Record raw frames from a MoQ broadcast")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Record {
        relay_url: String,
        broadcast_name: String,

        /// Final .moq file path. Defaults to <broadcast-name>.moq.
        #[arg(short, long)]
        output: Option<PathBuf>,

        /// Record only this video rendition; may be specified more than once.
        #[arg(long = "include-track", value_name = "TRACK")]
        include_tracks: Vec<String>,

        /// Do not record this video rendition; may be specified more than once.
        #[arg(long = "exclude-track", value_name = "TRACK")]
        exclude_tracks: Vec<String>,
    },
}

#[derive(Clone)]
struct TempSection {
    name: String,
    path: PathBuf,
}

#[derive(Serialize)]
struct SectionDescriptor {
    name: String,
    offset: u64,
    length: u64,
}

#[derive(Serialize)]
struct TrackMetadata {
    name: String,
    index: SectionDescriptor,
    frames: SectionDescriptor,
}

#[derive(Serialize)]
struct Metadata {
    container_version: u32,
    catalog_format: String,
    catalog: SectionDescriptor,
    tracks: Vec<TrackMetadata>,
}

#[derive(Serialize)]
struct IntegritySection {
    algorithm: &'static str,
    hash_scope: &'static str,
    section_sha256: Vec<SectionHash>,
    merkle_root_sha256: String,
}

#[derive(Serialize)]
struct SectionHash {
    name: String,
    sha256: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Record {
            relay_url,
            broadcast_name,
            output,
            include_tracks,
            exclude_tracks,
        } => {
            let output = output.unwrap_or_else(|| {
                PathBuf::from(format!("{}.moq", safe_component(&broadcast_name)))
            });

            let parent = output
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));

            fs::create_dir_all(parent)
                .with_context(|| format!("creating output directory {}", parent.display()))?;

            let temp_dir =
                parent.join(format!(".{}.recording", safe_component(&broadcast_name)));

            fs::create_dir_all(&temp_dir)
                .with_context(|| format!("creating temporary directory {}", temp_dir.display()))?;

            eprintln!("Relay: {relay_url}");
            eprintln!("Broadcast: {broadcast_name}");
            eprintln!("Temporary recording directory: {}", temp_dir.display());
            eprintln!("Final output file: {}", output.display());
            eprintln!("Connecting to relay...");

            let origin = moq_tokio::origin::spawn();
            let consumer = origin.consume();

            let url = url::Url::parse(&relay_url)
                .with_context(|| format!("parsing relay URL `{relay_url}`"))?;

            let client = moq_tokio::connect::Config::default()
                .init(moq_tokio::quic::Config::default())
                .context("initializing subscriber client")?;

            let connection = client.with_subscriber(origin).connect(url);
            let recording = record_broadcast(
                consumer,
                &broadcast_name,
                &temp_dir,
                &output,
                &include_tracks,
                &exclude_tracks,
            );

            tokio::select! {
                result = recording => {
                    result?;
                    eprintln!("Recording and finalization completed.");
                }
                result = connection.closed() => {
                    result.context("relay connection closed")?;
                    return Err(anyhow!(
                        "relay connection ended before recording completed"
                    ));
                }
            }
        }
    }

    Ok(())
}

async fn record_broadcast(
    origin: moq_net::origin::Consumer,
    broadcast_name: &str,
    temp_dir: &Path,
    output: &Path,
    include_tracks: &[String],
    exclude_tracks: &[String],
) -> Result<()> {
    eprintln!("Waiting for broadcast `{broadcast_name}`...");

    let broadcast = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        origin.routed_broadcast(broadcast_name),
    )
    .await
    .context("timed out waiting for broadcast")?
    .with_context(|| format!("resolving broadcast `{broadcast_name}`"))?;

    eprintln!("Broadcast found; waiting for Hang catalog...");

    let mut catalog = hang::Catalog::<()>::subscribe(&broadcast)
        .await
        .context("subscribing to Hang catalog")?;

    let info = catalog
        .next()
        .await
        .context("reading Hang catalog")?
        .ok_or_else(|| anyhow!("catalog track ended without a catalog"))?;

    eprintln!("Catalog received.");

    let catalog_path = temp_dir.join(format!(
        "{}.catalog.moq",
        safe_component(broadcast_name)
    ));

    eprintln!("Catalog data file: {}", catalog_path.display());

    let catalog_track = broadcast
        .track(CATALOG_TRACK)
        .context("looking up catalog track")?;

    let (stop_tx, stop_rx) = watch::channel(false);
    let mut tasks = JoinSet::new();

    tasks.spawn(record_track(
        catalog_track,
        catalog_path.clone(),
        None,
        stop_rx.clone(),
    ));

    let available_tracks: Vec<String> = info
        .video
        .renditions
        .keys()
        .map(ToString::to_string)
        .collect();

    if available_tracks.is_empty() {
        eprintln!("Catalog contains no video renditions.");
    }

    for requested in include_tracks {
        if !available_tracks.iter().any(|name| name == requested) {
            eprintln!(
                "Warning: included track `{requested}` is not a video rendition in the catalog."
            );
        }
    }

    let selected_tracks: Vec<&str> = available_tracks
        .iter()
        .map(String::as_str)
        .filter(|name| {
            (include_tracks.is_empty()
                || include_tracks.iter().any(|track| track == name))
                && !exclude_tracks.iter().any(|track| track == name)
        })
        .collect();

    let mut video_tracks = Vec::new();

    for track_name in selected_tracks {
        let track = broadcast
            .track(track_name)
            .with_context(|| format!("looking up video track `{track_name}`"))?;

        let safe_track = safe_component(track_name);
        let safe_broadcast = safe_component(broadcast_name);

        let frames_path =
            temp_dir.join(format!("{safe_track}.{safe_broadcast}.frames.moq"));
        let index_path =
            temp_dir.join(format!("{safe_track}.{safe_broadcast}.index.moq"));

        eprintln!("Track `{track_name}`:");
        eprintln!("  Index file:  {}", index_path.display());
        eprintln!("  Frames file: {}", frames_path.display());

        tasks.spawn(record_track(
            track,
            frames_path.clone(),
            Some(index_path.clone()),
            stop_rx.clone(),
        ));

        video_tracks.push((track_name.to_owned(), index_path, frames_path));
    }

    if video_tracks.is_empty() {
        eprintln!("No video tracks selected for recording.");
    }

    eprintln!("Recorder tasks started.");
    eprintln!("Press Ctrl-C to stop recording and finalize.");

    let mut stop_requested = false;

    loop {
        tokio::select! {
            signal = tokio::signal::ctrl_c(), if !stop_requested => {
                signal.context("waiting for Ctrl-C")?;
                eprintln!("Ctrl-C received; stopping recorders and finalizing...");
                let _ = stop_tx.send(true);
                stop_requested = true;
            }

            result = tasks.join_next() => {
                match result {
                    Some(result) => {
                        result.context("track recorder task panicked")??;
                    }
                    None => break,
                }
            }
        }
    }

    eprintln!("All recorder tasks ended; preparing final container.");

    let catalog_section = TempSection {
        name: "catalog".to_owned(),
        path: catalog_path,
    };

    let mut track_sections = Vec::with_capacity(video_tracks.len());

    for (name, index_path, frames_path) in video_tracks {
        track_sections.push((
            name.clone(),
            TempSection {
                name: format!("{name}:index"),
                path: index_path,
            },
            TempSection {
                name: format!("{name}:frames"),
                path: frames_path,
            },
        ));
    }

    eprintln!("Writing final container: {}", output.display());
    finalize(output, catalog_section, track_sections)?;
    eprintln!("Final container written: {}", output.display());

    Ok(())
}

async fn record_track(
    track: moq_net::track::Consumer,
    frames_path: PathBuf,
    index_path: Option<PathBuf>,
    mut stop: watch::Receiver<bool>,
) -> Result<()> {
    eprintln!("Subscribing; output: {}", frames_path.display());

    let mut subscriber = track
        .subscribe(Subscription::default())
        .await
        .with_context(|| format!("subscribing to {}", frames_path.display()))?;

    let frames_file = File::create(&frames_path)
        .with_context(|| format!("creating {}", frames_path.display()))?;
    let mut frames = BufWriter::new(frames_file);

    let mut index = match index_path.as_ref() {
        Some(path) => {
            let file =
                File::create(path).with_context(|| format!("creating {}", path.display()))?;
            Some(BufWriter::new(file))
        }
        None => None,
    };

    eprintln!("Subscribed; recording to {}", frames_path.display());

    let mut frame_offset = 0_u64;
    let mut frame_count = 0_u64;

    'recording: loop {
        let group_result = tokio::select! {
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() {
                    break 'recording;
                }
                continue 'recording;
            }
            result = subscriber.recv_group() => result,
        };

        let Some(mut group) = group_result
            .with_context(|| format!("receiving group for {}", frames_path.display()))?
        else {
            break;
        };

        // Hold a complete group in memory until it ends normally. If it is
        // superseded (Old), discard it so no partial group reaches the files.
        let mut buffered_group: Vec<(u64, Vec<u8>)> = Vec::new();

        loop {
            let frame_result = tokio::select! {
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() {
                        break 'recording;
                    }
                    continue 'recording;
                }
                result = group.read_frame() => result,
            };

            let frame = match frame_result {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(moq_net::Error::Old) => {
                    eprintln!(
                        "{}: discarded superseded group",
                        frames_path.display()
                    );
                    continue 'recording;
                }
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("reading frame for {}", frames_path.display()));
                }
            };

            let timestamp = frame.timestamp.value();
            let payload_len =
                u64::try_from(frame.payload.len()).context("frame payload too large")?;

            let mut encoded = Vec::new();
            encoded.extend_from_slice(&timestamp.to_be_bytes());
            encoded.extend_from_slice(&payload_len.to_be_bytes());
            encoded.extend_from_slice(&frame.payload);

            buffered_group.push((timestamp, encoded));
        }

        // Commit this group's frames and index entries only after the group
        // completed normally.
        for (timestamp, encoded) in buffered_group {
            let encoded_len =
                u64::try_from(encoded.len()).context("encoded frame too large")?;

            if let Some(index) = index.as_mut() {
                index.write_all(&timestamp.to_be_bytes())?;
                index.write_all(&frame_offset.to_be_bytes())?;
                index.write_all(&encoded_len.to_be_bytes())?;
            }

            frames.write_all(&encoded)?;

            frame_offset = frame_offset
                .checked_add(encoded_len)
                .ok_or_else(|| anyhow!("frames section offset overflow"))?;

            frame_count += 1;

            if frame_count % FLUSH_EVERY_FRAMES == 0 {
                frames.flush()?;

                if let Some(index) = index.as_mut() {
                    index.flush()?;
                }

                eprintln!(
                    "{}: {frame_count} frames recorded ({frame_offset} frame bytes)",
                    frames_path.display()
                );
            }
        }
    }

    frames.flush()?;

    if let Some(index) = index.as_mut() {
        index.flush()?;
    }

    eprintln!(
        "Track stopped: {} ({frame_count} frames, {frame_offset} frame bytes)",
        frames_path.display()
    );

    Ok(())
}

fn finalize(
    output: &Path,
    catalog: TempSection,
    tracks: Vec<(String, TempSection, TempSection)>,
) -> Result<()> {
    let mut sections = Vec::new();
    sections.push(catalog.clone());

    for (_, index, frames) in &tracks {
        sections.push(index.clone());
        sections.push(frames.clone());
    }

    let mut offset = 0_u64;
    let mut descriptors = std::collections::HashMap::new();

    for section in &sections {
        let length = fs::metadata(&section.path)
            .with_context(|| format!("stat {}", section.path.display()))?
            .len();

        eprintln!(
            "Adding section `{}`: {} ({} bytes)",
            section.name,
            section.path.display(),
            length
        );

        descriptors.insert(
            section.name.clone(),
            SectionDescriptor {
                name: section.name.clone(),
                offset,
                length,
            },
        );

        offset = offset
            .checked_add(length)
            .ok_or_else(|| anyhow!("data area size overflow"))?;
    }

    let catalog_descriptor = descriptors
        .remove("catalog")
        .ok_or_else(|| anyhow!("catalog descriptor missing"))?;

    let mut track_metadata = Vec::with_capacity(tracks.len());

    for (name, index, frames) in &tracks {
        track_metadata.push(TrackMetadata {
            name: name.clone(),
            index: descriptors
                .remove(&index.name)
                .ok_or_else(|| anyhow!("index descriptor missing"))?,
            frames: descriptors
                .remove(&frames.name)
                .ok_or_else(|| anyhow!("frames descriptor missing"))?,
        });
    }

    let metadata = Metadata {
        container_version: VERSION,
        catalog_format: "hang-catalog-frames".to_owned(),
        catalog: catalog_descriptor,
        tracks: track_metadata,
    };

    let metadata_bytes =
        serde_json::to_vec(&metadata).context("encoding container metadata")?;

    let mut hashes = Vec::with_capacity(sections.len());

    for section in &sections {
        hashes.push(SectionHash {
            name: section.name.clone(),
            sha256: sha256_file(&section.path)?,
        });
    }

    let merkle_root = merkle_root(
        &hashes
            .iter()
            .map(|entry| entry.sha256.clone())
            .collect::<Vec<_>>(),
    )?;

    let integrity = IntegritySection {
        algorithm: "SHA-256",
        hash_scope: "catalog, index, and frames sections; integrity section excluded",
        section_sha256: hashes,
        merkle_root_sha256: merkle_root,
    };

    let integrity_bytes =
        serde_json::to_vec(&integrity).context("encoding integrity section")?;

    let file = File::create(output)
        .with_context(|| format!("creating output file {}", output.display()))?;
    let mut out = BufWriter::new(file);

    out.write_all(MAGIC)?;
    out.write_all(&VERSION.to_be_bytes())?;
    out.write_all(
        &u64::try_from(metadata_bytes.len())
            .context("metadata too large")?
            .to_be_bytes(),
    )?;
    out.write_all(&metadata_bytes)?;

    for section in &sections {
        copy_file(&section.path, &mut out)?;
    }

    out.write_all(b"MOQHASH")?;
    out.write_all(
        &u64::try_from(integrity_bytes.len())
            .context("integrity data too large")?
            .to_be_bytes(),
    )?;
    out.write_all(&integrity_bytes)?;
    out.flush()?;

    Ok(())
}

fn copy_file(path: &Path, output: &mut impl Write) -> Result<()> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut input = BufReader::new(file);

    std::io::copy(&mut input, output)
        .with_context(|| format!("copying {}", path.display()))?;

    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut input = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];

    loop {
        let count = input.read(&mut buffer)?;

        if count == 0 {
            break;
        }

        hasher.update(&buffer[..count]);
    }

    Ok(hex(&hasher.finalize()))
}

fn merkle_root(leaves: &[String]) -> Result<String> {
    if leaves.is_empty() {
        return Ok(hex(&Sha256::digest([])));
    }

    let mut level = leaves
        .iter()
        .map(|leaf| decode_hex_32(leaf))
        .collect::<Result<Vec<[u8; 32]>>>()?;

    while level.len() > 1 {
        let mut next = Vec::with_capacity((level.len() + 1) / 2);

        for pair in level.chunks(2) {
            let left = pair[0];
            let right = pair.get(1).copied().unwrap_or(left);

            let mut hasher = Sha256::new();
            hasher.update(left);
            hasher.update(right);
            let digest = hasher.finalize();

            let mut node = [0_u8; 32];
            node.copy_from_slice(&digest);
            next.push(node);
        }

        level = next;
    }

    Ok(hex(&level[0]))
}

fn decode_hex_32(input: &str) -> Result<[u8; 32]> {
    if input.len() != 64 {
        return Err(anyhow!("invalid SHA-256 hex length"));
    }

    let mut output = [0_u8; 32];

    for (i, byte) in output.iter_mut().enumerate() {
        let start = i * 2;
        *byte = u8::from_str_radix(&input[start..start + 2], 16)
            .context("decoding SHA-256 hex")?;
    }

    Ok(output)
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);

    for byte in bytes {
        output.push(DIGITS[(byte >> 4) as usize] as char);
        output.push(DIGITS[(byte & 0x0f) as usize] as char);
    }

    output
}

fn safe_component(input: &str) -> String {
    let mut output = String::new();

    for byte in input.as_bytes() {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }

    if output.is_empty() {
        "empty".to_owned()
    } else {
        output
    }
}
