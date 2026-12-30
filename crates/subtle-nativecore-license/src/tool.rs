//! What the tool's commands do; each returns the JSON object that `main` prints.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, NaiveDate, SubsecRound, Utc};
use clap::Args;
use native_core::keystore::decode_public_key;
use native_core::license::{
    Kind, License, LicensedDevice, LicensedModel, LicensedProduct, ProvisioningRequest, RevocationList, RootKey,
    Signed, appliance_id, built_in_roots,
};
use native_core::model_file;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::keys::{Home, read_root_public_key, write_new};

#[derive(Args)]
pub struct ModelArgs {
    #[arg(long)]
    pub product: String,
    #[arg(long)]
    pub version: String,
    /// The trained model: a PyTorch .pth state dict, or .safetensors.
    #[arg(long = "in")]
    pub input: PathBuf,
    #[arg(long)]
    pub out: PathBuf,
}

#[derive(Args)]
pub struct IssueArgs {
    /// The request.json from the appliance.
    #[arg(long)]
    pub request: PathBuf,
    /// The issuing key to sign with.
    #[arg(long)]
    pub issuing_key: String,
    /// A model version to license, as product:version:devices, such as supspect:1.0.0:cpu; repeatable.
    #[arg(long = "product", required = true)]
    pub products: Vec<ProductArg>,
    /// The last day of the license, such as 2027-12-30, in UTC.
    #[arg(long)]
    pub expires: NaiveDate,
    #[arg(long)]
    pub out: PathBuf,
}

#[derive(Args)]
pub struct RevokeArgs {
    /// The newest revocation list; required unless --first.
    #[arg(long, required_unless_present = "first")]
    pub previous: Option<PathBuf>,
    /// Issue list 1, when no list exists yet.
    #[arg(long, conflicts_with = "previous")]
    pub first: bool,
    /// The root public key that certified the previous list's issuing key; the built-in ones without it.
    #[arg(long)]
    pub root: Option<PathBuf>,
    /// The issuing key to sign with.
    #[arg(long)]
    pub issuing_key: String,
    /// A license ID to revoke; repeatable.
    #[arg(long = "license")]
    pub licenses: Vec<String>,
    /// An issuing key ID to revoke, with every license it signed; repeatable.
    #[arg(long = "revoke-issuing-key")]
    pub issuing_keys: Vec<String>,
    #[arg(long)]
    pub out: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductArg {
    pub name: String,
    pub version: String,
    pub devices: Vec<LicensedDevice>,
}

impl FromStr for ProductArg {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let parts: Vec<_> = text.split(':').collect();
        let [name, version, devices] = parts[..] else { bail!("expected product:version:devices") };
        let devices = devices
            .split(',')
            .map(|d| match d {
                "cpu" => Ok(LicensedDevice::Cpu),
                "cuda" => Ok(LicensedDevice::Cuda),
                other => bail!("unknown device {other:?}; use cpu or cuda"),
            })
            .collect::<Result<_>>()?;
        Ok(Self { name: name.into(), version: version.into(), devices })
    }
}

/// Whole seconds, which is all that licenses need.
pub fn now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(0)
}

pub fn encrypt_model(home: &Home, args: &ModelArgs) -> Result<Value> {
    let model = read_model(&args.input).with_context(|| format!("reading the model {}", args.input.display()))?;
    ensure!(!args.out.exists(), "{} already exists", args.out.display());
    let key = home.new_model_key(&args.product, &args.version)?;
    write_new(&args.out, &model_file::encrypt(&args.product, &args.version, &model, &key)?, 0o644)?;
    let header = model_file::read_header(&args.out)?;
    Ok(json!({ "product": header.product, "version": header.version, "sha256": header.sha256, "file": args.out }))
}

/// The model as safetensors bytes, converted in memory from PyTorch's format when needed.
fn read_model(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    let bytes = match path.extension().and_then(|e| e.to_str()) {
        Some("safetensors") => std::fs::read(path)?,
        Some("pth" | "pt") => {
            let tensors: HashMap<_, _> = candle_core::pickle::read_all(path)?.into_iter().collect();
            ensure!(!tensors.is_empty(), "the file holds no tensors");
            safetensors::serialize(&tensors, None)?
        }
        _ => bail!("expected a .pth, .pt or .safetensors file"),
    };
    let bytes = Zeroizing::new(bytes);
    safetensors::SafeTensors::deserialize(&bytes).context("the model is not valid safetensors")?;
    Ok(bytes)
}

