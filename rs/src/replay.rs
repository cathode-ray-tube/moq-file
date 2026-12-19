use anyhow::{anyhow, Context};
use moq_net::{track::Info, Timestamp, Timescale};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    time::Duration,
};
use tokio::task::JoinSet;

use crate::{
    container::{load_entries, read_container, read_frame_payload, read_u64},
    format::{ReplaySource, CATALOG_TRACK},
    integrity::{decode_public_key, SignatureAlgorithm},
    util::{format_duration, selected},
    ReplayOptions,
};

pub(crate) async fn replay_impl(options: ReplayOptions) -> anyhow::Result<()> {
    let ReplayOptions {
        relay_url,
        file,
        broadcast_name,
        include_tracks,
        exclude_tracks,
        verify,
        public_key,
    } = options;

    if !verify && public_key.is_some() {
        return Err(anyhow!(
            "cannot supply --public-key when verification is disabled"
        ));
    }

    let trusted_key = public_key
        .as_deref()
        .map(parse_trusted_public_key)
        .transpose()?;

    let route_name = broadcast_name.unwrap_or_else(|| {
        file.file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("replay")
            .to_owned()
    });

    // Verification happens before creating or announcing the replay broadcast.
    let container = read_container(&file, verify, trusted_key)?;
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
    let catalog_entries = load_entries(&file, &catalog_source, container.data_offset)?;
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
        let entries = load_entries(&file, &source, container.data_offset)?;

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

            for (timestamp_us, offset, encoded_len, group_end) in entries {
                if encoded_len < 16 {
                    return Err(anyhow!("invalid frame length"));
                }

                let frame_start = data_offset
                    .checked_add(section.offset)
                    .and_then(|value| value.checked_add(offset))
                    .ok_or_else(|| anyhow!("frame offset overflow"))?;
                input.seek(SeekFrom::Start(frame_start))?;

                let frame_timestamp_us = read_u64(&mut input)?;
                let payload_len = read_u64(&mut input)?;
                if 16_u64.checked_add(payload_len) != Some(encoded_len) {
                    return Err(anyhow!("frame length does not match index"));
                }

                let mut payload =
                    vec![0; usize::try_from(payload_len).context("frame too large")?];
                input.read_exact(&mut payload)?;

                if frame_timestamp_us != timestamp_us {
                    return Err(anyhow!("frame timestamp does not match index"));
                }

                let elapsed_us = timestamp_us
                    .checked_sub(track_start_us)
                    .ok_or_else(|| anyhow!("frame timestamp precedes track start"))?;

                tokio::time::sleep_until(
                    playback_start + Duration::from_micros(elapsed_us),
                )
                .await;

                if group.is_none() {
                    group = Some(track.append_group()?);
                }

                group
                    .as_mut()
                    .expect("group was just created")
                    .write_frame(Timestamp::from_micros(frame_timestamp_us)?, payload)?;

                if group_end {
                    group.take().expect("group exists").finish()?;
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

fn parse_trusted_public_key(
    encoded: &str,
) -> anyhow::Result<(SignatureAlgorithm, Vec<u8>)> {
    let decoded = hex::decode(encoded).context("decoding --public-key hex")?;

    let algorithm = match decoded.len() {
        32 => SignatureAlgorithm::Ed25519,
        1_312 => SignatureAlgorithm::MlDsa44,
        1_952 => SignatureAlgorithm::MlDsa65,
        2_592 => SignatureAlgorithm::MlDsa87,
        length => {
            return Err(anyhow!(
                "unsupported public-key length: {length} bytes"
            ));
        }
    };

    // Also centralizes the algorithm-specific length validation.
    let key = decode_public_key(algorithm, encoded)?;
    Ok((algorithm, key))
}

