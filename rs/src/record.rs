use anyhow::{anyhow, Context, Result};
use moq_net::track::Subscription;
use std::{
    fs::{self, File},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{sync::watch, task::JoinSet};

use crate::{
    container::{finalize, write_single_frame_section},
    util::{safe_component, selected},
    RecordOptions,
};

#[derive(Default)]
struct RecordProgress {
    frames: AtomicU64,
    groups: AtomicU64,
    bytes: AtomicU64,
}

pub(crate) async fn record_impl(options: RecordOptions) -> Result<()> {
    let RecordOptions {
        relay_url,
        broadcast_name,
        output,
        include_tracks,
        exclude_tracks,
    } = options;

    let output = output.unwrap_or_else(|| {
        PathBuf::from("recordings")
            .join(format!("{}.moq", safe_component(&broadcast_name)))
    });

    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let temp_dir = parent.join(format!(
        ".{}.recording",
        safe_component(&broadcast_name)
    ));
    fs::create_dir_all(&temp_dir)?;

    let origin = moq_tokio::origin::spawn();
    let consumer = origin.consume();
    let url = url::Url::parse(&relay_url).context("parsing relay URL")?;
    let client = moq_tokio::connect::Config::default()
        .init(Default::default())
        .context("initializing MoQ client")?;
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
    .context("timed out waiting for broadcast")?
    .context("waiting for broadcast")?;

    let mut catalog = hang::Catalog::<()>::subscribe(&broadcast)
        .await
        .context("subscribing to catalog")?;

    let info = catalog
        .next()
        .await
        .context("reading catalog")?
        .ok_or_else(|| anyhow!("catalog track ended without a catalog"))?;

    let catalog_path = temp_dir.join("catalog.moq");
    let catalog_json = info.to_json().context("serializing catalog")?;
    write_single_frame_section(&catalog_path, 0, catalog_json.as_ref())
        .context("writing catalog")?;

    let (stop_tx, stop_rx) = watch::channel(false);
    let progress = Arc::new(RecordProgress::default());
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

        let track = broadcast
            .track(&name)
            .with_context(|| format!("looking up track {name}"))?;

        let safe_name = safe_component(&name);
        let safe_broadcast = safe_component(broadcast_name);
        let frames = temp_dir.join(format!("{safe_name}.{safe_broadcast}.frames"));
        let index = temp_dir.join(format!("{safe_name}.{safe_broadcast}.index"));

        tasks.spawn(record_track(
            name.clone(),
            track,
            frames.clone(),
            index.clone(),
            stop_rx.clone(),
            progress.clone(),
        ));
        tracks.push((name, index, frames));
    }

    eprintln!("Recording. Press Ctrl-C to stop.");
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    let mut task_error = None;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,

            result = tasks.join_next(), if !tasks.is_empty() => {
                match result {
                    Some(Ok(Ok(()))) => {}
                    Some(Ok(Err(err))) => {
                        task_error = Some(err);
                        break;
                    }
                    Some(Err(err)) => {
                        task_error = Some(anyhow!("recorder task panicked: {err}"));
                        break;
                    }
                    None => break,
                }
            }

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
        let err = match result {
            Ok(Ok(())) => continue,
            Ok(Err(err)) => err,
            Err(err) => anyhow!("recorder task panicked: {err}"),
        };

        if task_error.is_none() {
            task_error = Some(err);
        }
    }

    finalize(output, catalog_path, tracks).context("finalizing recording")?;

    if let Some(err) = task_error {
        return Err(err);
    }

    eprintln!("Saved recording: {}", output.display());
    Ok(())
}

