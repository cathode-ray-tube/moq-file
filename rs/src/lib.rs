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
    /// Hex-encoded trusted public key. Its algorithm is inferred from its length.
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
    use std::{
        fs::{self, File, OpenOptions},
        io::{Read, Seek, SeekFrom, Write},
        path::{Path, PathBuf},
    };

    use crate::{
        container::{
            finalize, load_entries, read_container, read_frame_payload,
            write_single_frame_section,
        },
        format::{
            ReplaySource, CATALOG_TRACK, INTEGRITY_MAGIC, MAGIC, VERSION,
        },
        integrity::{
            derive_signing_identity, merkle_root, parse_seed, IntegrityManifest,
            SectionHash, SignatureAlgorithm,
        },
        util::{format_duration, safe_component, selected},
    };

    struct Fixture {
        _dir: tempfile::TempDir,
        output: PathBuf,
        catalog_payload: Vec<u8>,
        encoded_frame: Vec<u8>,
        track_payload: Vec<u8>,
    }

    fn make_fixture(
        signing: Option<(SignatureAlgorithm, [u8; 32])>,
    ) -> Result<Fixture> {
        let dir = tempfile::tempdir()?;
        let catalog_path = dir.path().join("catalog.frames");
        let frames_path = dir.path().join("video.frames");
        let index_path = dir.path().join("video.index");
        let output = dir.path().join("recording.moq");

        let catalog_payload = br#"{"video":{"renditions":{"video":{}}}}"#.to_vec();
        write_single_frame_section(&catalog_path, 0, &catalog_payload)?;

        let track_payload = b"frame-payload".to_vec();
        let mut encoded_frame = Vec::new();
        encoded_frame.extend_from_slice(&42_u64.to_be_bytes());
        encoded_frame.extend_from_slice(&(track_payload.len() as u64).to_be_bytes());
        encoded_frame.extend_from_slice(&track_payload);
        fs::write(&frames_path, &encoded_frame)?;

        let mut index = Vec::new();
        index.extend_from_slice(&42_u64.to_be_bytes()); // timestamp
        index.extend_from_slice(&0_u64.to_be_bytes()); // frame offset
        index.extend_from_slice(&(encoded_frame.len() as u64).to_be_bytes());
        index.push(1); // ends the group
        fs::write(&index_path, index)?;

        finalize(
            &output,
            catalog_path,
            vec![("video".to_owned(), index_path, frames_path)],
            signing,
        )?;

        Ok(Fixture {
            _dir: dir,
            output,
            catalog_payload,
            encoded_frame,
            track_payload,
        })
    }

    fn flip_byte(path: &Path, offset: u64) -> Result<()> {
        let mut file = OpenOptions::new().read(true).write(true).open(path)?;
        file.seek(SeekFrom::Start(offset))?;
        let mut byte = [0_u8; 1];
        file.read_exact(&mut byte)?;
        byte[0] ^= 0x01;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(&byte)?;
        file.flush()?;
        Ok(())
    }

   fn read_manifest(path: &Path) -> Result<IntegrityManifest> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();

    if file_len < 15 {
        anyhow::bail!("file is too short to contain an integrity trailer");
    }

    // Find the trailer marker, then read the 8-byte manifest length
    // immediately after its 7 bytes.
    let mut file_bytes = Vec::new();
    file.read_to_end(&mut file_bytes)?;

    let marker_offset = file_bytes
        .windows(INTEGRITY_MAGIC.len())
        .rposition(|window| window == INTEGRITY_MAGIC)
        .ok_or_else(|| anyhow::anyhow!("trailer marker not found"))?;

    let length_offset = marker_offset + INTEGRITY_MAGIC.len();
    let length_end = length_offset + 8;
    let length_bytes: [u8; 8] = file_bytes
        .get(length_offset..length_end)
        .ok_or_else(|| anyhow::anyhow!("truncated manifest length"))?
        .try_into()?;

    let manifest_len = u64::from_be_bytes(length_bytes);
    let manifest_start = u64::try_from(length_end)?;
    let manifest_end = manifest_start
        .checked_add(manifest_len)
        .ok_or_else(|| anyhow::anyhow!("manifest length overflow"))?;

    if manifest_end != file_len {
        anyhow::bail!("manifest length does not match file size");
    }

    let start = usize::try_from(manifest_start)?;
    let end = usize::try_from(manifest_end)?;
    Ok(serde_json::from_slice(&file_bytes[start..end])?)
}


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
    fn unsigned_v3_container_round_trips_sections_and_indexes() -> Result<()> {
        let fixture = make_fixture(None)?;
        let container = read_container(&fixture.output, true, None)?;

        assert_eq!(container.metadata.container_version, VERSION);
        assert_eq!(container.metadata.tracks.len(), 1);
        assert_eq!(container.metadata.tracks[0].name, "video");

        let catalog_source = ReplaySource {
            name: CATALOG_TRACK.to_owned(),
            section: container.metadata.catalog.clone(),
            index: None,
        };
        let catalog_entries =
            load_entries(&fixture.output, &catalog_source, container.data_offset)?;
        assert_eq!(catalog_entries.len(), 1);

        let catalog = read_frame_payload(
            &fixture.output,
            container.data_offset,
            &catalog_source.section,
            catalog_entries[0].1,
            catalog_entries[0].2,
        )?;
        assert_eq!(catalog, fixture.catalog_payload);

        let track = &container.metadata.tracks[0];
        let track_source = ReplaySource {
            name: track.name.clone(),
            section: track.frames.clone(),
            index: Some(track.index.clone()),
        };
        let entries = load_entries(&fixture.output, &track_source, container.data_offset)?;
        assert_eq!(
            entries,
            vec![(42, 0, fixture.encoded_frame.len() as u64, true)]
        );

        let payload = read_frame_payload(
            &fixture.output,
            container.data_offset,
            &track.frames,
            entries[0].1,
            entries[0].2,
        )?;
        assert_eq!(payload, fixture.track_payload);

        Ok(())
    }

    #[test]
    fn unsigned_v3_manifest_has_hashes_but_no_signature() -> Result<()> {
        let fixture = make_fixture(None)?;
        let manifest = read_manifest(&fixture.output)?;

        assert!(!manifest.sections.is_empty());
        assert!(manifest.signature.is_none());
        assert_eq!(manifest.merkle_root.len(), 64);
        Ok(())
    }

    #[test]
    fn every_signature_algorithm_round_trips() -> Result<()> {
        let algorithms = [
            SignatureAlgorithm::Ed25519,
            SignatureAlgorithm::MlDsa44,
            SignatureAlgorithm::MlDsa65,
            SignatureAlgorithm::MlDsa87,
        ];

        for (index, algorithm) in algorithms.into_iter().enumerate() {
            let mut seed = [0_u8; 32];
            seed[0] = u8::try_from(index + 1)?;

            let fixture = make_fixture(Some((algorithm, seed)))?;
            let identity = derive_signing_identity(algorithm, &seed)?;
            let trusted_key = Some((algorithm, identity.public_key));

            read_container(&fixture.output, true, trusted_key)?;
            assert!(read_manifest(&fixture.output)?.signature.is_some());
        }

        Ok(())
    }

    #[test]
    fn wrong_trusted_key_is_rejected() -> Result<()> {
        let algorithm = SignatureAlgorithm::Ed25519;
        let seed = [7_u8; 32];
        let fixture = make_fixture(Some((algorithm, seed)))?;

        let wrong_identity = derive_signing_identity(algorithm, &[8_u8; 32])?;
        assert!(read_container(
            &fixture.output,
            true,
            Some((algorithm, wrong_identity.public_key)),
        )
        .is_err());

        Ok(())
    }

    #[test]
    fn verification_disabled_skips_content_hashes_but_still_parses_file() -> Result<()> {
        let fixture = make_fixture(None)?;
        let container = read_container(&fixture.output, true, None)?;
        let catalog_offset = container
            .data_offset
            .checked_add(container.metadata.catalog.offset)
            .ok_or_else(|| anyhow::anyhow!("catalog offset overflow"))?;

        flip_byte(&fixture.output, catalog_offset)?;

        assert!(read_container(&fixture.output, true, None).is_err());
        assert!(read_container(&fixture.output, false, None).is_ok());
        Ok(())
    }

    #[test]
    fn public_key_is_rejected_when_verification_is_disabled() -> Result<()> {
        let fixture = make_fixture(None)?;
        assert!(read_container(
            &fixture.output,
            false,
            Some((SignatureAlgorithm::Ed25519, vec![0_u8; 32])),
        )
        .is_err());
        Ok(())
    }

    #[test]
    fn altered_catalog_index_and_frames_fail_verification() -> Result<()> {
        for section_kind in ["catalog", "index", "frames"] {
            let fixture = make_fixture(None)?;
            let container = read_container(&fixture.output, true, None)?;

            let descriptor = match section_kind {
                "catalog" => &container.metadata.catalog,
                "index" => &container.metadata.tracks[0].index,
                "frames" => &container.metadata.tracks[0].frames,
                _ => unreachable!(),
            };
            let absolute_offset = container
                .data_offset
                .checked_add(descriptor.offset)
                .ok_or_else(|| anyhow::anyhow!("section offset overflow"))?;

            flip_byte(&fixture.output, absolute_offset)?;
            assert!(
                read_container(&fixture.output, true, None).is_err(),
                "tampered {section_kind} should fail verification"
            );
        }

        Ok(())
    }

    #[test]
    fn altered_metadata_fails_verification_or_structural_parsing() -> Result<()> {
        let fixture = make_fixture(None)?;

        // The metadata begins immediately after the fixed header. Altering a
        // byte may make JSON parsing fail, or it may parse and fail integrity.
        flip_byte(&fixture.output, 19)?;
        assert!(read_container(&fixture.output, true, None).is_err());

        Ok(())
    }

    #[test]
    fn malformed_or_truncated_trailer_is_rejected() -> Result<()> {
        let fixture = make_fixture(None)?;
        let original = fs::read(&fixture.output)?;

        // Truncating the final byte makes the declared manifest length invalid.
        fs::write(&fixture.output, &original[..original.len() - 1])?;
        assert!(read_container(&fixture.output, false, None).is_err());

        fs::write(&fixture.output, &original)?;
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fixture.output)?;
        let trailer_marker_offset = original
            .windows(INTEGRITY_MAGIC.len())
            .rposition(|window| window == INTEGRITY_MAGIC)
            .ok_or_else(|| anyhow::anyhow!("trailer marker not found"))?;
        file.seek(SeekFrom::Start(trailer_marker_offset as u64))?;
        file.write_all(b"BADMARK")?;
        file.flush()?;

        assert!(read_container(&fixture.output, false, None).is_err());
        Ok(())
    }

    #[test]
    fn seed_parsing_accepts_bare_and_labeled_seed_and_rejects_mismatch() -> Result<()> {
        let seed_hex = "ab".repeat(32);
        let expected = [0xab_u8; 32];

        assert_eq!(
            parse_seed(&seed_hex, SignatureAlgorithm::MlDsa65)?,
            expected
        );
        assert_eq!(
            parse_seed(
                &format!("mldsa65\n{seed_hex}"),
                SignatureAlgorithm::MlDsa65
            )?,
            expected
        );
        assert!(parse_seed(
            &format!("mldsa44\n{seed_hex}"),
            SignatureAlgorithm::MlDsa65
        )
        .is_err());
        assert!(parse_seed("abcd", SignatureAlgorithm::Ed25519).is_err());

        Ok(())
    }

    #[test]
    fn merkle_root_handles_one_two_and_odd_leaf_counts() -> Result<()> {
        let sections = |count: usize| {
            (0..count)
                .map(|index| SectionHash {
                    name: format!("section-{index}"),
                    offset: (index as u64) * 10,
                    length: 5,
                    hash: hex::encode([u8::try_from(index + 1).unwrap(); 32]),
                })
                .collect::<Vec<_>>()
        };

        assert_eq!(merkle_root(&sections(1))?, [1_u8; 32]);
        assert_ne!(merkle_root(&sections(2))?, [0_u8; 32]);
        assert_ne!(merkle_root(&sections(3))?, [0_u8; 32]);
        assert!(merkle_root(&[]).is_err());

        Ok(())
    }

    #[test]
    fn rejects_invalid_magic_and_unsupported_version() -> Result<()> {
        let dir = tempfile::tempdir()?;

        let invalid_magic = dir.path().join("invalid-magic.moq");
        fs::write(&invalid_magic, b"not-a-moq-file")?;
        assert!(read_container(&invalid_magic, true, None).is_err());

        let invalid_version = dir.path().join("invalid-version.moq");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&(VERSION + 1).to_be_bytes());
        bytes.extend_from_slice(&0_u64.to_be_bytes());
        fs::write(&invalid_version, bytes)?;
        assert!(read_container(&invalid_version, true, None).is_err());

        Ok(())
    }
}
