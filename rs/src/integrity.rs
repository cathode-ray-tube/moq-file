use anyhow::{anyhow, Context, Result};
use ed25519_dalek::{Signer as _, Verifier as _};
use fips204::traits::{KeyGen, SerDes, Signer, Verifier};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

use crate::format::{INTEGRITY_DOMAIN, LEAF_DOMAIN, NODE_DOMAIN, VERSION};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum SignatureAlgorithm {
    Ed25519,
    MlDsa44,
    MlDsa65,
    MlDsa87,
}

impl SignatureAlgorithm {
    pub(crate) fn public_key_len(self) -> usize {
        match self {
            Self::Ed25519 => 32,
            Self::MlDsa44 => fips204::ml_dsa_44::PK_LEN,
            Self::MlDsa65 => fips204::ml_dsa_65::PK_LEN,
            Self::MlDsa87 => fips204::ml_dsa_87::PK_LEN,
        }
    }

    pub(crate) fn seed_label(self) -> &'static str {
        match self {
            Self::Ed25519 => "ed25519",
            Self::MlDsa44 => "mldsa44",
            Self::MlDsa65 => "mldsa65",
            Self::MlDsa87 => "mldsa87",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct SectionHash {
    pub(crate) name: String,
    /// Absolute file offset.
    pub(crate) offset: u64,
    pub(crate) length: u64,
    /// Lowercase hex-encoded SHA-256 leaf hash.
    pub(crate) hash: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct SignatureManifest {
    pub(crate) algorithm: SignatureAlgorithm,
    /// Lowercase hex-encoded public key.
    pub(crate) public_key: String,
    /// Lowercase hex-encoded signature.
    pub(crate) signature: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct IntegrityManifest {
    pub(crate) sections: Vec<SectionHash>,
    /// Lowercase hex-encoded Merkle root.
    pub(crate) merkle_root: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) signature: Option<SignatureManifest>,
}

pub(crate) struct SigningIdentity {
    pub(crate) algorithm: SignatureAlgorithm,
    pub(crate) public_key: Vec<u8>,
    private_key: PrivateKey,
}

enum PrivateKey {
    Ed25519(ed25519_dalek::SigningKey),
    MlDsa44(fips204::ml_dsa_44::PrivateKey),
    MlDsa65(fips204::ml_dsa_65::PrivateKey),
    MlDsa87(fips204::ml_dsa_87::PrivateKey),
}

pub(crate) fn parse_seed(input: &str, algorithm: SignatureAlgorithm) -> Result<[u8; 32]> {
    let input = input.trim();
    let seed_hex = if let Some((label, value)) = input.split_once('\n') {
        let label = label.trim().trim_end_matches('\r');
        if label != algorithm.seed_label() {
            return Err(anyhow!(
                "seed algorithm label `{label}` does not match selected algorithm `{}`",
                algorithm.seed_label()
            ));
        }
        value.trim()
    } else {
        input
    };

    if seed_hex.len() != 64 {
        return Err(anyhow!(
            "signing seed must contain exactly 64 hexadecimal characters"
        ));
    }

    let bytes = hex::decode(seed_hex).context("decoding signing seed")?;
    bytes
        .try_into()
        .map_err(|_| anyhow!("signing seed must be exactly 32 bytes"))
}

pub(crate) fn decode_public_key(
    algorithm: SignatureAlgorithm,
    encoded: &str,
) -> Result<Vec<u8>> {
    let key = hex::decode(encoded).context("decoding public key hex")?;
    if key.len() != algorithm.public_key_len() {
        return Err(anyhow!(
            "{} public key must be exactly {} bytes, got {}",
            algorithm.seed_label(),
            algorithm.public_key_len(),
            key.len()
        ));
    }
    Ok(key)
}

pub(crate) fn derive_signing_identity(
    algorithm: SignatureAlgorithm,
    seed: &[u8; 32],
) -> Result<SigningIdentity> {
    let (private_key, public_key) = match algorithm {
        SignatureAlgorithm::Ed25519 => {
            let private = ed25519_dalek::SigningKey::from_bytes(seed);
            let public = private.verifying_key().to_bytes().to_vec();
            (PrivateKey::Ed25519(private), public)
        }
        SignatureAlgorithm::MlDsa44 => {
            let (public, private) = fips204::ml_dsa_44::KG::keygen_from_seed(seed);
            (PrivateKey::MlDsa44(private), public.into_bytes().to_vec())
        }
        SignatureAlgorithm::MlDsa65 => {
            let (public, private) = fips204::ml_dsa_65::KG::keygen_from_seed(seed);
            (PrivateKey::MlDsa65(private), public.into_bytes().to_vec())
        }
        SignatureAlgorithm::MlDsa87 => {
            let (public, private) = fips204::ml_dsa_87::KG::keygen_from_seed(seed);
            (PrivateKey::MlDsa87(private), public.into_bytes().to_vec())
        }
    };

    if public_key.len() != algorithm.public_key_len() {
        return Err(anyhow!("derived public key has an unexpected length"));
    }

    Ok(SigningIdentity {
        algorithm,
        public_key,
        private_key,
    })
}

pub(crate) fn signing_message(root: &[u8; 32]) -> Vec<u8> {
    let mut message = Vec::with_capacity(INTEGRITY_DOMAIN.len() + 4 + root.len());
    message.extend_from_slice(INTEGRITY_DOMAIN);
    message.extend_from_slice(&VERSION.to_be_bytes());
    message.extend_from_slice(root);
    message
}

pub(crate) fn sign(identity: &SigningIdentity, message: &[u8]) -> Result<Vec<u8>> {
    let signature = match &identity.private_key {
        PrivateKey::Ed25519(private) => private.sign(message).to_bytes().to_vec(),
        PrivateKey::MlDsa44(private) => private
            .try_sign(message, &[])
            .map_err(|_| anyhow!("ML-DSA-44 signing failed"))?
            .to_vec(),
        PrivateKey::MlDsa65(private) => private
            .try_sign(message, &[])
            .map_err(|_| anyhow!("ML-DSA-65 signing failed"))?
            .to_vec(),
        PrivateKey::MlDsa87(private) => private
            .try_sign(message, &[])
            .map_err(|_| anyhow!("ML-DSA-87 signing failed"))?
            .to_vec(),
    };
    Ok(signature)
}

pub(crate) fn verify_signature(
    algorithm: SignatureAlgorithm,
    public_key: &[u8],
    message: &[u8],
    signature: &[u8],
) -> Result<bool> {
    if public_key.len() != algorithm.public_key_len() {
        return Err(anyhow!("public key has an invalid length"));
    }

    match algorithm {
        SignatureAlgorithm::Ed25519 => {
            let key_bytes: [u8; 32] = public_key
                .try_into()
                .map_err(|_| anyhow!("invalid Ed25519 public key length"))?;
            let key = ed25519_dalek::VerifyingKey::from_bytes(&key_bytes)
                .context("invalid Ed25519 public key")?;
            let signature = ed25519_dalek::Signature::from_slice(signature)
                .context("invalid Ed25519 signature length")?;
            Ok(key.verify(message, &signature).is_ok())
        }
        SignatureAlgorithm::MlDsa44 => {
            let key_bytes: [u8; fips204::ml_dsa_44::PK_LEN] = public_key
                .try_into()
                .map_err(|_| anyhow!("invalid ML-DSA-44 public key length"))?;
            let key = fips204::ml_dsa_44::PublicKey::try_from_bytes(key_bytes)
                .map_err(|_| anyhow!("invalid ML-DSA-44 public key"))?;
            let signature: [u8; fips204::ml_dsa_44::SIG_LEN] = signature
                .try_into()
                .map_err(|_| anyhow!("invalid ML-DSA-44 signature length"))?;
            Ok(key.verify(message, &signature, &[]))
        }
        SignatureAlgorithm::MlDsa65 => {
            let key_bytes: [u8; fips204::ml_dsa_65::PK_LEN] = public_key
                .try_into()
                .map_err(|_| anyhow!("invalid ML-DSA-65 public key length"))?;
            let key = fips204::ml_dsa_65::PublicKey::try_from_bytes(key_bytes)
                .map_err(|_| anyhow!("invalid ML-DSA-65 public key"))?;
            let signature: [u8; fips204::ml_dsa_65::SIG_LEN] = signature
                .try_into()
                .map_err(|_| anyhow!("invalid ML-DSA-65 signature length"))?;
            Ok(key.verify(message, &signature, &[]))
        }
        SignatureAlgorithm::MlDsa87 => {
            let key_bytes: [u8; fips204::ml_dsa_87::PK_LEN] = public_key
                .try_into()
                .map_err(|_| anyhow!("invalid ML-DSA-87 public key length"))?;
            let key = fips204::ml_dsa_87::PublicKey::try_from_bytes(key_bytes)
                .map_err(|_| anyhow!("invalid ML-DSA-87 public key"))?;
            let signature: [u8; fips204::ml_dsa_87::SIG_LEN] = signature
                .try_into()
                .map_err(|_| anyhow!("invalid ML-DSA-87 signature length"))?;
            Ok(key.verify(message, &signature, &[]))
        }
    }
}

pub(crate) fn hash_file_range(
    file: &mut File,
    name: impl Into<String>,
    offset: u64,
    length: u64,
) -> Result<SectionHash> {
    let mut hash = Sha256::new();
    hash.update(LEAF_DOMAIN);
    hash.update(offset.to_be_bytes());
    hash.update(length.to_be_bytes());

    file.seek(SeekFrom::Start(offset))?;
    let mut remaining = length;
    let mut buffer = [0_u8; 64 * 1024];

    while remaining > 0 {
        let count = usize::try_from(remaining.min(buffer.len() as u64))?;
        file.read_exact(&mut buffer[..count])?;
        hash.update(&buffer[..count]);
        remaining -= count as u64;
    }

    Ok(SectionHash {
        name: name.into(),
        offset,
        length,
        hash: hex::encode(hash.finalize()),
    })
}

pub(crate) fn merkle_root(sections: &[SectionHash]) -> Result<[u8; 32]> {
    if sections.is_empty() {
        return Err(anyhow!("integrity manifest must contain at least one section"));
    }

    let mut ordered = sections.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|section| section.offset);

    for pair in ordered.windows(2) {
        let end = pair[0]
            .offset
            .checked_add(pair[0].length)
            .ok_or_else(|| anyhow!("section range overflow"))?;
        if end > pair[1].offset {
            return Err(anyhow!("integrity section ranges overlap"));
        }
    }

    let mut level = ordered
        .iter()
        .map(|section| {
            let bytes = hex::decode(&section.hash).context("invalid section hash hex")?;
            bytes
                .try_into()
                .map_err(|_| anyhow!("section hash must be 32 bytes"))
        })
        .collect::<Result<Vec<[u8; 32]>>>()?;

    while level.len() > 1 {
        let mut next = Vec::with_capacity((level.len() + 1) / 2);
        for pair in level.chunks(2) {
            let right = pair.get(1).unwrap_or(&pair[0]);
            let mut hash = Sha256::new();
            hash.update(NODE_DOMAIN);
            hash.update(pair[0]);
            hash.update(right);
            next.push(hash.finalize().into());
        }
        level = next;
    }

    Ok(level[0])
}

pub(crate) fn hash_path_range(
    path: &Path,
    name: impl Into<String>,
    offset: u64,
    length: u64,
) -> Result<SectionHash> {
    hash_file_range(&mut File::open(path)?, name, offset, length)
}