pub fn issue(home: &Home, args: &IssueArgs, now: DateTime<Utc>) -> Result<Value> {
    let text = std::fs::read(&args.request).with_context(|| format!("reading {}", args.request.display()))?;
    let request = ProvisioningRequest::parse(&text)?;
    let appliance = decode_public_key(&request.public_key)?;
    let issuing = home.issuing(&args.issuing_key)?;

    // The license still works on its last day.
    let expires = args.expires.succ_opt().context("the expiry date is out of range")?;
    let expires = expires.and_hms_opt(0, 0, 0).context("the expiry date is out of range")?.and_utc();
    ensure!(expires > now, "the expiry date {} has passed", args.expires);
    let mut license = License::for_request(&request, uuid::Uuid::new_v4().to_string(), now, expires);
    for p in &args.products {
        let key = home.model_key(&p.name, &p.version)?;
        let model = LicensedModel::wrap(&license.license_id, &p.name, &p.version, &key, &appliance)?;
        match license.products.iter_mut().find(|l| l.name == p.name) {
            Some(l) => {
                ensure!(l.devices == p.devices, "{} is given with different devices", p.name);
                l.models.push(model);
            }
            None => license.products.push(LicensedProduct {
                name: p.name.clone(),
                devices: p.devices.clone(),
                models: vec![model],
            }),
        }
    }
    license.validate()?;
    let signed = Signed::sign(Kind::License, &license, &issuing.id, &issuing.key, Some(&issuing.certificate))?;
    signed.check_signer(now)?;
    write_new(&args.out, &serde_json::to_vec_pretty(&signed)?, 0o644)?;
    Ok(json!({
        "license_id": license.license_id,
        "appliance_id": request.appliance_id,
        "site": license.site,
        "issued_at": license.issued_at,
        "expires_at": license.expires_at,
        "issuing_key": issuing.id,
        "file": args.out,
    }))
}

pub fn revoke(home: &Home, args: &RevokeArgs, now: DateTime<Utc>) -> Result<Value> {
    ensure!(!args.licenses.is_empty() || !args.issuing_keys.is_empty(), "name a license or an issuing key to revoke");
    let previous = match &args.previous {
        Some(path) => {
            let signed = read_signed(path)?;
            Some(RevocationList::verify(&signed, &roots(args.root.as_deref())?)?)
        }
        None => None,
    };
    let issuing = home.issuing(&args.issuing_key)?;
    let list = RevocationList::next(previous.as_ref(), args.licenses.clone(), args.issuing_keys.clone(), now);
    ensure!(
        !list.issuing_keys.contains(&issuing.id),
        "{} is revoked, so appliances would refuse the list; sign it with another issuing key",
        issuing.id
    );
    let signed = Signed::sign(Kind::RevocationList, &list, &issuing.id, &issuing.key, Some(&issuing.certificate))?;
    signed.check_signer(now)?;
    write_new(&args.out, &serde_json::to_vec_pretty(&signed)?, 0o644)?;
    Ok(json!({ "number": list.number, "licenses": list.licenses, "issuing_keys": list.issuing_keys, "file": args.out }))
}

pub fn verify(file: &Path, root: Option<&Path>) -> Result<Value> {
    let signed = read_signed(file)?;
    let roots = roots(root)?;
    Ok(match signed.kind {
        Kind::License => {
            let verified = License::verify(&signed, &roots)?;
            let id = appliance_id(&decode_public_key(&verified.license.appliance.public_key)?);
            json!({
                "type": signed.kind,
                "issuing_key": verified.issuing_key,
                "appliance_id": id,
                "expired": verified.license.expired(now()),
                "content": verified.license,
            })
        }
        Kind::RevocationList => {
            let list = RevocationList::verify(&signed, &roots)?;
            json!({ "type": signed.kind, "issuing_key": signed.key_id, "content": list })
        }
        Kind::Certificate => bail!("this is an issuing key's certificate, not a license or revocation list"),
    })
}

fn read_signed(path: &Path) -> Result<Signed> {
    Signed::parse(&std::fs::read(path).with_context(|| format!("reading {}", path.display()))?)
}

fn roots(file: Option<&Path>) -> Result<Vec<RootKey>> {
    match file {
        Some(path) => Ok(vec![read_root_public_key(path)?]),
        None => built_in_roots(),
    }
}

#[cfg(test)]
#[path = "../../../test/unit/subtle-nativecore-license/tool.rs"]
mod tests;
