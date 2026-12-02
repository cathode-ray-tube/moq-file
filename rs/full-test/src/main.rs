use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use moq_net::{
    frame::Frame,
    track::{Info, Subscription},
    Timestamp, Timescale,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{sync::watch, task::JoinSet};

const MAGIC: &[u8; 7] = b"MOQFILE";
const VERSION: u32 = 1;
const CATALOG_TRACK: &str = "catalog.json";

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

#[derive(Clone, Serialize, Deserialize)]
struct SectionDescriptor {
    name: String,
    offset: u64,
    length: u64,
}

#[derive(Serialize, Deserialize)]
struct TrackMetadata {
    name: String,
    index: SectionDescriptor,
    frames: SectionDescriptor,
}

#[derive(Serialize, Deserialize)]
struct Metadata {
    container_version: u32,
    catalog_format: String,
    catalog: SectionDescriptor,
    tracks: Vec<TrackMetadata>,
}

#[derive(Clone)]
struct TempSection {
    name: String,
    path: PathBuf,
}

struct Container {
    metadata: Metadata,
    data_offset: u64,
}

struct ReplaySource {
    name: String,
    section: SectionDescriptor,
    index: Option<SectionDescriptor>,
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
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
            fs::create_dir_all(parent)?;

            let temp_dir =
                parent.join(format!(".{}.recording", safe_component(&broadcast_name)));
            fs::create_dir_all(&temp_dir)?;

            let origin = moq_tokio::origin::spawn();
            let consumer = origin.consume();
            let url = url::Url::parse(&relay_url)?;
            let client = moq_tokio::connect::Config::default().init(Default::default())?;
            let connection = client
                .with_subscriber(origin.clone())
                .connect(url);

            let recording = record_broadcast(
                consumer,
                &broadcast_name,
                &temp_dir,
                &output,
                &include_tracks,
                &exclude_tracks,
            );

            tokio::select! {
                result = recording => result?,
                result = connection.closed() => {
                    result.context("relay connection closed")?;
                    return Err(anyhow!("relay connection closed before recording completed"));
                }
            }
        }

        Command::Replay {
            relay_url,
            file,
            broadcast_name,
            include_tracks,
            exclude_tracks,
        } => {
            let route_name = broadcast_name.unwrap_or_else(|| {
                file.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("replay")
                    .to_owned()
            });

            let container = read_container(&file)?;
            let origin = moq_tokio::origin::spawn();
            let url = url::Url::parse(&relay_url)?;
            let client = moq_tokio::connect::Config::default().init(Default::default())?;
            let connection = client.with_publisher(&origin).connect(url);

            let broadcast = origin
                .create_broadcast(&route_name)
                .context("creating replay broadcast")?;
            broadcast
                .announce(moq_net::origin::Route::default())
                .context("announcing replay broadcast")?;

            // The catalog section contains one frame: the initial catalog JSON.
            let catalog_source = ReplaySource {
                name: CATALOG_TRACK.to_owned(),
                section: container.metadata.catalog.clone(),
                index: None,
            };
            let catalog_entries = load_entries(&file, &catalog_source)?;
            let (_, catalog_offset, catalog_encoded_len) = catalog_entries
                .first()
                .copied()
                .ok_or_else(|| anyhow!("recording has no initial catalog"))?;
            if catalog_encoded_len < 16 {
                return Err(anyhow!("invalid catalog frame length"));
            }
            let catalog_json = read_frame_payload(
                &file,
                container.data_offset,
                &catalog_source.section,
                catalog_offset,
                catalog_encoded_len,
            )?;

           let mut catalog_track = broadcast.create_track(
                hang::Catalog::DEFAULT_NAME,
                hang::Catalog::default_track_info(),
            )?;
            let mut catalog_group = catalog_track.append_group()?;
            catalog_group.write_frame(Timestamp::ZERO, catalog_json)?;
            catalog_group.finish()?;

            let mut prepared = Vec::new();
            let mut first_timestamp: Option<u64> = None;

            for track in &container.metadata.tracks {
                if !selected(&track.name, &include_tracks, &exclude_tracks) {
                    continue;
                }
                let source = ReplaySource {
                    name: track.name.clone(),
                    section: track.frames.clone(),
                    index: Some(track.index.clone()),
                };
                let entries = load_entries(&file, &source)?;
                if let Some((timestamp, _, _)) = entries.first() {
                    first_timestamp =
                        Some(first_timestamp.map_or(*timestamp, |old| old.min(*timestamp)));
                }
                prepared.push((source, entries));
            }

            if prepared.is_empty() {
                eprintln!("No data tracks selected; replaying catalog only.");
            }

            let base_timestamp = first_timestamp.unwrap_or(0);
            let playback_start = tokio::time::Instant::now();
            let data_offset = container.data_offset;
            let mut replay_tasks = JoinSet::new();

            for (source, entries) in prepared {
                let track_info = Info::default().with_timescale(Timescale::MILLI);
                let mut track = broadcast
                    .create_track(source.name.as_str(), track_info)
                    .with_context(|| format!("creating replay track `{}`", source.name))?;

                let replay_file = file.clone();
                let section = source.section.clone();

                replay_tasks.spawn(async move {
                    let mut input = File::open(&replay_file).context("opening replay file")?;
                    for (timestamp, offset, encoded_len) in entries {
                        if encoded_len < 16 {
                            return Err(anyhow!("invalid frame length"));
                        }
                        let frame_start = data_offset
                            .checked_add(section.offset)
                            .and_then(|v| v.checked_add(offset))
                            .ok_or_else(|| anyhow!("frame offset overflow"))?;
                        input.seek(SeekFrom::Start(frame_start))?;

                        let frame_timestamp = read_u64(&mut input)?;
                        let payload_len = read_u64(&mut input)?;
                        if 16_u64.checked_add(payload_len) != Some(encoded_len) {
                            return Err(anyhow!("frame length does not match index"));
                        }
                        let payload_size =
                            usize::try_from(payload_len).context("frame payload too large")?;
                        let mut payload = vec![0; payload_size];
                        input.read_exact(&mut payload)?;

                        let elapsed = timestamp
                            .checked_sub(base_timestamp)
                            .ok_or_else(|| anyhow!("frame timestamp precedes playback start"))?;
                        tokio::time::sleep_until(
                            playback_start + Duration::from_millis(elapsed),
                        )
                        .await;
                        track.write_frame(Timestamp::from_millis(frame_timestamp)?, payload)?;
                    }
                    Ok::<(), anyhow::Error>(())
                });
            }

            let replay_result = async {
                while let Some(result) = replay_tasks.join_next().await {
                    result.context("replay task panicked")??;
                }
                Ok::<(), anyhow::Error>(())
            };

            tokio::select! {
                result = replay_result => result?,
                result = connection.closed() => {
                    result.context("relay connection closed")?;
                    return Err(anyhow!("relay connection closed during replay"));
                }
            }
            broadcast.close();
        }
    }
    Ok(())
}

