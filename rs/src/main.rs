use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use moq_net::{
    track::{Info, Subscription},
    Timestamp, Timescale,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{sync::watch, task::JoinSet};

const MAGIC: &[u8; 7] = b"MOQFILE";
const VERSION: u32 = 2;
const CATALOG_TRACK: &str = "catalog.json";
const INDEX_ENTRY_SIZE: u64 = 25;
const REPLAY_LEAD: Duration = Duration::from_millis(300);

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
        Bridge {
        source_relay_url: String,
        destination_relay_url: String,
        broadcast_name: String,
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

type IndexEntry = (u64, u64, u64, bool); // timestamp, offset, encoded length, group end

#[derive(Default)]
struct RecordProgress {
    frames: AtomicU64,
    groups: AtomicU64,
    bytes: AtomicU64,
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
                PathBuf::from("recordings")
                    .join(format!("{}.moq", safe_component(&broadcast_name)))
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

                Command::Bridge {
            source_relay_url,
            destination_relay_url,
            broadcast_name,
        } => {
            bridge(source_relay_url, destination_relay_url, broadcast_name).await?;
        }


        Command::Replay {
            relay_url,
            file,
            broadcast_name,
            include_tracks,
            exclude_tracks,
        } => {
            replay(
                relay_url,
                file,
                broadcast_name,
                include_tracks,
                exclude_tracks,
            )
            .await?;
        }
    }

    Ok(())
}

async fn bridge(
    source_relay_url: String,
    destination_relay_url: String,
    broadcast_name: String,
) -> Result<()> {
    const AUDIO_TRACK: &str = "2.aac";

    let source_origin = moq_tokio::origin::spawn();
    let source_consumer = source_origin.consume();
    let source_url = url::Url::parse(&source_relay_url)?;
    let source_client = moq_tokio::connect::Config::default().init(Default::default())?;
    let source_connection = source_client
        .with_subscriber(source_origin.clone())
        .connect(source_url);

    let destination_origin = moq_tokio::origin::spawn();
    let destination_url = url::Url::parse(&destination_relay_url)?;
    let destination_client = moq_tokio::connect::Config::default().init(Default::default())?;
    let destination_connection = destination_client
        .with_publisher(&destination_origin)
        .connect(destination_url);

    let source_broadcast = tokio::time::timeout(
        Duration::from_secs(30),
        source_consumer.routed_broadcast(&broadcast_name),
    )
    .await
    .context("timed out waiting for source broadcast")??;
// Fetch the catalog by subscribing to its track:
let source_catalog_track = source_broadcast.track(hang::Catalog::DEFAULT_NAME)?;
let mut source_catalog_sub =
    source_catalog_track.subscribe(Subscription::default()).await?;

let mut source_catalog_group = source_catalog_sub
    .recv_group()
    .await?
    .ok_or_else(|| anyhow!("source catalog track ended without a catalog"))?;

let source_catalog_frame = source_catalog_group
    .read_frame()
    .await?
    .ok_or_else(|| anyhow!("source catalog group ended without a catalog frame"))?;

let catalog_timestamp = source_catalog_frame.timestamp;
let catalog_payload = source_catalog_frame.payload.to_vec();

    let source_track = source_broadcast.track(AUDIO_TRACK)?;
    let mut subscriber = source_track
        .subscribe(Subscription::default())
        .await
        .context("subscribing to audio track")?;

    let source_info = subscriber.info().clone();

eprintln!(
    "source track info: timescale={:?}, max_age={:?}, priority={}",
    source_info.timescale,
    source_info.max_age,
    source_info.priority,
);

    let destination_broadcast = destination_origin
        .create_broadcast(&broadcast_name)
        .context("creating destination broadcast")?;

    destination_broadcast
        .announce(moq_net::origin::Route::default())
        .context("announcing destination broadcast")?;

   // Publish the catalog captured from the source here.
let catalog_track = destination_broadcast.create_track(
    hang::Catalog::DEFAULT_NAME,
    hang::Catalog::default_track_info(),
)?;

let mut catalog_group = catalog_track.append_group()?;
catalog_group.write_frame(catalog_timestamp, catalog_payload)?;
catalog_group.finish()?;



   let destination_track =
    destination_broadcast.create_track(AUDIO_TRACK, source_info)?;

    let bridge_start = tokio::time::Instant::now();
    let mut last_send: Option<tokio::time::Instant> = None;

    eprintln!(
        "Bridging {broadcast_name}/{AUDIO_TRACK}: \
         {source_relay_url} -> {destination_relay_url}"
    );

    loop {
        tokio::select! {
            result = source_connection.closed() => {
                result.context("source relay connection closed")?;
                return Err(anyhow!("source relay connection closed"));
            }
            result = destination_connection.closed() => {
                result.context("destination relay connection closed")?;
                return Err(anyhow!("destination relay connection closed"));
            }
            group = subscriber.recv_group() => {
                let Some(mut input_group) = group? else {
                    break;
                };
                let mut output_group = destination_track.append_group()?;
                let mut pending = None;
                // Keep one frame pending: only the next read tells us whether
                // the pending frame was the group's last frame.
               let mut pending: Option<(Timestamp, Vec<u8>)> = None;

                loop {
                    let frame = tokio::select! {
                        result = source_connection.closed() => {
                            result.context("source relay connection closed")?;
                            return Err(anyhow!("source relay connection closed"));
                        }
                        result = destination_connection.closed() => {
                            result.context("destination relay connection closed")?;
                            return Err(anyhow!("destination relay connection closed"));
                        }
                        result = input_group.read_frame() => result?,
                    };

                    let Some(frame) = frame else {
                        if let Some((timestamp, payload)) = pending.take() {
                            let bytes = payload.len();
                            let now = tokio::time::Instant::now();
                            let elapsed_us = now.duration_since(bridge_start).as_micros();
                            let since_last_us = last_send
                                .map(|last| now.duration_since(last).as_micros())
                                .unwrap_or(0);

                            output_group.write_frame(timestamp, payload)?;
                            eprintln!(
                                "bridge send track={AUDIO_TRACK} elapsed_us={elapsed_us} \
                                 since_last_us={since_last_us} bytes={bytes} group_end=true"
                            );
                            last_send = Some(now);
                        }
                        output_group.finish()?;
                        break;
                    };

                    if let Some((timestamp, payload)) = pending.take() {
                        let bytes = payload.len();
                        let now = tokio::time::Instant::now();
                        let elapsed_us = now.duration_since(bridge_start).as_micros();
                        let since_last_us = last_send
                            .map(|last| now.duration_since(last).as_micros())
                            .unwrap_or(0);

                        output_group.write_frame(timestamp, payload)?;
                        eprintln!(
                            "bridge send track={AUDIO_TRACK} elapsed_us={elapsed_us} \
                             since_last_us={since_last_us} bytes={bytes} group_end=false"
                        );
                        last_send = Some(now);
                    }

                   let timestamp_us = u64::try_from(frame.timestamp.as_micros())
    .context("source timestamp exceeds u64 microseconds")?;
let timestamp = Timestamp::from_micros(timestamp_us)?;
pending = Some((Timestamp::ZERO, frame.payload.to_vec()));
                }
            }
        }
    }
    destination_broadcast.close();
    Ok(())
}


async fn replay(
    relay_url: String,
    file: PathBuf,
    broadcast_name: Option<String>,
    include_tracks: Vec<String>,
    exclude_tracks: Vec<String>,
) -> Result<()> {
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

    let catalog_source = ReplaySource {
        name: CATALOG_TRACK.to_owned(),
        section: container.metadata.catalog.clone(),
        index: None,
    };

    let catalog_entries = load_entries(&file, &catalog_source)?;
    let (_, catalog_offset, catalog_len, _) = catalog_entries
        .first()
        .copied()
        .ok_or_else(|| anyhow!("recording has no initial catalog"))?;

    let catalog_json = read_frame_payload(
        &file,
        container.data_offset,
        &catalog_source.section,
        catalog_offset,
        catalog_len,
    )?;

    let catalog_track = broadcast.create_track(
        hang::Catalog::DEFAULT_NAME,
        hang::Catalog::default_track_info(),
    )?;

    let mut catalog_group = catalog_track.append_group()?;
    catalog_group.write_frame(Timestamp::ZERO, catalog_json)?;
    catalog_group.finish()?;

    let mut prepared = Vec::new();
    let mut total_duration_us: u64 = 0;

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

        let duration_us = entries
            .first()
            .zip(entries.last())
            .map(|(first, last)| last.0.saturating_sub(first.0))
            .unwrap_or(0);

        total_duration_us = total_duration_us.max(duration_us);

        eprintln!(
            "Track {}: {} frames, {}",
            source.name,
            entries.len(),
            format_duration(duration_us / 1_000),
        );

        prepared.push((source, entries));
    }

    if prepared.is_empty() {
        eprintln!("No data tracks selected; replaying catalog only.");
    }

    let playback_start = tokio::time::Instant::now();
    let data_offset = container.data_offset;
    let mut replay_tasks = JoinSet::new();

    for (source, entries) in prepared {
        let track_info = Info::default().with_timescale(Timescale::MICRO);
        let track = broadcast
            .create_track(source.name.as_str(), track_info)
            .with_context(|| format!("creating replay track `{}`", source.name))?;

        let replay_file = file.clone();
        let section = source.section.clone();

        replay_tasks.spawn(async move {
            let track_start_us = entries.first().map(|entry| entry.0).unwrap_or(0);
            let mut input = File::open(&replay_file).context("opening replay file")?;
            let mut group = None;
            let mut group_index: u64 = 0;
            let mut group_frames: u64 = 0;
            let mut last_send: Option<tokio::time::Instant> = None;

            for (timestamp_us, offset, encoded_len, group_end) in entries {
                if encoded_len < 16 {
                    return Err(anyhow!("invalid frame length"));
                }

                let frame_start = data_offset
                    .checked_add(section.offset)
                    .and_then(|v| v.checked_add(offset))
                    .ok_or_else(|| anyhow!("frame offset overflow"))?;

                input.seek(SeekFrom::Start(frame_start))?;

                let frame_timestamp_us = read_u64(&mut input)?;
                let payload_len = read_u64(&mut input)?;

                if 16_u64.checked_add(payload_len) != Some(encoded_len) {
                    return Err(anyhow!("frame length does not match index"));
                }

                if frame_timestamp_us != timestamp_us {
                    return Err(anyhow!("frame timestamp does not match index"));
                }

                let mut payload =
                    vec![0; usize::try_from(payload_len).context("frame too large")?];

                input.read_exact(&mut payload)?;

                let elapsed_us = timestamp_us
                    .checked_sub(track_start_us)
                    .ok_or_else(|| anyhow!("frame timestamp precedes track start"))?;

                let deadline = playback_start + Duration::from_micros(elapsed_us);
                let send_at = deadline.checked_sub(REPLAY_LEAD).unwrap_or(deadline);
                tokio::time::sleep_until(send_at).await;

                let now = tokio::time::Instant::now();
                let sent_us = now.duration_since(playback_start).as_micros();
                let lead_us = deadline.saturating_duration_since(now).as_micros();
                let send_late_us = now.saturating_duration_since(send_at).as_micros();
                let since_last_us = last_send
                    .map(|t| now.duration_since(t).as_micros())
                    .unwrap_or(0);
                last_send = Some(now);

                eprintln!(
                    "replay send track={} media_us={} sent_us={} lead_us={} send_late_us={} since_last_us={} bytes={}",
                    section.name, timestamp_us, sent_us, lead_us, send_late_us, since_last_us, payload_len
                );

                if group.is_none() {
                    group = Some(track.append_group()?);
                    group_index += 1;
                    group_frames = 0;
                }

                group
                    .as_mut()
                    .expect("group was just created")
                    .write_frame(Timestamp::from_micros(elapsed_us)?, payload)?;
                group_frames += 1;

                if group_end {
                    group.take().expect("group exists").finish()?;
                    eprintln!(
                        "replay group track={} index={} frames={}",
                        section.name, group_index, group_frames
                    );
                }
            }

            if group.is_some() {
                return Err(anyhow!("track index ends before final group boundary"));
            }

            Ok::<(), anyhow::Error>(())
        });
    }

    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    let mut completed = false;

    while !completed {
        tokio::select! {
            _ = ticker.tick() => {
                let elapsed_us = playback_start.elapsed().as_micros() as u64;
                eprint!(
                    "\rReplay: {} / {}",
                    format_duration(elapsed_us.min(total_duration_us) / 1_000),
                    format_duration(total_duration_us / 1_000),
                );
                let _ = io::stderr().flush();
            }
            result = replay_tasks.join_next() => {
                match result {
                    Some(result) => result.context("replay task panicked")??,
                    None => completed = true,
                }
            }
            result = connection.closed() => {
                result.context("relay connection closed")?;
                return Err(anyhow!("relay connection closed during replay"));
            }
        }
    }

    eprintln!();
    broadcast.close();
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
    eprintln!("Hang catalog: {}", String::from_utf8_lossy(catalog_json.as_ref()));
    write_single_frame_section(&catalog_path, 0, catalog_json.as_ref())?;

    let (stop_tx, stop_rx) = watch::channel(false);
    let progress = Arc::new(RecordProgress::default());

    // Shared origin makes arrival times comparable across tracks.
    let recording_start = Arc::new(tokio::time::Instant::now());

    let mut tasks = JoinSet::new();
    let mut tracks = Vec::new();

    let track_names = info
        .video
        .renditions
        .keys()
        .chain(info.audio.renditions.keys())
        .cloned()
        .collect::<Vec<_>>();

    for name in track_names {
        if !selected(&name, include_tracks, exclude_tracks) {
            continue;
        }

        eprintln!("Recording track: {name}");

        let track = broadcast.track(&name)?;
        let safe_name = safe_component(&name);
        let safe_broadcast = safe_component(broadcast_name);
        let frames = temp_dir.join(format!("{safe_name}.{safe_broadcast}.frames"));
        let index = temp_dir.join(format!("{safe_name}.{safe_broadcast}.index"));

        tasks.spawn(record_track(
            track,
            frames.clone(),
            index.clone(),
            stop_rx.clone(),
            progress.clone(),
            recording_start.clone(),
        ));

        tracks.push((name, index, frames));
    }

    eprintln!("Recording. Press Ctrl-C to stop.");
    let mut ticker = tokio::time::interval(Duration::from_secs(1));

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = ticker.tick() => {
                eprint!(
                    "\rRecording: {} frames | {} groups | {} bytes",
                    progress.frames.load(Ordering::Relaxed),
                    progress.groups.load(Ordering::Relaxed),
                    progress.bytes.load(Ordering::Relaxed),
                );
                let _ = io::stderr().flush();
            }
        }
    }

    eprintln!();
    let _ = stop_tx.send(true);

    while let Some(result) = tasks.join_next().await {
        result.context("recorder task panicked")??;
    }

    finalize(output, catalog_path, tracks)?;
    eprintln!("Saved recording: {}", output.display());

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
    index_path: PathBuf,
    mut stop: watch::Receiver<bool>,
    progress: Arc<RecordProgress>,
    recording_start: Arc<tokio::time::Instant>,
) -> Result<()> {
    let mut subscriber = track.subscribe(Subscription::default()).await?;
    let mut frames = BufWriter::new(File::create(&frames_path)?);
    let mut index = BufWriter::new(File::create(&index_path)?);
    let mut offset = 0_u64;

    // Used to report gaps between groups as well as within groups.
    let mut previous_frame: Option<(u64, u64)> = None;
    let mut arrival_intervals_us = Vec::<u64>::new();

    'recording: loop {
        let group = tokio::select! {
            _ = stop.changed() => break,
            result = subscriber.recv_group() => result?,
        };

        let Some(mut group) = group else {
            break;
        };

        // Tuple fields: media timestamp in microseconds, observed arrival
        // offset in microseconds, encoded frame bytes.
        let mut buffered: Vec<(u64, u64, Vec<u8>)> = Vec::new();

        loop {
            let frame = tokio::select! {
                _ = stop.changed() => break 'recording,
                result = group.read_frame() => match result {
                    Ok(Some(frame)) => frame,
                    Ok(None) => break,
                    Err(moq_net::Error::Old) => {
                        eprintln!("Skipping old frame/group from {}", frames_path.display());
                        continue 'recording;
                    }
                    Err(err) => return Err(err.into()),
                },
            };

            // This is when read_frame() returned the frame to this task.
            // It is an application-observed arrival time, not a wire timestamp.
            let arrival_us = recording_start.elapsed().as_micros() as u64;

            let timestamp_us = u64::try_from(frame.timestamp.as_micros())
                .context("timestamp exceeds u64 microseconds")?;

            let payload_len = u64::try_from(frame.payload.len())?;
            let mut encoded = Vec::with_capacity(16 + frame.payload.len());
            encoded.extend_from_slice(&timestamp_us.to_be_bytes());
            encoded.extend_from_slice(&payload_len.to_be_bytes());
            encoded.extend_from_slice(&frame.payload);

            buffered.push((timestamp_us, arrival_us, encoded));
        }

        if buffered.is_empty() {
            return Err(anyhow!("received an empty group"));
        }

        let first = buffered.first().expect("group is non-empty");
        let last = buffered.last().expect("group is non-empty");

        let media_gaps_us: Vec<u64> = buffered
            .windows(2)
            .map(|pair| pair[1].0.saturating_sub(pair[0].0))
            .collect();

        let within_group_arrival_gaps_us: Vec<u64> = buffered
            .windows(2)
            .map(|pair| pair[1].1.saturating_sub(pair[0].1))
            .collect();

        let boundary_gaps_us = previous_frame.map(|(previous_media, previous_arrival)| {
            (
                first.0.saturating_sub(previous_media),
                first.1.saturating_sub(previous_arrival),
            )
        });

        arrival_intervals_us.extend(within_group_arrival_gaps_us.iter().copied());

        if let Some((_, arrival_gap)) = boundary_gaps_us {
            arrival_intervals_us.push(arrival_gap);
        }

        eprintln!(
            "{} group: frames={}, media_us={}..{}, arrival_us={}..{}, \
             media_gaps_us={:?}, arrival_gaps_us={:?}, boundary_gaps_us={:?}",
            frames_path.display(),
            buffered.len(),
            first.0,
            last.0,
            first.1,
            last.1,
            media_gaps_us,
            within_group_arrival_gaps_us,
            boundary_gaps_us,
        );

        previous_frame = Some((last.0, last.1));

        let last_position = buffered.len() - 1;
        let mut group_bytes = 0_u64;

        for (position, (timestamp_us, _arrival_us, encoded)) in
            buffered.iter().enumerate()
        {
            let encoded_len = u64::try_from(encoded.len())?;

            index.write_all(&timestamp_us.to_be_bytes())?;
            index.write_all(&offset.to_be_bytes())?;
            index.write_all(&encoded_len.to_be_bytes())?;
            index.write_all(&[u8::from(position == last_position)])?;
            frames.write_all(encoded)?;

            offset = offset
                .checked_add(encoded_len)
                .ok_or_else(|| anyhow!("offset overflow"))?;

            group_bytes += encoded_len;
        }

        progress
            .frames
            .fetch_add(buffered.len() as u64, Ordering::Relaxed);
        progress.groups.fetch_add(1, Ordering::Relaxed);
        progress.bytes.fetch_add(group_bytes, Ordering::Relaxed);
    }

    frames.flush()?;
    index.flush()?;

    summarize_intervals(&frames_path, &arrival_intervals_us);

    Ok(())
}

