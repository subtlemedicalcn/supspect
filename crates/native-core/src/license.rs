//! Licenses, the certificates of the keys that sign them, and revocation lists.
//!
//! An offline root key, whose public half is built into the program, certifies issuing keys; an issuing key
//! signs licenses and revocation lists. The requirements, R-LIC-1 to R-LIC-18, are in
//! `docs/architecture/licensing.org`. `subtle-nativecore-license` issues; this module defines and checks.

use std::collections::BTreeSet;

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, TimeDelta, Utc};
use ed25519_dalek::{Signature, Signer};
pub use ed25519_dalek::{SigningKey, VerifyingKey};
use p256::PublicKey;
use p256::elliptic_curve::sec1::ToEncodedPoint;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::hpke;
use crate::keystore::{KeyStore, KeyStoreKind, decode_public_key};
use crate::model_file::ModelKey;

const FORMAT: u32 = 1;
const ALG: &str = "ed25519";
const WRAP_INFO: &[u8] = b"subtle-native model key 1";
/// The longest term of a license for the `file` key store: one year, leap years included.
pub const MAX_FILE_LICENSE_DAYS: i64 = 366;
/// The longest validity of an issuing key's certificate: two years.
pub const MAX_CERTIFICATE_DAYS: i64 = 731;
/// How far an appliance's clock may be behind before a new license counts as not valid yet.
const CLOCK_TOLERANCE: TimeDelta = TimeDelta::days(1);

/// A public root key that this program trusts.
#[derive(Debug, Clone)]
pub struct RootKey {
    pub key_id: String,
    pub key: VerifyingKey,
}

/// The current and the next root key, each as its key ID and base64 public key, as
/// `subtle-nativecore-license root init` prints them. No root key has been created yet.
const ROOT_KEYS: [Option<(&str, &str)>; 2] = [None, None];

/// Printed at every start of a test build; `packaging/build-deb.sh` refuses a binary that contains it.
#[cfg(feature = "test-keys")]
pub const TEST_KEYS_WARNING: &str = "TEST BUILD: accepts licenses signed by the public test key";

/// The root keys built into this program.
pub fn built_in_roots() -> Result<Vec<RootKey>> {
    #[allow(unused_mut)]
    let mut roots = ROOT_KEYS
        .iter()
        .flatten()
        .map(|(key_id, key)| Ok(RootKey { key_id: key_id.to_string(), key: decode_verifying_key(key)? }))
        .collect::<Result<Vec<_>>>()?;
    // Its private half is public, in test/fixtures/license-test-root.key.
    #[cfg(feature = "test-keys")]
    roots.push(RootKey { key_id: "root-test".into(), key: SigningKey::from_bytes(&[0x42; 32]).verifying_key() });
    Ok(roots)
}

pub fn encode_verifying_key(key: &VerifyingKey) -> String {
    BASE64.encode(key.as_bytes())
}

pub fn decode_verifying_key(text: &str) -> Result<VerifyingKey> {
    let bytes = BASE64.decode(text).context("the public key is not base64")?;
    let bytes = bytes.as_slice().try_into().context("an Ed25519 public key is 32 bytes")?;
    VerifyingKey::from_bytes(bytes).context("not an Ed25519 public key")
}

/// What a signed file holds. Each kind signs under its own prefix, so one never passes for another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Certificate,
    License,
    RevocationList,
}

impl Kind {
    fn message(self, payload: &[u8]) -> Vec<u8> {
        let prefix: &[u8] = match self {
            Kind::Certificate => b"subtle-native certificate 1\0",
            Kind::License => b"subtle-native license 1\0",
            Kind::RevocationList => b"subtle-native revocation list 1\0",
        };
        [prefix, payload].concat()
    }
}

/// A signed file. The payload is the exact signed bytes, so re-serializing JSON never breaks a signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signed {
    #[serde(rename = "type")]
    pub kind: Kind,
    /// Base64 of the payload's JSON.
    pub payload: String,
    pub alg: String,
    pub key_id: String,
    /// The issuing key's certificate from a root key; absent in a certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<Box<Signed>>,
    pub signature: String,
}

