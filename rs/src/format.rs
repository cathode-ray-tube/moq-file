use serde::{Deserialize, Serialize};
pub(crate) const MAGIC: &[u8; 7] = b"MOQFILE";
pub(crate) const INTEGRITY_MAGIC: &[u8; 7] = b"MOQHASH";
pub(crate) const VERSION: u32 = 3;

pub(crate) const INTEGRITY_DOMAIN: &[u8] = b"MOQFILE-INTEGRITY-V3";
pub(crate) const LEAF_DOMAIN: &[u8] = b"MOQFILE-LEAF-V3";
pub(crate) const NODE_DOMAIN: &[u8] = b"MOQFILE-NODE-V3";

pub(crate) const CATALOG_TRACK: &str = "catalog.json";
pub(crate) const INDEX_ENTRY_SIZE: u64 = 25;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct SectionDescriptor {
    pub(crate) name: String,
    pub(crate) offset: u64,
    pub(crate) length: u64,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct TrackMetadata {
    pub(crate) name: String,
    pub(crate) index: SectionDescriptor,
    pub(crate) frames: SectionDescriptor,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Metadata {
    pub(crate) container_version: u32,
    pub(crate) catalog_format: String,
    pub(crate) catalog: SectionDescriptor,
    pub(crate) tracks: Vec<TrackMetadata>,
}

pub(crate) struct Container {
    pub(crate) metadata: Metadata,
    pub(crate) data_offset: u64,
}

pub(crate) struct ReplaySource {
    pub(crate) name: String,
    pub(crate) section: SectionDescriptor,
    pub(crate) index: Option<SectionDescriptor>,
}

pub(crate) type IndexEntry = (u64, u64, u64, bool);