fn read_container(path: &Path) -> Result<Container> {
    let mut file = File::open(path)?;
    let mut magic = [0u8; 7];
    file.read_exact(&mut magic)?;
    if &magic != MAGIC {
        return Err(anyhow!("not a MOQFILE container"));
    }
    let mut version = [0u8; 4];
    file.read_exact(&mut version)?;
    if u32::from_be_bytes(version) != VERSION {
        return Err(anyhow!("unsupported container version"));
    }
    let mut metadata_len = [0u8; 8];
    file.read_exact(&mut metadata_len)?;
    let metadata_len = usize::try_from(u64::from_be_bytes(metadata_len))
        .context("metadata too large")?;
    let mut bytes = vec![0; metadata_len];
    file.read_exact(&mut bytes)?;
    let metadata: Metadata = serde_json::from_slice(&bytes)?;
    Ok(Container {
        metadata,
        data_offset: 19 + metadata_len as u64,
    })
}

fn load_entries(path: &Path, source: &ReplaySource) -> Result<Vec<(u64, u64, u64)>> {
    let mut file = File::open(path)?;
    let data_offset = container_data_offset(path)?;
    if let Some(index) = &source.index {
        file.seek(SeekFrom::Start(
            data_offset
                .checked_add(index.offset)
                .ok_or_else(|| anyhow!("index offset overflow"))?,
        ))?;
        let count = index.length / 24;
        let mut entries = Vec::with_capacity(
            usize::try_from(count).context("too many index entries")?,
        );
        for _ in 0..count {
            entries.push((read_u64(&mut file)?, read_u64(&mut file)?, read_u64(&mut file)?));
        }
        Ok(entries)
    } else {
        file.seek(SeekFrom::Start(
            data_offset
                .checked_add(source.section.offset)
                .ok_or_else(|| anyhow!("catalog offset overflow"))?,
        ))?;
        let mut remaining = source.section.length;
        let mut offset = 0_u64;
        let mut entries = Vec::new();
        while remaining >= 16 {
            let timestamp = read_u64(&mut file)?;
            let payload_len = read_u64(&mut file)?;
            let encoded_len = 16_u64
                .checked_add(payload_len)
                .ok_or_else(|| anyhow!("catalog frame length overflow"))?;
            if encoded_len > remaining {
                return Err(anyhow!("truncated catalog frame"));
            }
            entries.push((timestamp, offset, encoded_len));
            file.seek(SeekFrom::Current(
                i64::try_from(payload_len).context("catalog frame too large")?,
            ))?;
            remaining -= encoded_len;
            offset += encoded_len;
        }
        if remaining != 0 {
            return Err(anyhow!("trailing bytes in catalog section"));
        }
        Ok(entries)
    }
}