impl Signed {
    pub fn sign(
        kind: Kind,
        payload: &impl Serialize,
        key_id: &str,
        key: &SigningKey,
        certificate: Option<&Signed>,
    ) -> Result<Self> {
        let payload = serde_json::to_vec(payload)?;
        Ok(Self {
            kind,
            signature: BASE64.encode(key.sign(&kind.message(&payload)).to_bytes()),
            payload: BASE64.encode(payload),
            alg: ALG.into(),
            key_id: key_id.into(),
            certificate: certificate.cloned().map(Box::new),
        })
    }

    pub fn parse(text: &[u8]) -> Result<Self> {
        serde_json::from_slice(text).context("not a Subtle license file or revocation list")
    }

    fn verify<T: DeserializeOwned>(&self, kind: Kind, key: &VerifyingKey) -> Result<T> {
        ensure!(self.kind == kind, "expected a {kind:?}, found a {:?}", self.kind);
        ensure!(self.alg == ALG, "unknown signature algorithm {:?}", self.alg);
        let payload = BASE64.decode(&self.payload).context("the payload is not base64")?;
        let signature = BASE64.decode(&self.signature).context("the signature is not base64")?;
        let signature = Signature::from_slice(&signature).context("the signature is damaged")?;
        key.verify_strict(&kind.message(&payload), &signature)
            .map_err(|_| anyhow!("the signature by {} is wrong: the file is damaged or altered", self.key_id))?;
        serde_json::from_slice(&payload).context("the signed content is not one this version understands")
    }

    /// Before a newly signed file leaves the issuer: its issuing key matches the certificate, which is valid now.
    /// The root key is not at hand there, so its signature is checked only by the readers.
    pub fn check_signer(&self, now: DateTime<Utc>) -> Result<()> {
        let signed = self.certificate.as_deref().context("the issuing key's certificate is missing")?;
        let payload = BASE64.decode(&signed.payload).context("the certificate is damaged")?;
        let certificate: Certificate = serde_json::from_slice(&payload).context("the certificate is damaged")?;
        ensure!(certificate.key_id == self.key_id, "the certificate is for another issuing key");
        ensure!(
            certificate.not_before <= now && now <= certificate.not_after,
            "issuing key {} may sign only from {} to {}",
            self.key_id,
            certificate.not_before,
            certificate.not_after
        );
        self.verify::<serde_json::Value>(self.kind, &decode_verifying_key(&certificate.public_key)?)?;
        Ok(())
    }

    /// Check the chain from a root key through the issuing key to this file (R-LIC-1).
    fn verify_issued<T: Issued>(&self, roots: &[RootKey]) -> Result<(T, String)> {
        let signed = self.certificate.as_deref().context("the issuing key's certificate is missing")?;
        ensure!(!roots.is_empty(), "this build has no license root key, so it accepts no license");
        let root = roots
            .iter()
            .find(|r| r.key_id == signed.key_id)
            .with_context(|| format!("its root key {:?} is not one this version trusts", signed.key_id))?;
        let certificate: Certificate =
            signed.verify(Kind::Certificate, &root.key).context("in the issuing key's certificate")?;
        ensure!(certificate.format == FORMAT, "unknown certificate format {}", certificate.format);
        ensure!(certificate.key_id == self.key_id, "the certificate is for another issuing key");
        let payload: T = self.verify(T::KIND, &decode_verifying_key(&certificate.public_key)?)?;
        let at = payload.issued_at();
        ensure!(
            certificate.not_before <= at && at <= certificate.not_after,
            "it was issued on {at}, outside the validity of issuing key {}",
            certificate.key_id
        );
        Ok((payload, certificate.key_id))
    }
}

trait Issued: DeserializeOwned {
    const KIND: Kind;
    fn issued_at(&self) -> DateTime<Utc>;
}

/// A root key's statement that an issuing key may sign, for a time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Certificate {
    pub format: u32,
    pub key_id: String,
    pub public_key: String,
    pub not_before: DateTime<Utc>,
    pub not_after: DateTime<Utc>,
}

