use anyhow::{anyhow, Context, Result};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use crate::{
    format::{
        Container, IndexEntry, Metadata, ReplaySource, SectionDescriptor, TrackMetadata,
        INDEX_ENTRY_SIZE, INTEGRITY_MAGIC, MAGIC, VERSION,
    },
    integrity::{
        decode_public_key, derive_signing_identity, hash_file_range, merkle_root, sign,
        signing_message, verify_signature, IntegrityManifest, SignatureAlgorithm,
        SignatureManifest,
    },
};

const FIXED_HEADER_LEN: u64 = 19;
const TRAILER_HEADER_LEN: u64 = 15;

pub(crate) struct TempSection {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
}

pub(crate) fn write_single_frame_section(
    path: &Path,
    timestamp: u64,
    payload: &[u8],
) -> Result<()> {
    let mut output = BufWriter::new(File::create(path)?);
    output.write_all(&timestamp.to_be_bytes())?;
    output.write_all(&u64::try_from(payload.len())?.to_be_bytes())?;
    output.write_all(payload)?;
    output.flush()?;
    Ok(())
}

pub(crate) fn finalize(
    output_path: &Path,
    catalog_path: PathBuf,
    tracks: Vec<(String, PathBuf, PathBuf)>,
    signing: Option<(SignatureAlgorithm, [u8; 32])>,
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
    let mut descriptors = HashMap::new();

    for section in &sections {
        let length = fs::metadata(&section.path)?.len();
        let end = offset
            .checked_add(length)
            .ok_or_else(|| anyhow!("container section size overflow"))?;

        if descriptors
            .insert(
                section.name.clone(),
                SectionDescriptor {
                    name: section.name.clone(),
                    offset,
                    length,
                },
            )
            .is_some()
        {
            return Err(anyhow!("duplicate container section name"));
        }

        offset = end;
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
                    .ok_or_else(|| anyhow!("missing index descriptor for `{name}`"))?,
                frames: descriptors
                    .remove(&format!("{name}:frames"))
                    .ok_or_else(|| anyhow!("missing frames descriptor for `{name}`"))?,
            })
        })
        .collect::<Result<Vec<_>>>()?;

    let metadata = Metadata {
        container_version: VERSION,
        catalog_format: "hang-catalog-frames".to_owned(),
        catalog,
        tracks: track_metadata,
    };

    let metadata_bytes = serde_json::to_vec(&metadata)?;
    let data_offset = FIXED_HEADER_LEN
        .checked_add(u64::try_from(metadata_bytes.len())?)
        .ok_or_else(|| anyhow!("metadata offset overflow"))?;

    // The file must be readable because hash_file_range reads from this handle.
    let output_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(output_path)?;

    let mut output = BufWriter::new(output_file);
    output.write_all(MAGIC)?;
    output.write_all(&VERSION.to_be_bytes())?;
    output.write_all(&u64::try_from(metadata_bytes.len())?.to_be_bytes())?;
    output.write_all(&metadata_bytes)?;

    for section in &sections {
        std::io::copy(&mut BufReader::new(File::open(&section.path)?), &mut output)
            .with_context(|| format!("writing section `{}`", section.name))?;
    }

    output.flush()?;

    let mut file = output.into_inner().map_err(|e| e.into_error())?;
    let mut hashes = Vec::with_capacity(sections.len() + 1);

    hashes.push(hash_file_range(
        &mut file,
        "header-metadata",
        0,
        data_offset,
    )?);

    for section in &sections {
        let descriptor = section_descriptor(&metadata, &section.name)?;
        let absolute_offset = data_offset
            .checked_add(descriptor.offset)
            .ok_or_else(|| anyhow!("absolute section offset overflow"))?;

        hashes.push(hash_file_range(
            &mut file,
            section.name.clone(),
            absolute_offset,
            descriptor.length,
        )?);
    }

    hashes.sort_by_key(|entry| entry.offset);
    let root = merkle_root(&hashes)?;

    let signature = if let Some((algorithm, seed)) = signing {
        let identity = derive_signing_identity(algorithm, &seed)?;
        let message = signing_message(&root);

        Some(SignatureManifest {
            algorithm,
            public_key: hex::encode(&identity.public_key),
            signature: hex::encode(sign(&identity, &message)?),
        })
    } else {
        None
    };

    let manifest = IntegrityManifest {
        sections: hashes,
        merkle_root: hex::encode(root),
        signature,
    };

    let manifest_bytes = serde_json::to_vec(&manifest)?;

    file.seek(SeekFrom::End(0))?;
    file.write_all(INTEGRITY_MAGIC)?;
    file.write_all(&u64::try_from(manifest_bytes.len())?.to_be_bytes())?;
    file.write_all(&manifest_bytes)?;
    file.flush()?;
    file.sync_all()?;

    Ok(())
}

