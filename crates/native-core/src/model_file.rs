//! Encrypted model files, `.snm`: safetensors bytes under AES-256-GCM, decrypted only into memory.
//!
//! ```text
//! "SNMODEL1" | header length (u32 LE) | header JSON | ciphertext | 16-byte GCM tag
//! ```
//!
//! Everything before the ciphertext is the GCM associated data, so a changed product, version or hash fails
//! decryption, just as changed model bytes do. Each model version has its own random [`ModelKey`].

use std::fs::File;
use std::io::Read;
use std::path::Path;

use aes_gcm::aead::rand_core::RngCore;
use aes_gcm::aead::{AeadInPlace, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Nonce, Tag};
use anyhow::{Context, Result, anyhow, ensure};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

const MAGIC: &[u8; 8] = b"SNMODEL1";
const FORMAT: &str = "safetensors";
const ALG: &str = "A256GCM";
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
/// A header is a few hundred bytes; a larger length means a damaged file, not a reason to allocate.
const MAX_HEADER_LEN: usize = 64 * 1024;

/// The AES-256 data key of one model version, wiped from memory when dropped.
pub struct ModelKey(Zeroizing<[u8; 32]>);

impl ModelKey {
    pub fn generate() -> Self {
        let mut key = Zeroizing::new([0; 32]);
        OsRng.fill_bytes(key.as_mut());
        Self(key)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() == 32, "a model key is 32 bytes, not {}", bytes.len());
        let mut key = Zeroizing::new([0; 32]);
        key.copy_from_slice(bytes);
        Ok(Self(key))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// What a model file says about itself, readable without the key but trusted only after decryption.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub product: String,
    pub version: String,
    pub format: String,
    pub alg: String,
    pub nonce: String,
    /// SHA-256 of the decrypted model, in hex: it stays the same when the same model is encrypted again.
    pub sha256: String,
}

/// Encrypt a model's safetensors bytes into the contents of a `.snm` file.
pub fn encrypt(product: &str, version: &str, model: &[u8], key: &ModelKey) -> Result<Vec<u8>> {
    let mut nonce = [0; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);
    let header = serde_json::to_vec(&Header {
        product: product.into(),
        version: version.into(),
        format: FORMAT.into(),
        alg: ALG.into(),
        nonce: BASE64.encode(nonce),
        sha256: format!("{:x}", Sha256::digest(model)),
    })?;
    ensure!(header.len() <= MAX_HEADER_LEN, "the model header is too long");

    // Sized up front: growing would leave copies of the plaintext model in freed memory.
    let body_start = MAGIC.len() + 4 + header.len();
    let mut out = Vec::with_capacity(body_start + model.len() + TAG_LEN);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(header.len() as u32).to_le_bytes());
    out.extend_from_slice(&header);
    out.extend_from_slice(model);
    let (aad, body) = out.split_at_mut(body_start);
    let tag = cipher(key)
        .encrypt_in_place_detached(Nonce::from_slice(&nonce), aad, body)
        .map_err(|_| anyhow!("the model is too large to encrypt"))?;
    out.extend_from_slice(&tag);
    Ok(out)
}

/// Read a model file's header, to choose the key; nothing in it is authenticated until [`decrypt`].
pub fn read_header(path: &Path) -> Result<Header> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    Ok(read_prefix(&mut file).with_context(|| format!("in {}", path.display()))?.0)
}

/// Decrypt a model file into memory; the bytes are wiped when dropped.
pub fn decrypt(path: &Path, key: &ModelKey) -> Result<(Header, Zeroizing<Vec<u8>>)> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    decrypt_from(&mut file, key).with_context(|| format!("in {}", path.display()))
}

fn decrypt_from(input: &mut impl Read, key: &ModelKey) -> Result<(Header, Zeroizing<Vec<u8>>)> {
    let (header, aad) = read_prefix(input)?;
    ensure!(header.format == FORMAT, "unknown model format {:?}", header.format);
    ensure!(header.alg == ALG, "unknown model encryption {:?}", header.alg);
    let nonce = BASE64.decode(&header.nonce).context("the model header's nonce is not base64")?;
    ensure!(nonce.len() == NONCE_LEN, "the model header's nonce is not {NONCE_LEN} bytes");

    // Decrypted in place, so no second copy of the model exists and the one buffer is wiped.
    let mut body = Zeroizing::new(Vec::new());
    input.read_to_end(&mut body).context("reading the encrypted model")?;
    ensure!(body.len() >= TAG_LEN, "the model file is cut short");
    let split = body.len() - TAG_LEN;
    let tag = Tag::clone_from_slice(&body[split..]);
    body.truncate(split);
    cipher(key)
        .decrypt_in_place_detached(Nonce::from_slice(&nonce), &aad, &mut body, &tag)
        .map_err(|_| anyhow!("cannot decrypt the model: the key is wrong, or the file is damaged or altered"))?;
    Ok((header, body))
}

/// The header, and the raw bytes before the ciphertext, which are the associated data.
fn read_prefix(input: &mut impl Read) -> Result<(Header, Vec<u8>)> {
    let mut prefix = vec![0; MAGIC.len() + 4];
    input.read_exact(&mut prefix).context("not an encrypted model file: too short")?;
    let (magic, len) = prefix.split_at(MAGIC.len());
    ensure!(magic == MAGIC, "not an encrypted model file");
    let len = u32::from_le_bytes(len.try_into()?) as usize;
    ensure!(len <= MAX_HEADER_LEN, "the model header is damaged: its length is {len} bytes");
    let start = prefix.len();
    prefix.resize(start + len, 0);
    input.read_exact(&mut prefix[start..]).context("the model file is cut short")?;
    let header = serde_json::from_slice(&prefix[start..]).context("the model header is damaged")?;
    Ok((header, prefix))
}

fn cipher(key: &ModelKey) -> Aes256Gcm {
    Aes256Gcm::new(key.as_bytes().into())
}

#[cfg(test)]
#[path = "../../../test/unit/native-core/model_file.rs"]
mod tests;