impl Certificate {
    /// Certify `key` as an issuing key from `not_before`, for at most [`MAX_CERTIFICATE_DAYS`].
    pub fn issue(
        key_id: &str,
        key: &VerifyingKey,
        not_before: DateTime<Utc>,
        days: i64,
        root_id: &str,
        root: &SigningKey,
    ) -> Result<Signed> {
        ensure!((1..=MAX_CERTIFICATE_DAYS).contains(&days), "a certificate lasts 1 to {MAX_CERTIFICATE_DAYS} days");
        let certificate = Certificate {
            format: FORMAT,
            key_id: key_id.into(),
            public_key: encode_verifying_key(key),
            not_before,
            not_after: not_before + TimeDelta::days(days),
        };
        Signed::sign(Kind::Certificate, &certificate, root_id, root, None)
    }
}

/// The appliance's short name in the portal and on paper: it follows from the appliance key alone.
pub fn appliance_id(key: &PublicKey) -> String {
    format!("snk1_{:x}", Sha256::digest(key.to_encoded_point(false).as_bytes()))
}

/// What `subtle-native provision` writes and a customer sends to apply for a license. It holds no secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvisioningRequest {
    pub format: u32,
    pub appliance_id: String,
    pub key_store: KeyStoreKind,
    pub public_key: String,
    pub site: String,
    /// For support only; nothing depends on these.
    pub software_version: String,
    pub os: Option<String>,
    pub cpu: Option<String>,
    pub board_serial: Option<String>,
}

impl ProvisioningRequest {
    pub fn new(store: &dyn KeyStore, site: &str, software_version: &str) -> Result<Self> {
        check_site(site)?;
        let key = store.public_key();
        Ok(Self {
            format: FORMAT,
            appliance_id: appliance_id(&key),
            key_store: store.kind(),
            public_key: crate::keystore::encode_public_key(&key),
            site: site.into(),
            software_version: software_version.into(),
            os: None,
            cpu: None,
            board_serial: None,
        })
    }

    pub fn parse(text: &[u8]) -> Result<Self> {
        let request: Self = serde_json::from_slice(text).context("not a provisioning request")?;
        ensure!(request.format == FORMAT, "unknown provisioning request format {}", request.format);
        check_site(&request.site)?;
        ensure!(
            request.appliance_id == appliance_id(&decode_public_key(&request.public_key)?),
            "the appliance ID does not match the public key: the request is damaged or altered"
        );
        Ok(request)
    }
}

/// The site name goes to logs and terminals.
fn check_site(site: &str) -> Result<()> {
    ensure!(
        !site.trim().is_empty() && site.chars().count() <= 200 && !site.chars().any(char::is_control),
        "the site name must be 1 to 200 characters, without control characters"
    );
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LicensedDevice {
    Cpu,
    Cuda,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct License {
    pub format: u32,
    pub license_id: String,
    pub issued_at: DateTime<Utc>,
    pub not_before: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// The hospital's name; never personal data.
    pub site: String,
    pub appliance: Appliance,
    pub products: Vec<LicensedProduct>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Appliance {
    pub key_store: KeyStoreKind,
    pub public_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LicensedProduct {
    pub name: String,
    pub devices: Vec<LicensedDevice>,
    pub models: Vec<LicensedModel>,
}

/// One model version, with its data key wrapped to the appliance key; both fields are base64.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LicensedModel {
    pub version: String,
    pub encapsulated_key: String,
    pub wrapped_key: String,
}

impl LicensedModel {
    pub fn wrap(license_id: &str, product: &str, version: &str, key: &ModelKey, to: &PublicKey) -> Result<Self> {
        let (enc, wrapped) = hpke::seal(to, WRAP_INFO, &wrap_aad(license_id, product, version)?, key.as_bytes())?;
        Ok(Self { version: version.into(), encapsulated_key: BASE64.encode(enc), wrapped_key: BASE64.encode(wrapped) })
    }
}

/// Ties a wrapped key to its license and model, so it cannot be moved to another.
fn wrap_aad(license_id: &str, product: &str, version: &str) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&(license_id, product, version))?)
}