/// Parse and validate a v3 container. When `verify` is true, verifies all
/// section hashes and any manifest signature. A supplied trusted public key
/// requires a signed manifest and must match its algorithm and key bytes.
pub(crate) fn read_container(
    path: &Path,
    verify: bool,
    trusted_key: Option<(SignatureAlgorithm, Vec<u8>)>,
) -> Result<Container> {
    if !verify && trusted_key.is_some() {
        return Err(anyhow!(
            "cannot supply a public key when verification is disabled"
        ));
    }

    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();

    let mut magic = [0_u8; 7];
    file.read_exact(&mut magic)?;
    if &magic != MAGIC {
        return Err(anyhow!("not a MOQFILE container"));
    }

    let mut version_bytes = [0_u8; 4];
    file.read_exact(&mut version_bytes)?;
    if u32::from_be_bytes(version_bytes) != VERSION {
        return Err(anyhow!("unsupported container version"));
    }

    let metadata_len = read_u64(&mut file)?;
    let metadata_end = FIXED_HEADER_LEN
        .checked_add(metadata_len)
        .ok_or_else(|| anyhow!("metadata length overflow"))?;
    if metadata_end > file_len {
        return Err(anyhow!("truncated container metadata"));
    }

    let metadata_capacity =
        usize::try_from(metadata_len).context("metadata too large for this platform")?;
    let mut metadata_bytes = vec![0_u8; metadata_capacity];
    file.read_exact(&mut metadata_bytes)?;
    let metadata: Metadata = serde_json::from_slice(&metadata_bytes)?;

    if metadata.container_version != VERSION {
        return Err(anyhow!("metadata/container version mismatch"));
    }

    let data_offset = metadata_end;
    let sections_end = validate_descriptors(&metadata, data_offset)?;
    let trailer_start = sections_end;

    file.seek(SeekFrom::Start(trailer_start))?;
    let mut trailer_magic = [0_u8; 7];
    file.read_exact(&mut trailer_magic)
        .context("missing integrity trailer")?;
    if &trailer_magic != INTEGRITY_MAGIC {
        return Err(anyhow!("invalid integrity trailer marker"));
    }

    let manifest_len = read_u64(&mut file)?;
    let manifest_start = trailer_start
        .checked_add(TRAILER_HEADER_LEN)
        .ok_or_else(|| anyhow!("trailer offset overflow"))?;
    let trailer_end = manifest_start
        .checked_add(manifest_len)
        .ok_or_else(|| anyhow!("manifest length overflow"))?;
    if trailer_end != file_len {
        return Err(anyhow!("integrity manifest length does not match file size"));
    }

    let manifest_capacity =
        usize::try_from(manifest_len).context("integrity manifest too large")?;
    let mut manifest_bytes = vec![0_u8; manifest_capacity];
    file.read_exact(&mut manifest_bytes)?;
    let manifest: IntegrityManifest = serde_json::from_slice(&manifest_bytes)?;

    validate_manifest_ranges(&manifest, &metadata, data_offset)?;

    if verify {
        verify_manifest(&mut file, &manifest, trusted_key)?;
    }

    Ok(Container {
        metadata,
        data_offset,
    })
}

fn verify_manifest(
    file: &mut File,
    manifest: &IntegrityManifest,
    trusted_key: Option<(SignatureAlgorithm, Vec<u8>)>,
) -> Result<()> {
    let mut actual = Vec::with_capacity(manifest.sections.len());

    for expected in &manifest.sections {
        let hash = hash_file_range(
            file,
            expected.name.clone(),
            expected.offset,
            expected.length,
        )?;

        if hash.hash != expected.hash {
            return Err(anyhow!(
                "integrity hash mismatch for `{}`",
                expected.name
            ));
        }

        actual.push(hash);
    }

    let root = merkle_root(&actual)?;
    let encoded_root = hex::encode(root);
    if encoded_root != manifest.merkle_root {
        return Err(anyhow!("integrity Merkle root mismatch"));
    }

    match (&manifest.signature, trusted_key) {
        (None, Some(_)) => {
            return Err(anyhow!("trusted public key supplied for unsigned file"));
        }
        (None, None) => {}
        (Some(signature), trusted) => {
            let embedded_key =
                decode_public_key(signature.algorithm, &signature.public_key)?;

            let key = if let Some((algorithm, supplied_key)) = trusted {
                if algorithm != signature.algorithm {
                    return Err(anyhow!(
                        "supplied public-key algorithm does not match manifest"
                    ));
                }

                if supplied_key != embedded_key {
                    return Err(anyhow!(
                        "supplied public key does not match manifest key"
                    ));
                }

                supplied_key
            } else {
                embedded_key
            };

            let signature_bytes =
                hex::decode(&signature.signature).context("decoding manifest signature")?;

            if !verify_signature(
                signature.algorithm,
                &key,
                &signing_message(&root),
                &signature_bytes,
            )? {
                return Err(anyhow!("container signature verification failed"));
            }
        }
    }

    Ok(())
}

