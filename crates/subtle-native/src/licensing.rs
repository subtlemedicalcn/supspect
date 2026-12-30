//! The appliance's side of licensing: `provision`, `license install` and `license show`.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, fchown, lchown};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use clap::{Args, Subcommand, ValueEnum};
use native_core::keystore::{FileKeyStore, KeyStore, KeyStoreKind, MachineIds};
use native_core::license::{
    Kind, License, ProvisioningRequest, RevocationList, RootKey, Signed, VerifiedLicense, appliance_id, built_in_roots,
};
use serde::{Deserialize, Serialize};

#[derive(Args, Clone)]
pub struct Paths {
    /// The installed license.
    #[arg(long, default_value = "/etc/subtle/native/license.json")]
    license_file: PathBuf,
    /// Holds the appliance key and the license records; its owner is the service's user.
    #[arg(long, default_value = "/var/lib/subtle/native")]
    state_dir: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum KeyStoreChoice {
    /// The TPM 2.0 chip.
    Tpm,
    /// A file bound to this machine, for old machines without TPM 2.0.
    File,
}

#[derive(Args)]
pub struct Provision {
    #[arg(long, value_enum, default_value = "tpm")]
    key_store: KeyStoreChoice,
    /// The hospital's name, as it will appear on the license.
    #[arg(long)]
    site: String,
    #[arg(long, default_value = "request.json")]
    out: PathBuf,
    #[command(flatten)]
    paths: Paths,
}

#[derive(Subcommand)]
pub enum LicenseCmd {
    /// Check a license or a revocation list and install it.
    Install {
        file: PathBuf,
        #[command(flatten)]
        paths: Paths,
    },
    /// Show the installed license; exits with 1 when it is missing, refused or expired.
    Show {
        #[command(flatten)]
        paths: Paths,
    },
}

/// What the appliance remembers so that an older license cannot come back (R-LIC-11).
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Accepted {
    latest_issued_at: Option<DateTime<Utc>>,
}

impl Paths {
    fn key(&self) -> PathBuf {
        self.state_dir.join("keys/appliance.key")
    }

    fn accepted_file(&self) -> PathBuf {
        self.state_dir.join("license-accepted.json")
    }

    fn revoked_file(&self) -> PathBuf {
        self.state_dir.join("revoked.json")
    }

    fn open_key_store(&self) -> Result<FileKeyStore> {
        ensure!(self.key().exists(), "this machine has no appliance key; run 'subtle-native provision' first");
        FileKeyStore::open(&self.key(), &machine_ids()?)
    }

    fn accepted(&self) -> Result<Accepted> {
        let path = self.accepted_file();
        match read_optional(&path)? {
            Some(text) => serde_json::from_slice(&text).with_context(|| format!("{} is damaged", path.display())),
            None => Ok(Accepted::default()),
        }
    }

    fn revoked(&self, roots: &[RootKey]) -> Result<Option<RevocationList>> {
        let path = self.revoked_file();
        let Some(text) = read_optional(&path)? else { return Ok(None) };
        let list = Signed::parse(&text).and_then(|s| RevocationList::verify(&s, roots));
        list.map(Some).with_context(|| format!("in the installed revocation list {}", path.display()))
    }

    /// The license in `text`, checked against everything but expiry.
    fn check(&self, text: &[u8], store: &dyn KeyStore, now: DateTime<Utc>) -> Result<VerifiedLicense> {
        let roots = built_in_roots()?;
        let verified = License::verify(&Signed::parse(text)?, &roots)?;
        if verified.license.appliance.key_store == KeyStoreKind::File && cfg!(feature = "cuda") {
            bail!("a license without TPM 2.0 does not run on the CUDA build; install the CPU build");
        }
        verified.check(store, self.revoked(&roots)?.as_ref(), self.accepted()?.latest_issued_at, now)?;
        Ok(verified)
    }

    /// Write a file completely or not at all, owned like the state directory's files when run as root.
    fn write(&self, path: &Path, contents: &[u8], mode: u32, root_owned: bool) -> Result<()> {
        let temporary = path.with_extension("tmp");
        match fs::remove_file(&temporary) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&temporary)
            .with_context(|| format!("writing {}; run this with sudo", path.display()))?;
        if is_root() {
            let service = fs::metadata(&self.state_dir)?;
            fchown(&file, Some(if root_owned { 0 } else { service.uid() }), Some(service.gid()))?;
        }
        file.write_all(contents)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        Ok(())
    }
}