impl Issued for License {
    const KIND: Kind = Kind::License;
    fn issued_at(&self) -> DateTime<Utc> {
        self.issued_at
    }
}

/// A license whose signatures are good, and the issuing key that signed it.
#[derive(Debug, Clone)]
pub struct VerifiedLicense {
    pub license: License,
    pub issuing_key: String,
}

impl License {
    /// Check the signatures and the license's own rules, but nothing about this appliance.
    pub fn verify(signed: &Signed, roots: &[RootKey]) -> Result<VerifiedLicense> {
        let (license, issuing_key) = signed.verify_issued::<License>(roots)?;
        license.validate()?;
        Ok(VerifiedLicense { license, issuing_key })
    }

    /// The rules every license keeps, checked when it is issued and again on the appliance.
    pub fn validate(&self) -> Result<()> {
        ensure!(self.format == FORMAT, "unknown license format {}", self.format);
        ensure!(!self.license_id.is_empty(), "the license has no ID");
        check_site(&self.site)?;
        ensure!(self.not_before < self.expires_at, "the license expires before it starts");
        ensure!(self.issued_at < self.expires_at, "the license expires before it was issued");
        ensure!(!self.products.is_empty(), "the license names no product");
        let mut names = BTreeSet::new();
        for p in &self.products {
            ensure!(names.insert(&p.name), "product {} is licensed twice", p.name);
            ensure!(!p.devices.is_empty(), "product {} is licensed for no device", p.name);
            ensure!(!p.models.is_empty(), "product {} is licensed for no model", p.name);
            let versions: BTreeSet<_> = p.models.iter().map(|m| &m.version).collect();
            ensure!(versions.len() == p.models.len(), "a model version of {} is licensed twice", p.name);
        }
        match self.appliance.key_store {
            KeyStoreKind::File => {
                for p in &self.products {
                    ensure!(
                        p.name == "supspect" && p.devices == [LicensedDevice::Cpu],
                        "without TPM 2.0, only supspect on the CPU can be licensed, not {} on {:?}",
                        p.name,
                        p.devices
                    );
                }
                ensure!(
                    self.expires_at - self.issued_at <= TimeDelta::days(MAX_FILE_LICENSE_DAYS),
                    "without TPM 2.0, a license lasts at most {MAX_FILE_LICENSE_DAYS} days"
                );
            }
        }
        Ok(())
    }

    pub fn expired(&self, now: DateTime<Utc>) -> bool {
        now >= self.expires_at
    }

    /// The data key of a licensed model version.
    pub fn model_key(&self, product: &str, version: &str, store: &dyn KeyStore) -> Result<ModelKey> {
        let model = self
            .products
            .iter()
            .filter(|p| p.name == product)
            .flat_map(|p| &p.models)
            .find(|m| m.version == version)
            .with_context(|| format!("the license does not cover {product} model {version}"))?;
        let field = |text| BASE64.decode(text).context("the wrapped key is not base64");
        let key = hpke::open(
            store,
            &field(&model.encapsulated_key)?,
            WRAP_INFO,
            &wrap_aad(&self.license_id, product, version)?,
            &field(&model.wrapped_key)?,
        )
        .with_context(|| format!("unwrapping the key of {product} model {version}"))?;
        ModelKey::from_bytes(&key)
    }
}

