//! The appliance key, and the key stores that protect it.
//!
//! The appliance key is a P-256 key pair created at provisioning. A license wraps the model keys to its public
//! half, so only the appliance that holds the private half can use the license. [`KeyStore`] has one
//! implementation per identity level; [`FileKeyStore`] is Level B, for machines without TPM 2.0.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use aes_gcm::aead::rand_core::RngCore;
use aes_gcm::aead::{Aead, KeyInit, OsRng, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use hkdf::Hkdf;
use p256::ecdh::{SharedSecret, diffie_hellman};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

/// Which key store holds the appliance key, as provisioning requests and licenses name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyStoreKind {
    File,
}

/// Holds the appliance key. The private half never leaves the store, because a TPM cannot export it; key
/// agreement is all that unwrapping a model key needs.
pub trait KeyStore {
    fn kind(&self) -> KeyStoreKind;
    fn public_key(&self) -> PublicKey;
    fn agree(&self, peer: &PublicKey) -> Result<SharedSecret>;
}

/// What the `file` key store binds to: a copied disk image, or a fresh operating system, has other values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineIds {
    pub machine_id: String,
    /// The serial number of the disk that holds `/`; of every such disk, sorted, when `/` is on a RAID.
    pub disk_serials: Vec<String>,
}

impl MachineIds {
    /// This machine's identifiers, all readable without root.
    pub fn read() -> Result<Self> {
        Self::read_from(Path::new("/"))
    }

    /// The identifiers under another root directory, for tests.
    fn read_from(root: &Path) -> Result<Self> {
        let path = root.join("etc/machine-id");
        let machine_id =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?.trim().to_string();
        ensure!(
            machine_id.len() == 32 && machine_id.bytes().all(|b| b.is_ascii_hexdigit()),
            "{} holds no machine ID",
            path.display()
        );
        let mut serials = BTreeSet::new();
        for disk in physical_disks(&root_device(root)?)? {
            serials.insert(disk_serial(root, &disk)?);
        }
        Ok(Self { machine_id, disk_serials: serials.into_iter().collect() })
    }

    /// Length-prefixed, so different identifiers never give the same bytes.
    fn key_material(&self) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::new());
        for part in std::iter::once(&self.machine_id).chain(&self.disk_serials) {
            out.extend_from_slice(&(part.len() as u64).to_le_bytes());
            out.extend_from_slice(part.as_bytes());
        }
        out
    }
}

/// The sysfs directory of the block device mounted at `/`.
fn root_device(root: &Path) -> Result<PathBuf> {
    let mounts = fs::read_to_string(root.join("proc/self/mountinfo")).context("reading /proc/self/mountinfo")?;
    // ID parent major:minor fs-root mount-point options... - type source super-options; the last one is on top.
    let line = mounts.lines().rfind(|l| l.split(' ').nth(4) == Some("/")).context("no file system is mounted at /")?;
    let number = line.split(' ').nth(2).unwrap_or_default();
    let device = if number.starts_with("0:") {
        // Btrfs reports a virtual device number, but names its real device as the source.
        let source = line.split_once(" - ").and_then(|(_, r)| r.split(' ').nth(1)).unwrap_or_default();
        ensure!(source.starts_with("/dev/"), "/ is on {source:?}, not on a disk, so there is no disk to bind to");
        let resolved = fs::canonicalize(root.join(&source[1..])).with_context(|| format!("finding {source}"))?;
        root.join("sys/class/block").join(resolved.file_name().context("the device of / has no name")?)
    } else {
        root.join("sys/dev/block").join(number)
    };
    fs::canonicalize(&device).with_context(|| format!("finding the disk of / at {}", device.display()))
}

/// Follow partitions, LVM, encryption and RAID down to the disks below a block device.
fn physical_disks(device: &Path) -> Result<Vec<PathBuf>> {
    if device.join("partition").exists() {
        return physical_disks(device.parent().context("a partition without a disk")?);
    }
    let mut disks = Vec::new();
    if let Ok(slaves) = fs::read_dir(device.join("slaves")) {
        for slave in slaves {
            let slave = fs::canonicalize(slave?.path()).context("following a volume to its disk")?;
            disks.extend(physical_disks(&slave)?);
        }
    }
    if disks.is_empty() {
        disks.push(device.to_path_buf());
    }
    Ok(disks)
}

fn disk_serial(root: &Path, disk: &Path) -> Result<String> {
    let name = disk.file_name().unwrap_or_default().to_string_lossy();
    let number = fs::read_to_string(disk.join("dev")).with_context(|| format!("reading the number of disk {name}"))?;
    let udev = fs::read_to_string(root.join(format!("run/udev/data/b{}", number.trim()))).unwrap_or_default();
    let value = |key: &str| {
        udev.lines().find_map(|l| l.strip_prefix("E:")?.strip_prefix(key)?.strip_prefix('=')).map(str::trim)
    };
    // ID_SERIAL_SHORT is the serial alone; ID_SERIAL adds the model in a form that changes with the udev version.
    match value("ID_SERIAL_SHORT").or_else(|| value("ID_SERIAL")).filter(|s| !s.is_empty()) {
        Some(serial) => Ok(serial.to_string()),
        None => bail!(
            "the system disk {name} reports no serial number, as in many virtual machines and containers, so the \
             file key store cannot bind to this machine"
        ),
    }
}