fn is_root() -> bool {
    fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

fn machine_ids() -> Result<MachineIds> {
    // Containers report no disk serial, so test builds, and only those, can be given one.
    #[cfg(feature = "test-keys")]
    if let Ok(serial) = std::env::var("SUBTLE_TEST_DISK_SERIAL") {
        return Ok(MachineIds { machine_id: "test".into(), disk_serials: vec![serial] });
    }
    MachineIds::read()
}

/// Create the appliance key, or reuse the one this machine has, and write the request for a license.
pub fn provision(args: &Provision) -> Result<()> {
    if args.key_store == KeyStoreChoice::Tpm {
        bail!(
            "the TPM key store is not implemented yet; for an old machine without TPM 2.0 that runs only SupSPECT \
             on the CPU, pass --key-store file"
        );
    }
    ensure!(!cfg!(feature = "cuda"), "--key-store file does not work with the CUDA build; install the CPU build");
    let paths = &args.paths;
    let service = fs::metadata(&paths.state_dir)
        .with_context(|| format!("{} is missing; install subtle-native first", paths.state_dir.display()))?;
    let key = paths.key();
    let store = if key.exists() {
        println!("Using the appliance key this machine already has.");
        paths.open_key_store()?
    } else {
        let store = FileKeyStore::create(&key, &machine_ids()?)?;
        if is_root() {
            for path in [key.parent().context("the key has no directory")?, &key] {
                lchown(path, Some(service.uid()), Some(service.gid()))?;
            }
        }
        store
    };

    let mut request = ProvisioningRequest::new(&store, &args.site, env!("CARGO_PKG_VERSION"))?;
    let line = |path: &str, prefix: &str| {
        let text = fs::read_to_string(path).ok()?;
        let value = text.lines().find_map(|l| l.strip_prefix(prefix))?;
        Some(value.trim_matches(|c: char| c.is_whitespace() || c == ':' || c == '"').to_string())
    };
    request.os = line("/etc/os-release", "PRETTY_NAME=");
    request.cpu = line("/proc/cpuinfo", "model name");
    request.board_serial = line("/sys/class/dmi/id/board_serial", "");
    fs::write(&args.out, serde_json::to_vec_pretty(&request)?)
        .with_context(|| format!("writing {}", args.out.display()))?;
    println!("Appliance ID: {}", request.appliance_id);
    println!("Wrote {}: send it to Subtle to apply for a license.", args.out.display());
    Ok(())
}

pub fn run(command: &LicenseCmd) -> Result<()> {
    match command {
        LicenseCmd::Install { file, paths } => {
            let text = fs::read(file).with_context(|| format!("reading {}", file.display()))?;
            install(paths, &text, Utc::now()).with_context(|| format!("{} is not installed", file.display()))
        }
        LicenseCmd::Show { paths } => show(paths, Utc::now()),
    }
}

fn install(paths: &Paths, text: &[u8], now: DateTime<Utc>) -> Result<()> {
    let signed = Signed::parse(text)?;
    match signed.kind {
        Kind::License => install_license(paths, text, now)?,
        Kind::RevocationList => install_revocations(paths, text, &signed)?,
        Kind::Certificate => bail!("this is an issuing key's certificate, not a license"),
    }
    restart_service();
    Ok(())
}

fn install_license(paths: &Paths, text: &[u8], now: DateTime<Utc>) -> Result<()> {
    let verified = paths.check(text, &paths.open_key_store()?, now)?;
    let license = &verified.license;
    ensure!(!license.expired(now), "the license expired on {}", license.expires_at);
    // The license first: the other order could leave the old license refused if this stopped in between.
    paths.write(&paths.license_file, text, 0o640, true)?;
    let accepted = Accepted { latest_issued_at: Some(license.issued_at) };
    paths.write(&paths.accepted_file(), &serde_json::to_vec_pretty(&accepted)?, 0o600, false)?;
    println!("Installed license {}, valid until {}.", license.license_id, last_day(license));
    Ok(())
}

fn install_revocations(paths: &Paths, text: &[u8], signed: &Signed) -> Result<()> {
    let roots = built_in_roots()?;
    let list = RevocationList::verify(signed, &roots)?;
    // Read without its signature, so a list from a root key this version no longer trusts can still be replaced.
    if let Some(held) = read_optional(&paths.revoked_file())? {
        RevocationList::unverified(&Signed::parse(&held)?)?.check_successor(&list, &signed.key_id)?;
    }
    paths.write(&paths.revoked_file(), text, 0o600, false)?;
    println!("Installed revocation list {}.", list.number);
    Ok(())
}

/// The service reads its license at start.
fn restart_service() {
    if is_root() && Path::new("/run/systemd/system").exists() {
        let done = Command::new("systemctl").args(["try-restart", "subtle-native.service"]).status();
        if !done.is_ok_and(|s| s.success()) {
            eprintln!("Could not restart the service; run 'systemctl restart subtle-native'.");
        }
    }
}

/// `expires_at` is the first moment the license no longer works, usually midnight.
fn last_day(license: &License) -> chrono::NaiveDate {
    (license.expires_at - chrono::TimeDelta::seconds(1)).date_naive()
}

fn show(paths: &Paths, now: DateTime<Utc>) -> Result<()> {
    let store = paths.open_key_store()?;
    println!("Appliance ID: {}", appliance_id(&store.public_key()));
    let text = read_optional(&paths.license_file)?.context("no license is installed")?;
    let verified = paths.check(&text, &store, now).context("the installed license is refused")?;
    let license = &verified.license;
    println!("License:      {}", license.license_id);
    println!("Site:         {}", license.site);
    println!("Issued:       {} by {}", license.issued_at.date_naive(), verified.issuing_key);
    println!("Last day:     {}", last_day(license));
    println!("Key store:    {:?}", license.appliance.key_store);
    for p in &license.products {
        let models: Vec<_> = p.models.iter().map(|m| m.version.as_str()).collect();
        println!("Product:      {} on {:?}, models {}", p.name, p.devices, models.join(", "));
    }
    ensure!(!license.expired(now), "the license expired on {}", license.expires_at);
    println!("Days left:    {}", (license.expires_at - now).num_days());
    Ok(())
}