impl VerifiedLicense {
    /// Check the license against this appliance. Expiry is separate, in [`License::expired`], because an
    /// expired license stops enhancement and not the service.
    pub fn check(
        &self,
        store: &dyn KeyStore,
        revoked: Option<&RevocationList>,
        latest_issued_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let license = &self.license;
        if let Some(list) = revoked {
            // Whatever its date, because a stolen key signs with any date (R-LIC-15).
            if list.issuing_keys.contains(&self.issuing_key) {
                bail!("revoked: revocation list {} revokes its issuing key {}", list.number, self.issuing_key);
            }
            if list.licenses.contains(&license.license_id) {
                bail!("revoked: revocation list {} revokes license {}", list.number, license.license_id);
            }
        }
        ensure!(
            license.appliance.key_store == store.kind()
                && decode_public_key(&license.appliance.public_key)? == store.public_key(),
            "the license is for another appliance; this one is {}",
            appliance_id(&store.public_key())
        );
        if let Some(latest) = latest_issued_at {
            ensure!(
                license.issued_at >= latest,
                "the license was issued on {}, but this appliance already accepted one issued on {latest}",
                license.issued_at
            );
        }
        ensure!(
            now + CLOCK_TOLERANCE >= license.not_before,
            "the license is valid only from {}; the clock says {now}",
            license.not_before
        );
        for p in &license.products {
            for m in &p.models {
                license.model_key(&p.name, &m.version, store)?;
            }
        }
        Ok(())
    }
}

/// Every revoked license and issuing key so far; a higher number replaces a lower one (R-LIC-12 to R-LIC-14).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevocationList {
    pub format: u32,
    pub number: u64,
    pub issued_at: DateTime<Utc>,
    pub licenses: BTreeSet<String>,
    pub issuing_keys: BTreeSet<String>,
}

impl Issued for RevocationList {
    const KIND: Kind = Kind::RevocationList;
    fn issued_at(&self) -> DateTime<Utc> {
        self.issued_at
    }
}

impl RevocationList {
    pub fn verify(signed: &Signed, roots: &[RootKey]) -> Result<Self> {
        let (list, issuing_key) = signed.verify_issued::<RevocationList>(roots)?;
        ensure!(list.format == FORMAT, "unknown revocation list format {}", list.format);
        ensure!(!list.issuing_keys.contains(&issuing_key), "the revocation list revokes the key that signed it");
        Ok(list)
    }

    /// The content without checking who signed it, only to compare it with a newer list.
    pub fn unverified(signed: &Signed) -> Result<Self> {
        let payload = BASE64.decode(&signed.payload).context("the revocation list is damaged")?;
        serde_json::from_slice(&payload).context("the revocation list is damaged")
    }

    /// Whether `next`, signed by `next_signer`, may replace this list.
    pub fn check_successor(&self, next: &RevocationList, next_signer: &str) -> Result<()> {
        ensure!(
            next.number > self.number || next == self,
            "revocation list {} is not newer than list {}, which this appliance holds",
            next.number,
            self.number
        );
        // Otherwise a stolen, revoked key could sign a list that takes its own revocation back.
        ensure!(
            !self.issuing_keys.contains(next_signer),
            "revocation list {} is signed by {next_signer}, which list {} revokes",
            next.number,
            self.number
        );
        Ok(())
    }

    /// The first list, or the next one after `previous`, which keeps everything already revoked.
    pub fn next(
        previous: Option<&RevocationList>,
        licenses: impl IntoIterator<Item = String>,
        issuing_keys: impl IntoIterator<Item = String>,
        issued_at: DateTime<Utc>,
    ) -> Self {
        let mut list = previous.cloned().unwrap_or(RevocationList {
            format: FORMAT,
            number: 0,
            issued_at,
            licenses: BTreeSet::new(),
            issuing_keys: BTreeSet::new(),
        });
        list.number += 1;
        list.issued_at = issued_at;
        list.licenses.extend(licenses);
        list.issuing_keys.extend(issuing_keys);
        list
    }
}

impl License {
    /// A license for the appliance in `request`, starting now, with no product yet.
    pub fn for_request(
        request: &ProvisioningRequest,
        license_id: String,
        issued_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Self {
        License {
            format: FORMAT,
            license_id,
            issued_at,
            not_before: issued_at,
            expires_at,
            site: request.site.clone(),
            appliance: Appliance { key_store: request.key_store, public_key: request.public_key.clone() },
            products: Vec::new(),
        }
    }
}

#[cfg(test)]
#[path = "../../../test/unit/native-core/license.rs"]
mod tests;