/// Level B: the appliance key in a file, encrypted with a key derived from [`MachineIds`].
///
/// Root on the machine can rebuild that key; the residual risk is in `docs/architecture/licensing.org`.
pub struct FileKeyStore {
    secret: SecretKey,
}

const KEY_FILE_FORMAT: &str = "subtle-native-file-key-1";

/// The key file, in JSON; every byte field is base64.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyFile {
    format: String,
    salt: String,
    nonce: String,
    /// The P-256 private key under AES-256-GCM.
    encrypted_key: String,
}

impl FileKeyStore {
    /// Create a new appliance key at `path`, readable only by its owner; an existing key is never replaced,
    /// because the appliance's license would stop working.
    pub fn create(path: &Path, ids: &MachineIds) -> Result<Self> {
        let secret = SecretKey::random(&mut OsRng);
        let mut salt = [0; 32];
        let mut nonce = [0; 12];
        OsRng.fill_bytes(&mut salt);
        OsRng.fill_bytes(&mut nonce);
        let plain = Zeroizing::new(secret.to_bytes());
        let encrypted = cipher(ids, &salt)?
            .encrypt(Nonce::from_slice(&nonce), Payload { msg: plain.as_slice(), aad: KEY_FILE_FORMAT.as_bytes() })
            .map_err(|_| anyhow!("cannot encrypt the appliance key"))?;
        let file = KeyFile {
            format: KEY_FILE_FORMAT.into(),
            salt: BASE64.encode(salt),
            nonce: BASE64.encode(nonce),
            encrypted_key: BASE64.encode(encrypted),
        };
        write_new(path, &serde_json::to_vec_pretty(&file)?)
            .with_context(|| format!("creating the appliance key {}", path.display()))?;
        Ok(Self { secret })
    }

    pub fn open(path: &Path, ids: &MachineIds) -> Result<Self> {
        let read = || -> Result<Self> {
            let file: KeyFile = serde_json::from_slice(&fs::read(path)?).context("the key file is damaged")?;
            ensure!(file.format == KEY_FILE_FORMAT, "unknown key file format {:?}", file.format);
            let field = |name: &str, value: &str| {
                BASE64.decode(value).with_context(|| format!("the key file is damaged: {name} is not base64"))
            };
            let nonce = field("nonce", &file.nonce)?;
            ensure!(nonce.len() == 12, "the key file is damaged: its nonce is not 12 bytes");
            let encrypted = field("encrypted_key", &file.encrypted_key)?;
            let plain = cipher(ids, &field("salt", &file.salt)?)?
                .decrypt(Nonce::from_slice(&nonce), Payload { msg: &encrypted, aad: KEY_FILE_FORMAT.as_bytes() })
                .map(Zeroizing::new)
                .map_err(|_| {
                    anyhow!(
                        "it was created on another machine, system disk or operating system install, or is damaged; \
                         provision this machine again"
                    )
                })?;
            let secret = SecretKey::from_slice(&plain).map_err(|_| anyhow!("the key file holds no P-256 key"))?;
            Ok(Self { secret })
        };
        read().with_context(|| format!("opening the appliance key {}", path.display()))
    }
}

impl KeyStore for FileKeyStore {
    fn kind(&self) -> KeyStoreKind {
        KeyStoreKind::File
    }

    fn public_key(&self) -> PublicKey {
        self.secret.public_key()
    }

    fn agree(&self, peer: &PublicKey) -> Result<SharedSecret> {
        Ok(diffie_hellman(self.secret.to_nonzero_scalar(), peer.as_affine()))
    }
}

/// The public half as requests and licenses carry it: base64 of the uncompressed SEC1 point.
pub fn encode_public_key(key: &PublicKey) -> String {
    BASE64.encode(key.to_encoded_point(false).as_bytes())
}

pub fn decode_public_key(text: &str) -> Result<PublicKey> {
    let bytes = BASE64.decode(text).context("the public key is not base64")?;
    PublicKey::from_sec1_bytes(&bytes).map_err(|_| anyhow!("not a P-256 public key"))
}

fn cipher(ids: &MachineIds, salt: &[u8]) -> Result<Aes256Gcm> {
    let mut key = Zeroizing::new([0; 32]);
    Hkdf::<Sha256>::new(Some(salt), &ids.key_material())
        .expand(KEY_FILE_FORMAT.as_bytes(), key.as_mut())
        .map_err(|_| anyhow!("cannot derive the key store's key"))?;
    Ok(Aes256Gcm::new_from_slice(key.as_ref())?)
}

/// Write a new private file completely or not at all, and never over an existing one.
fn write_new(path: &Path, contents: &[u8]) -> Result<()> {
    let dir = path.parent().context("the path has no directory")?;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let temporary = path.with_extension("tmp");
    // Left by an interrupted earlier try; it was never in use.
    match fs::remove_file(&temporary) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)?;
    file.write_all(contents)?;
    file.sync_all()?;
    // Unlike a rename, a link fails when the target exists.
    let linked = fs::hard_link(&temporary, path);
    fs::remove_file(&temporary)?;
    match linked {
        Err(e) if e.kind() == ErrorKind::AlreadyExists => bail!("it already exists, and is not replaced"),
        other => other?,
    }
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
#[path = "../../../test/unit/native-core/keystore.rs"]
mod tests;
