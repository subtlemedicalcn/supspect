//! Service configuration, read from one TOML file.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub node: NodeConfig,
    #[serde(default)]
    pub destinations: Vec<Destination>,
    #[serde(default)]
    pub retry: RetryConfig,
    /// Product-specific tables, such as `[products.supspect]`, read by each product.
    #[serde(default)]
    pub products: toml::Table,
}

/// The DICOM node this service presents to scanners.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    pub ae_title: String,
    #[serde(default = "default_bind")]
    pub bind: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// Holds the job queue database and the received and produced instances.
    pub data_dir: PathBuf,
    /// A series is complete when no instance of it arrived for this long.
    #[serde(default = "default_quiet")]
    pub series_quiet_seconds: u64,
    #[serde(default = "default_max_pdu")]
    pub max_pdu_length: u32,
}

/// A DICOM node that receives every produced series, such as PACS.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub name: String,
    pub ae_title: String,
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetryConfig {
    /// Attempts to send one instance to one destination before it fails.
    #[serde(default = "default_send_attempts")]
    pub max_send_attempts: u32,
    /// Attempts to process one series before it fails.
    #[serde(default = "default_process_attempts")]
    pub max_process_attempts: u32,
    #[serde(default = "default_initial_backoff")]
    pub initial_backoff_seconds: u64,
    #[serde(default = "default_max_backoff")]
    pub max_backoff_seconds: u64,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_send_attempts: default_send_attempts(),
            max_process_attempts: default_process_attempts(),
            initial_backoff_seconds: default_initial_backoff(),
            max_backoff_seconds: default_max_backoff(),
        }
    }
}

impl RetryConfig {
    /// Delay before the next try after `failed_attempts` failures: exponential, capped.
    pub fn backoff_seconds(&self, failed_attempts: u32) -> u64 {
        let exp = failed_attempts.saturating_sub(1).min(32);
        self.initial_backoff_seconds.saturating_mul(1u64 << exp).min(self.max_backoff_seconds)
    }
}

fn default_bind() -> String {
    "0.0.0.0".into()
}
fn default_port() -> u16 {
    11112
}
fn default_quiet() -> u64 {
    5
}
fn default_max_pdu() -> u32 {
    65536
}
fn default_send_attempts() -> u32 {
    10
}
fn default_process_attempts() -> u32 {
    3
}
fn default_initial_backoff() -> u64 {
    5
}
fn default_max_backoff() -> u64 {
    600
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("in {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<()> {
        check_ae_title(&self.node.ae_title)?;
        ensure!(!self.destinations.is_empty(), "at least one [[destinations]] entry is required");
        let mut names = HashSet::new();
        for d in &self.destinations {
            check_ae_title(&d.ae_title)?;
            ensure!(names.insert(&d.name), "destination name {:?} is used twice", d.name);
        }
        ensure!(self.retry.max_send_attempts >= 1, "retry.max_send_attempts must be at least 1");
        ensure!(self.retry.max_process_attempts >= 1, "retry.max_process_attempts must be at least 1");
        Ok(())
    }

    pub fn destination(&self, name: &str) -> Option<&Destination> {
        self.destinations.iter().find(|d| d.name == name)
    }
}

fn check_ae_title(ae: &str) -> Result<()> {
    ensure!(
        !ae.trim().is_empty() && ae.len() <= 16 && ae.chars().all(|c| c.is_ascii_graphic() || c == ' '),
        "AE title {ae:?} must be 1 to 16 printable ASCII characters"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
        [node]
        ae_title = "SUBTLE"
        data_dir = "/tmp/x"
        [[destinations]]
        name = "pacs"
        ae_title = "PACS"
        host = "127.0.0.1"
        port = 11113
    "#;

    #[test]
    fn minimal_config_gets_defaults() {
        let c = Config::parse(MINIMAL).unwrap();
        assert_eq!(c.node.port, 11112);
        assert_eq!(c.node.series_quiet_seconds, 5);
        assert_eq!(c.retry.max_send_attempts, 10);
        assert_eq!(c.destination("pacs").unwrap().port, 11113);
    }

    #[test]
    fn rejects_missing_destination_and_bad_ae_title() {
        let no_dest = "[node]\nae_title = \"A\"\ndata_dir = \"/tmp\"\n";
        assert!(Config::parse(no_dest).is_err());
        let long_ae = MINIMAL.replace("\"SUBTLE\"", "\"THIS_AE_TITLE_IS_TOO_LONG\"");
        assert!(Config::parse(&long_ae).is_err());
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(Config::parse(&format!("{MINIMAL}\n[retry]\nmax_atempts = 3\n")).is_err());
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let r = RetryConfig { initial_backoff_seconds: 5, max_backoff_seconds: 60, ..Default::default() };
        assert_eq!(r.backoff_seconds(1), 5);
        assert_eq!(r.backoff_seconds(2), 10);
        assert_eq!(r.backoff_seconds(4), 40);
        assert_eq!(r.backoff_seconds(5), 60);
        assert_eq!(r.backoff_seconds(99), 60);
    }
}
