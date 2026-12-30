//! The key files under the license home: `root/`, `issuing/` and `models/`.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Utc};
use ed25519_dalek::SigningKey;
use native_core::license::{Certificate, RootKey, Signed, decode_verifying_key, encode_verifying_key};
use native_core::model_file::ModelKey;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroizing;

pub struct Home(pub PathBuf);

/// A signing key file; an issuing key carries its certificate.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SigningKeyFile {
    key_id: String,
    /// Base64 of the Ed25519 private key.
    secret_key: Zeroizing<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    certificate: Option<Signed>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicKeyFile {
    key_id: String,
    public_key: String,
}

pub struct IssuingKey {
    pub id: String,
    pub key: SigningKey,
    pub certificate: Signed,
}

impl Home {
    pub fn new_root(&self, id: &str) -> Result<Value> {
        check_name(id)?;
        let key = generate();
        let public = PublicKeyFile { key_id: id.into(), public_key: encode_verifying_key(&key.verifying_key()) };
        write_new(&self.0.join(format!("root/{id}.key")), &key_file(id, &key, None)?, 0o600)?;
        let public_file = self.0.join(format!("root/{id}.pub"));
        write_new(&public_file, &serde_json::to_vec_pretty(&public)?, 0o644)?;
        Ok(json!({ "key_id": id, "public_key": public.public_key, "public_key_file": public_file }))
    }

    pub fn new_issuing(&self, id: &str, root: &Path, days: i64, now: DateTime<Utc>) -> Result<Value> {
        check_name(id)?;
        let (root_id, root_key, _) = read_signing_key(root)?;
        let key = generate();
        let certificate = Certificate::issue(id, &key.verifying_key(), now, days, &root_id, &root_key)?;
        let file = self.issuing_file(id);
        write_new(&file, &key_file(id, &key, Some(certificate))?, 0o600)?;
        Ok(json!({ "key_id": id, "root": root_id, "key_file": file, "days": days }))
    }

    pub fn issuing(&self, id: &str) -> Result<IssuingKey> {
        check_name(id)?;
        let (key_id, key, certificate) = read_signing_key(&self.issuing_file(id))?;
        ensure!(key_id == id, "issuing/{id}.key holds the key {key_id}");
        Ok(IssuingKey { id: key_id, key, certificate: certificate.context("the issuing key has no certificate")? })
    }

    fn issuing_file(&self, id: &str) -> PathBuf {
        self.0.join(format!("issuing/{id}.key"))
    }

    fn model_file(&self, product: &str, version: &str) -> Result<PathBuf> {
        check_name(product)?;
        check_name(version)?;
        Ok(self.0.join(format!("models/{product}/{version}.key")))
    }

    /// Create a model version's data key; it never changes, so an existing one is an error (R-LIC-6).
    pub fn new_model_key(&self, product: &str, version: &str) -> Result<ModelKey> {
        let key = ModelKey::generate();
        let text = Zeroizing::new(BASE64.encode(key.as_bytes()));
        write_new(&self.model_file(product, version)?, text.as_bytes(), 0o600)?;
        Ok(key)
    }

    pub fn model_key(&self, product: &str, version: &str) -> Result<ModelKey> {
        let path = self.model_file(product, version)?;
        let text = Zeroizing::new(
            fs::read_to_string(&path)
                .with_context(|| format!("no data key for {product} model {version} at {}", path.display()))?,
        );
        let bytes = Zeroizing::new(BASE64.decode(text.trim()).context("the model key file is damaged")?);
        ModelKey::from_bytes(&bytes)
    }
}

pub fn read_root_public_key(path: &Path) -> Result<RootKey> {
    let text = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let file: PublicKeyFile =
        serde_json::from_slice(&text).with_context(|| format!("{} is not a root public key", path.display()))?;
    Ok(RootKey { key: decode_verifying_key(&file.public_key)?, key_id: file.key_id })
}

fn generate() -> SigningKey {
    // A model key is 32 random bytes too, from the same generator.
    SigningKey::from_bytes(ModelKey::generate().as_bytes())
}

fn key_file(id: &str, key: &SigningKey, certificate: Option<Signed>) -> Result<Zeroizing<Vec<u8>>> {
    let secret_key = Zeroizing::new(BASE64.encode(Zeroizing::new(key.to_bytes())));
    Ok(Zeroizing::new(serde_json::to_vec_pretty(&SigningKeyFile { key_id: id.into(), secret_key, certificate })?))
}

fn read_signing_key(path: &Path) -> Result<(String, SigningKey, Option<Signed>)> {
    let text = Zeroizing::new(fs::read(path).with_context(|| format!("reading {}", path.display()))?);
    let damaged = || format!("{} is not a signing key file", path.display());
    let file: SigningKeyFile = serde_json::from_slice(&text).with_context(damaged)?;
    let bytes = Zeroizing::new(BASE64.decode(&*file.secret_key).with_context(damaged)?);
    let key = SigningKey::from_bytes(bytes.as_slice().try_into().with_context(damaged)?);
    Ok((file.key_id, key, file.certificate))
}

/// Names become file names, so they hold no path separators.
fn check_name(name: &str) -> Result<()> {
    ensure!(
        name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name.len() <= 64
            && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)),
        "{name:?} is not a valid name: use letters, digits, '-', '_' and '.'"
    );
    Ok(())
}

/// Write a new file; nothing this tool writes ever replaces a file.
pub fn write_new(path: &Path, contents: &[u8], mode: u32) -> Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    file.write_all(contents)?;
    file.sync_all()?;
    Ok(())
}
