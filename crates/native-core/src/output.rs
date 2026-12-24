//! How products identify the series they write: UIDs and Image Type, from `[output]`.
//!
//! Output UIDs are derived from the input UIDs and a product salt, so running the same job again
//! produces the same UIDs, and PACS replaces a repeated output instead of storing a second copy.

use anyhow::{Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::scp::is_valid_uid;

/// Subtle Medical's registered UID root, shared with Subtle Edge and the Subtle apps.
/// `uid_root = "subtle"` selects it, and it replaces an input root that leaves too little room.
pub const SUBTLE_UID_ROOT: &str = "1.2.826.0.1.3680043.10.221";

/// Digits of the hash kept after the root, enough to make collisions negligible.
const MIN_DIGITS: usize = 20;

/// `[output]` in the service configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputConfig {
    /// `"input"`: the root of each input UID, its last component removed; `"subtle"`: Subtle Medical's root;
    /// or any other organization UID root.
    #[serde(default = "default_uid_root")]
    pub uid_root: String,
    /// Empty: keep the input's Image Type; otherwise these replace its first values, such as DERIVED, SECONDARY.
    #[serde(default)]
    pub image_type: Vec<String>,
}

fn default_uid_root() -> String {
    "input".into()
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self { uid_root: default_uid_root(), image_type: Vec::new() }
    }
}

impl OutputConfig {
    pub fn validate(&self) -> Result<()> {
        if self.uid_root != "input" && self.uid_root != "subtle" {
            ensure!(
                is_valid_uid(&self.uid_root) && self.uid_root.len() <= 64 - 1 - MIN_DIGITS,
                "output.uid_root must be \"input\", \"subtle\" or a UID root of at most {} characters, not {:?}",
                64 - 1 - MIN_DIGITS,
                self.uid_root
            );
        }
        ensure!(
            self.image_type.len() <= 2,
            "output.image_type takes at most 2 values, such as [\"DERIVED\", \"SECONDARY\"]"
        );
        if let Some(v) = self.image_type.first() {
            ensure!(
                v == "ORIGINAL" || v == "DERIVED",
                "output.image_type value 1 must be ORIGINAL or DERIVED, not {v:?}"
            );
        }
        if let Some(v) = self.image_type.get(1) {
            ensure!(
                v == "PRIMARY" || v == "SECONDARY",
                "output.image_type value 2 must be PRIMARY or SECONDARY, not {v:?}"
            );
        }
        Ok(())
    }

    /// The output UID for `input_uid`; the same input and salt always give the same UID.
    ///
    /// `salt` names everything that changes the output, such as the product, its settings and the model,
    /// so a different output never reuses a UID.
    pub fn uid_for(&self, input_uid: &str, salt: &str) -> String {
        let root = match self.uid_root.as_str() {
            "input" => input_root(input_uid).unwrap_or(SUBTLE_UID_ROOT),
            "subtle" => SUBTLE_UID_ROOT,
            other => other,
        };
        derive_uid(root, input_uid, salt)
    }

    /// The output Image Type: the configured values in front, the rest of the input's values kept.
    pub fn image_type_for(&self, input: &[String]) -> Vec<String> {
        let mut out = self.image_type.clone();
        out.extend(input.iter().skip(self.image_type.len()).cloned());
        out
    }
}

/// `input_uid` without its last component, shortened by whole components until the hash fits.
pub fn input_root(input_uid: &str) -> Option<&str> {
    if !is_valid_uid(input_uid) {
        return None;
    }
    let mut root = input_uid.rsplit_once('.')?.0;
    while root.len() > 64 - 1 - MIN_DIGITS {
        root = root.rsplit_once('.')?.0;
    }
    root.contains('.').then_some(root)
}

/// `<root>.<digits>`, the digits from SHA-256 of the salt and the input UID, filling up to 64 characters.
pub fn derive_uid(root: &str, input_uid: &str, salt: &str) -> String {
    let mut h = Sha256::new();
    h.update(salt.as_bytes());
    h.update([0]);
    h.update(input_uid.as_bytes());
    let n = u128::from_be_bytes(h.finalize()[..16].try_into().expect("16 bytes"));
    let digits = n.to_string();
    let room = 64 - root.len() - 1;
    format!("{root}.{}", &digits[..digits.len().min(room)])
}

#[cfg(test)]
#[path = "../../../test/unit/native-core/output.rs"]
mod tests;