async fn record_track(
    track_name: String,
    track: moq_net::track::Consumer,
    frames_path: PathBuf,
    index_path: PathBuf,
    mut stop: watch::Receiver<bool>,
    progress: Arc<RecordProgress>,
) -> Result<()> {
    let mut subscriber = track
        .subscribe(Subscription::default())
        .await
        .with_context(|| format!("subscribing to track {track_name}"))?;

    let mut frames = BufWriter::new(
        File::create(&frames_path)
            .with_context(|| format!("creating frames file {}", frames_path.display()))?,
    );
    let mut index = BufWriter::new(
        File::create(&index_path)
            .with_context(|| format!("creating index file {}", index_path.display()))?,
    );
    let mut offset = 0_u64;
    let mut group_number = 0_u64;

    'recording: loop {
        let group = tokio::select! {
            _ = stop.changed() => break,
            result = subscriber.recv_group() => match result {
                Ok(group) => group,
                Err(moq_net::Error::Old) => {
                    eprintln!("track={track_name} recv_group=old; retrying");

                    tokio::select! {
                        _ = stop.changed() => break,
                        _ = tokio::time::sleep(Duration::from_millis(100)) => continue,
                    }
                }
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("receiving group on track {track_name}"));
                }
            },
        };

        let Some(mut group) = group else {
            break;
        };

        group_number += 1;

        let mut buffered: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut end_reason = "complete";
        let mut stopping = false;
        let mut discard_group = false;

        loop {
            let frame = tokio::select! {
                _ = stop.changed() => {
                    end_reason = "stopped";
                    stopping = true;
                    break;
                }
                result = group.read_frame() => match result {
                    Ok(Some(frame)) => frame,
                    Ok(None) => break,
                    Err(moq_net::Error::Old) => {
                        end_reason = "old";
                        discard_group = true;
                        break;
                    }
                    Err(err) => {
                        return Err(err).with_context(|| {
                            format!(
                                "reading frame from group {group_number} on track {track_name}"
                            )
                        });
                    }
                }
            };

            let timestamp_us = frame.timestamp.value();
            let payload_len = u64::try_from(frame.payload.len())
                .context("frame payload length does not fit in u64")?;

            let mut encoded = Vec::with_capacity(16 + frame.payload.len());
            encoded.extend_from_slice(&timestamp_us.to_be_bytes());
            encoded.extend_from_slice(&payload_len.to_be_bytes());
            encoded.extend_from_slice(&frame.payload);
            buffered.push((timestamp_us, encoded));
        }

        let first_timestamp = buffered.first().map(|(timestamp, _)| *timestamp);
        let last_timestamp = buffered.last().map(|(timestamp, _)| *timestamp);

        eprintln!(
            "track={track_name} group={group_number} frames={} \
             first_ts={first_timestamp:?} last_ts={last_timestamp:?} end={end_reason}",
            buffered.len(),
        );

        // An old group may have been only partly read. Do not write it as
        // a complete group; move on to the next group instead.
        if discard_group {
            continue 'recording;
        }

        if !buffered.is_empty() {
            let last = buffered.len() - 1;
            let mut group_bytes = 0_u64;

            for (position, (timestamp_us, encoded)) in buffered.iter().enumerate() {
                let encoded_len = u64::try_from(encoded.len())
                    .context("encoded frame length does not fit in u64")?;

                index.write_all(&timestamp_us.to_be_bytes())?;
                index.write_all(&offset.to_be_bytes())?;
                index.write_all(&encoded_len.to_be_bytes())?;
                index.write_all(&[u8::from(position == last)])?;
                frames.write_all(encoded)?;

                offset = offset
                    .checked_add(encoded_len)
                    .ok_or_else(|| anyhow!("offset overflow"))?;
                group_bytes = group_bytes
                    .checked_add(encoded_len)
                    .ok_or_else(|| anyhow!("group byte count overflow"))?;
            }

            progress
                .frames
                .fetch_add(buffered.len() as u64, Ordering::Relaxed);
            progress.groups.fetch_add(1, Ordering::Relaxed);
            progress.bytes.fetch_add(group_bytes, Ordering::Relaxed);
        }

        if stopping || *stop.borrow() {
            break 'recording;
        }
    }

    frames.flush().context("flushing frames file")?;
    index.flush().context("flushing index file")?;
    Ok(())
}
