pub mod cli;

mod container;
mod format;
mod integrity;
mod record;
mod replay;
mod util;

use std::path::PathBuf;

/// Options for recording a MoQ broadcast.
#[derive(Debug, Clone)]
pub struct RecordOptions {
    pub relay_url: String,
    pub broadcast_name: String,
    /// Defaults to `recordings/<hex-encoded-broadcast-name>.moq`.
    pub output: Option<PathBuf>,
    pub include_tracks: Vec<String>,
    pub exclude_tracks: Vec<String>,
    /// Signature algorithm: `ed25519`, `mldsa44`, `mldsa65`, or `mldsa87`.
    pub signing_algorithm: Option<String>,
    /// A 64-character hex seed, or a path to a labeled seed file.
    pub signing_seed: Option<String>,
}

/// Options for replaying a recording to a MoQ relay.
#[derive(Debug, Clone)]
pub struct ReplayOptions {
    pub relay_url: String,
    pub file: PathBuf,
    /// Defaults to the recording file's stem.
    pub broadcast_name: Option<String>,
    pub include_tracks: Vec<String>,
    pub exclude_tracks: Vec<String>,
    /// Verify section hashes and any signature. Defaults to `true`.
    pub verify: bool,
    /// Hex-encoded trusted public key; its algorithm is inferred from its length.
    pub public_key: Option<String>,
}

/// Record a broadcast. Stops on Ctrl-C, finishes the current group, and writes
/// the completed recording to the requested output path.
pub async fn record(options: RecordOptions) -> anyhow::Result<()> {
    record::record_impl(options).await
}

/// Replay a recording to a relay.
pub async fn replay(options: ReplayOptions) -> anyhow::Result<()> {
    replay::replay_impl(options).await
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use std::fs;

    use crate::{
        container::{
            finalize, load_entries, read_container, read_frame_payload,
            write_single_frame_section
        },
        format::{ReplaySource, CATALOG_TRACK, VERSION},
        util::{format_duration, safe_component, selected},
    };

    #[test]
    fn safe_component_is_hex_encoded() {
        assert_eq!(safe_component("audio/main"), "617564696f2f6d61696e");
        assert_eq!(safe_component(""), "empty");
    }

    #[test]
    fn selected_applies_include_and_exclude_filters() {
        assert!(selected("video", &[], &[]));
        assert!(selected("video", &["video".into()], &[]));
        assert!(!selected("audio", &["video".into()], &[]));
        assert!(!selected("video", &[], &["video".into()]));
        assert!(!selected(
            "video",
            &["video".into()],
            &["video".into()]
        ));
    }

    #[test]
    fn formats_durations() {
        assert_eq!(format_duration(0), "00:00");
        assert_eq!(format_duration(61_000), "01:01");
        assert_eq!(format_duration(3_661_000), "01:01:01");
    }

    #[test]
    fn container_round_trips_catalog_and_indexed_track() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let catalog_path = temp.path().join("catalog.frames");
        let frames_path = temp.path().join("video.frames");
        let index_path = temp.path().join("video.index");
        let output_path = temp.path().join("recording.moq");

        let catalog_payload = br#"{"video":{"renditions":{"video":{}}}}"#;
        write_single_frame_section(&catalog_path, 0, catalog_payload)?;

        let track_payload = b"frame-payload";
        let encoded = {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&42_u64.to_be_bytes());
            bytes.extend_from_slice(&(track_payload.len() as u64).to_be_bytes());
            bytes.extend_from_slice(track_payload);
            bytes
        };
        fs::write(&frames_path, &encoded)?;

        let mut index = Vec::new();
        index.extend_from_slice(&42_u64.to_be_bytes()); // timestamp
        index.extend_from_slice(&0_u64.to_be_bytes()); // frame offset
        index.extend_from_slice(&(encoded.len() as u64).to_be_bytes()); // encoded length
        index.push(1); // ends the group
        fs::write(&index_path, index)?;

        finalize(
            &output_path,
            catalog_path,
            vec![("video".to_owned(), index_path, frames_path)],
        )?;

        let container = read_container(&output_path)?;
        assert_eq!(container.metadata.container_version, VERSION);
        assert_eq!(container.metadata.tracks.len(), 1);
        assert_eq!(container.metadata.tracks[0].name, "video");

        let catalog_source = ReplaySource {
            name: CATALOG_TRACK.to_owned(),
            section: container.metadata.catalog.clone(),
            index: None,
        };
        let catalog_entries = load_entries(&output_path, &catalog_source)?;
        assert_eq!(catalog_entries.len(), 1);

        let catalog = read_frame_payload(
            &output_path,
            container.data_offset,
            &catalog_source.section,
            catalog_entries[0].1,
            catalog_entries[0].2,
        )?;
        assert_eq!(catalog, catalog_payload);

        let track = &container.metadata.tracks[0];
        let track_source = ReplaySource {
            name: track.name.clone(),
            section: track.frames.clone(),
            index: Some(track.index.clone()),
        };
        let entries = load_entries(&output_path, &track_source)?;
        assert_eq!(entries, vec![(42, 0, encoded.len() as u64, true)]);

        let payload = read_frame_payload(
            &output_path,
            container.data_offset,
            &track.frames,
            entries[0].1,
            entries[0].2,
        )?;
        assert_eq!(payload, track_payload);

        Ok(())
    }

    #[test]
    fn rejects_invalid_magic() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("invalid.moq");
        fs::write(&path, b"not-a-moq-file")?;

        assert!(read_container(&path).is_err());
        Ok(())
    }
}