fn validate_descriptors(metadata: &Metadata, data_offset: u64) -> Result<u64> {
    let mut ranges = vec![&metadata.catalog];
    for track in &metadata.tracks {
        ranges.push(&track.index);
        ranges.push(&track.frames);
    }

    let mut ordered = ranges;
    ordered.sort_by_key(|descriptor| descriptor.offset);

    let mut next = 0_u64;
    for descriptor in ordered {
        if descriptor.offset != next {
            return Err(anyhow!("container sections are not contiguous"));
        }

        next = next
            .checked_add(descriptor.length)
            .ok_or_else(|| anyhow!("section range overflow"))?;
    }

    data_offset
        .checked_add(next)
        .ok_or_else(|| anyhow!("container data end overflow"))
}

fn validate_manifest_ranges(
    manifest: &IntegrityManifest,
    metadata: &Metadata,
    data_offset: u64,
) -> Result<()> {
    let mut expected = vec![("header-metadata".to_owned(), 0, data_offset)];

    expected.push((
        metadata.catalog.name.clone(),
        data_offset
            .checked_add(metadata.catalog.offset)
            .ok_or_else(|| anyhow!("catalog absolute offset overflow"))?,
        metadata.catalog.length,
    ));

    for track in &metadata.tracks {
        expected.push((
            track.index.name.clone(),
            data_offset
                .checked_add(track.index.offset)
                .ok_or_else(|| anyhow!("index absolute offset overflow"))?,
            track.index.length,
        ));

        expected.push((
            track.frames.name.clone(),
            data_offset
                .checked_add(track.frames.offset)
                .ok_or_else(|| anyhow!("frames absolute offset overflow"))?,
            track.frames.length,
        ));
    }

    if expected.len() != manifest.sections.len() {
        return Err(anyhow!(
            "manifest section count does not match metadata"
        ));
    }

    for (name, offset, length) in expected {
        let found = manifest
            .sections
            .iter()
            .find(|section| section.name == name)
            .ok_or_else(|| anyhow!("manifest is missing section `{name}`"))?;

        if found.offset != offset || found.length != length {
            return Err(anyhow!("manifest range mismatch for `{name}`"));
        }
    }

    Ok(())
}

fn section_descriptor<'a>(
    metadata: &'a Metadata,
    name: &str,
) -> Result<&'a SectionDescriptor> {
    if name == "catalog" {
        return Ok(&metadata.catalog);
    }

    for track in &metadata.tracks {
        if track.index.name == name {
            return Ok(&track.index);
        }
        if track.frames.name == name {
            return Ok(&track.frames);
        }
    }

    Err(anyhow!("missing section descriptor `{name}`"))
}

pub(crate) fn load_entries(
    path: &Path,
    source: &ReplaySource,
    data_offset: u64,
) -> Result<Vec<IndexEntry>> {
    let mut file = File::open(path)?;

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
            offset = offset
                .checked_add(encoded_len)
                .ok_or_else(|| anyhow!("catalog offset overflow"))?;
        }

        if remaining != 0 {
            return Err(anyhow!("trailing bytes in catalog section"));
        }

        Ok(entries)
    }
}

pub(crate) fn read_frame_payload(
    path: &Path,
    data_offset: u64,
    section: &SectionDescriptor,
    frame_offset: u64,
    encoded_len: u64,
) -> Result<Vec<u8>> {
    let start = data_offset
        .checked_add(section.offset)
        .and_then(|value| value.checked_add(frame_offset))
        .ok_or_else(|| anyhow!("frame offset overflow"))?;

    let frame_end = frame_offset
        .checked_add(encoded_len)
        .ok_or_else(|| anyhow!("frame range overflow"))?;
    if frame_end > section.length {
        return Err(anyhow!("frame lies outside its section"));
    }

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

pub(crate) fn read_u64(reader: &mut impl Read) -> Result<u64> {
    let mut bytes = [0_u8; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_be_bytes(bytes))
}