fn read_frame_payload(
    path: &Path,
    data_offset: u64,
    section: &SectionDescriptor,
    frame_offset: u64,
    encoded_len: u64,
) -> Result<Vec<u8>> {
    let start = data_offset
        .checked_add(section.offset)
        .and_then(|v| v.checked_add(frame_offset))
        .ok_or_else(|| anyhow!("frame offset overflow"))?;
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let _timestamp = read_u64(&mut file)?;
    let payload_len = read_u64(&mut file)?;
    if 16_u64.checked_add(payload_len) != Some(encoded_len) {
        return Err(anyhow!("catalog frame length does not match index"));
    }
    let mut payload =
        vec![0; usize::try_from(payload_len).context("catalog payload too large")?];
    file.read_exact(&mut payload)?;
    Ok(payload)
}

fn container_data_offset(path: &Path) -> Result<u64> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(11))?;
    19_u64
        .checked_add(read_u64(&mut file)?)
        .ok_or_else(|| anyhow!("container data offset overflow"))
}

fn selected(name: &str, include: &[String], exclude: &[String]) -> bool {
    (include.is_empty() || include.iter().any(|t| t == name))
        && !exclude.iter().any(|t| t == name)
}

fn read_u64(reader: &mut impl Read) -> Result<u64> {
    let mut bytes = [0u8; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_be_bytes(bytes))
}

async fn record_broadcast(
    origin: moq_net::origin::Consumer,
    broadcast_name: &str,
    temp_dir: &Path,
    output: &Path,
    include_tracks: &[String],
    exclude_tracks: &[String],
) -> Result<()> {
    let broadcast = tokio::time::timeout(
        Duration::from_secs(30),
        origin.routed_broadcast(broadcast_name),
    )
    .await
    .context("timed out waiting for broadcast")??;

    let mut catalog = hang::Catalog::<()>::subscribe(&broadcast).await?;
    let info = catalog
        .next()
        .await?
        .ok_or_else(|| anyhow!("catalog track ended without a catalog"))?;

    let catalog_path = temp_dir.join("catalog.moq");
    let catalog_json = info.to_json()?;
    write_single_frame_section(&catalog_path, 0, catalog_json.as_ref())?;

    let (stop_tx, stop_rx) = watch::channel(false);
    let mut tasks = JoinSet::new();
    let mut tracks = Vec::new();

    for name in info.video.renditions.keys().map(ToString::to_string) {
        if !selected(&name, include_tracks, exclude_tracks) {
            continue;
        }
        let track = broadcast.track(&name)?;
        let safe_name = safe_component(&name);
        let safe_broadcast = safe_component(broadcast_name);
        let frames = temp_dir.join(format!("{safe_name}.{safe_broadcast}.frames"));
        let index = temp_dir.join(format!("{safe_name}.{safe_broadcast}.index"));
        tasks.spawn(record_track(track, frames.clone(), Some(index.clone()), stop_rx.clone()));
        tracks.push((name, index, frames));
    }

    eprintln!("Recording. Press Ctrl-C to stop.");
    tokio::signal::ctrl_c().await?;
    let _ = stop_tx.send(true);
    while let Some(result) = tasks.join_next().await {
        result.context("recorder task panicked")??;
    }
    finalize(output, catalog_path, tracks)?;
    Ok(())
}

fn write_single_frame_section(path: &Path, timestamp: u64, payload: &[u8]) -> Result<()> {
    let mut output = BufWriter::new(File::create(path)?);
    output.write_all(&timestamp.to_be_bytes())?;
    output.write_all(&u64::try_from(payload.len())?.to_be_bytes())?;
    output.write_all(payload)?;
    output.flush()?;
    Ok(())
}

