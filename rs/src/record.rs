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
    write_single_frame_section(&catalog_path, 0, catalog_json.as_ref())?;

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

    finalize(output, catalog_path, tracks)?;

    if let Some(err) = task_error {
        return Err(err);
    }

    eprintln!("Saved recording: {}", output.display());
    Ok(())
}

async fn record_track(
    track: moq_net::track::Consumer,
    frames_path: PathBuf,
    index_path: PathBuf,
    mut stop: watch::Receiver<bool>,
    progress: Arc<RecordProgress>,
) -> Result<()> {
    let mut subscriber = track
        .subscribe(Subscription::default())
        .await
        .context("subscribing to track")?;
    let mut frames = BufWriter::new(File::create(&frames_path)?);
    let mut index = BufWriter::new(File::create(&index_path)?);
    let mut offset = 0_u64;

    'recording: loop {
        let group = tokio::select! {
            _ = stop.changed() => break,
            result = subscriber.recv_group() => match result {
                Ok(group) => group,
                Err(moq_net::Error::Old) => continue,
                Err(err) => return Err(err.into()),
            },
        };

        let Some(mut group) = group else {
            break;
        };

        let mut buffered: Vec<(u64, Vec<u8>)> = Vec::new();

        // Once a group has been received, read through its boundary before
        // honoring the stop request, so its final index entry is marked.
        loop {
            let frame = match group.read_frame().await {
                Ok(Some(frame)) => frame,
                Ok(None) | Err(moq_net::Error::Old) => break,
                Err(err) => return Err(err.into()),
            };

            let timestamp_us = frame.timestamp.value();
            let payload_len = u64::try_from(frame.payload.len())?;
            let mut encoded = Vec::with_capacity(16 + frame.payload.len());
            encoded.extend_from_slice(&timestamp_us.to_be_bytes());
            encoded.extend_from_slice(&payload_len.to_be_bytes());
            encoded.extend_from_slice(&frame.payload);
            buffered.push((timestamp_us, encoded));
        }

        if !buffered.is_empty() {
            let last = buffered.len() - 1;
            let mut group_bytes = 0_u64;

            for (position, (timestamp_us, encoded)) in buffered.iter().enumerate() {
                let encoded_len = u64::try_from(encoded.len())?;
                index.write_all(&timestamp_us.to_be_bytes())?;
                index.write_all(&offset.to_be_bytes())?;
                index.write_all(&encoded_len.to_be_bytes())?;
                index.write_all(&[u8::from(position == last)])?;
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

        if *stop.borrow() {
            break 'recording;
        }
    }

    frames.flush()?;
    index.flush()?;
    Ok(())
}