fn summarize_intervals(track_path: &Path, intervals_us: &[u64]) {
    if intervals_us.is_empty() {
        eprintln!(
            "{} arrival interval summary: no intervals captured",
            track_path.display()
        );
        return;
    }

    let mut sorted = intervals_us.to_vec();
    sorted.sort_unstable();

    let count = sorted.len();
    let min = sorted[0];
    let max = sorted[count - 1];
    let median = sorted[count / 2];
    let average = sorted.iter().map(|&v| v as u128).sum::<u128>() / count as u128;

    eprintln!(
        "{} arrival interval summary: count={}, min={}us, median={}us, \
         average={}us, max={}us",
        track_path.display(),
        count,
        min,
        median,
        average,
        max,
    );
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

        offset = offset
            .checked_add(length)
            .ok_or_else(|| anyhow!("size overflow"))?;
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

fn read_container(path: &Path) -> Result<Container> {
    let mut file = File::open(path)?;

    let mut magic = [0_u8; 7];
    file.read_exact(&mut magic)?;

    if &magic != MAGIC {
        return Err(anyhow!("not a MOQFILE container"));
    }

    let mut version = [0_u8; 4];
    file.read_exact(&mut version)?;

    if u32::from_be_bytes(version) != VERSION {
        return Err(anyhow!("unsupported container version"));
    }

    let metadata_len =
        usize::try_from(read_u64(&mut file)?).context("metadata too large")?;

    let mut bytes = vec![0; metadata_len];
    file.read_exact(&mut bytes)?;

    let metadata: Metadata = serde_json::from_slice(&bytes)?;

    if metadata.container_version != VERSION {
        return Err(anyhow!("metadata/container version mismatch"));
    }

    Ok(Container {
        metadata,
        data_offset: 19_u64
            .checked_add(metadata_len as u64)
            .ok_or_else(|| anyhow!("container data offset overflow"))?,
    })
}

fn load_entries(path: &Path, source: &ReplaySource) -> Result<Vec<IndexEntry>> {
    let mut file = File::open(path)?;
    let data_offset = container_data_offset(path)?;

    if let Some(index) = &source.index {
        if index.length % INDEX_ENTRY_SIZE != 0 {
            return Err(anyhow!("index length is not a multiple of entry size"));
        }

        let start = data_offset
            .checked_add(index.offset)
            .ok_or_else(|| anyhow!("index offset overflow"))?;

        file.seek(SeekFrom::Start(start))?;

        let count = index.length / INDEX_ENTRY_SIZE;
        let mut entries =
            Vec::with_capacity(usize::try_from(count).context("too many index entries")?);

        for _ in 0..count {
            let timestamp = read_u64(&mut file)?;
            let offset = read_u64(&mut file)?;
            let encoded_len = read_u64(&mut file)?;

            let mut flag = [0_u8; 1];
            file.read_exact(&mut flag)?;

            if flag[0] > 1 {
                return Err(anyhow!("invalid group-end flag"));
            }

            entries.push((timestamp, offset, encoded_len, flag[0] == 1));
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

            entries.push((timestamp, offset, encoded_len, true));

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
        return Err(anyhow!("catalog frame length does not match section"));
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
    (include.is_empty() || include.iter().any(|track| track == name))
        && !exclude.iter().any(|track| track == name)
}

fn read_u64(reader: &mut impl Read) -> Result<u64> {
    let mut bytes = [0_u8; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_be_bytes(bytes))
}

fn format_duration(milliseconds: u64) -> String {
    let total_seconds = milliseconds / 1000;
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;

    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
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