async fn record_track(
    track: moq_net::track::Consumer,
    frames_path: PathBuf,
    index_path: Option<PathBuf>,
    mut stop: watch::Receiver<bool>,
) -> Result<()> {
    let mut subscriber = track.subscribe(Subscription::default()).await?;
    let mut frames = BufWriter::new(File::create(&frames_path)?);
    let mut index = index_path
        .as_ref()
        .map(|p| File::create(p).map(BufWriter::new))
        .transpose()?;
    let mut offset = 0_u64;

    'recording: loop {
        let group = tokio::select! {
            _ = stop.changed() => break,
            result = subscriber.recv_group() => result?,
        };
        let Some(mut group) = group else { break };
        let mut buffered = Vec::new();

        loop {
            let frame = tokio::select! {
                _ = stop.changed() => break 'recording,
                result = group.read_frame() => match result {
                    Ok(Some(frame)) => frame,
                    Ok(None) => break,
                    Err(moq_net::Error::Old) => continue 'recording,
                    Err(err) => return Err(err.into()),
                },
            };
            let timestamp = frame.timestamp.value();
            let payload_len = u64::try_from(frame.payload.len())?;
            let mut encoded = Vec::with_capacity(16 + frame.payload.len());
            encoded.extend_from_slice(&timestamp.to_be_bytes());
            encoded.extend_from_slice(&payload_len.to_be_bytes());
            encoded.extend_from_slice(&frame.payload);
            buffered.push((timestamp, encoded));
        }

        for (timestamp, encoded) in buffered {
            let len = u64::try_from(encoded.len())?;
            if let Some(index) = index.as_mut() {
                index.write_all(&timestamp.to_be_bytes())?;
                index.write_all(&offset.to_be_bytes())?;
                index.write_all(&len.to_be_bytes())?;
            }
            frames.write_all(&encoded)?;
            offset = offset.checked_add(len).ok_or_else(|| anyhow!("offset overflow"))?;
        }
    }
    frames.flush()?;
    if let Some(index) = index.as_mut() {
        index.flush()?;
    }
    Ok(())
}

fn finalize(
    output: &Path,
    catalog_path: PathBuf,
    tracks: Vec<(String, PathBuf, PathBuf)>,
) -> Result<()> {
    let mut sections = vec![TempSection {
        name: "catalog".to_owned(),
        path: catalog_path,
    }];
    for (name, index, frames) in &tracks {
        sections.push(TempSection {
            name: format!("{name}:index"),
            path: index.clone(),
        });
        sections.push(TempSection {
            name: format!("{name}:frames"),
            path: frames.clone(),
        });
    }

    let mut offset = 0_u64;
    let mut descriptors = std::collections::HashMap::new();
    for section in &sections {
        let length = fs::metadata(&section.path)?.len();
        descriptors.insert(
            section.name.clone(),
            SectionDescriptor {
                name: section.name.clone(),
                offset,
                length,
            },
        );
        offset = offset.checked_add(length).ok_or_else(|| anyhow!("size overflow"))?;
    }

    let catalog = descriptors
        .remove("catalog")
        .ok_or_else(|| anyhow!("missing catalog descriptor"))?;
    let track_metadata = tracks
        .iter()
        .map(|(name, _, _)| {
            Ok(TrackMetadata {
                name: name.clone(),
                index: descriptors
                    .remove(&format!("{name}:index"))
                    .ok_or_else(|| anyhow!("missing index descriptor"))?,
                frames: descriptors
                    .remove(&format!("{name}:frames"))
                    .ok_or_else(|| anyhow!("missing frames descriptor"))?,
            })
        })
        .collect::<Result<Vec<_>>>()?;

    let metadata = Metadata {
        container_version: VERSION,
        catalog_format: "hang-catalog-frames".to_owned(),
        catalog,
        tracks: track_metadata,
    };
    let metadata = serde_json::to_vec(&metadata)?;
    let mut output = BufWriter::new(File::create(output)?);
    output.write_all(MAGIC)?;
    output.write_all(&VERSION.to_be_bytes())?;
    output.write_all(&u64::try_from(metadata.len())?.to_be_bytes())?;
    output.write_all(&metadata)?;
    for section in &sections {
        std::io::copy(&mut BufReader::new(File::open(&section.path)?), &mut output)?;
    }
    output.write_all(b"MOQHASH")?;
    output.write_all(&0_u64.to_be_bytes())?;
    output.flush()?;
    Ok(())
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
