use anyhow::{anyhow, Context, Result};
use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use crate::format::{
    Container, IndexEntry, Metadata, ReplaySource, SectionDescriptor, TrackMetadata,
    INDEX_ENTRY_SIZE, MAGIC, VERSION,
};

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

    let mut output = BufWriter::new(File::create(output_path)?);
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

pub(crate) fn read_container(path: &Path) -> Result<Container> {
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

    let metadata_len = usize::try_from(read_u64(&mut file)?)
        .context("metadata too large")?;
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

pub(crate) fn load_entries(
    path: &Path,
    source: &ReplaySource,
) -> Result<Vec<IndexEntry>> {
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

pub(crate) fn read_u64(reader: &mut impl Read) -> Result<u64> {
    let mut bytes = [0_u8; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_be_bytes(bytes))
}
