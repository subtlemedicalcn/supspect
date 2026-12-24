//! The interface between the core and each product, such as SupSPECT.

use std::path::{Path, PathBuf};

use anyhow::Result;

/// One received instance of a series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    pub sop_instance_uid: String,
    pub sop_class_uid: String,
    pub path: PathBuf,
}

/// A complete series handed to a product.
#[derive(Debug, Clone)]
pub struct Series {
    pub study_instance_uid: String,
    pub series_instance_uid: String,
    pub modality: String,
    pub instances: Vec<Instance>,
}

/// What a product decides about a series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Accept,
    /// Never enhanced; the reason is logged and stored. Originals reach PACS by the scanner's own route.
    Decline(String),
}

/// A product turns an accepted series into new DICOM instances.
///
/// The worker owns its products on one thread, so a product may hold GPU state.
pub trait Product {
    fn name(&self) -> &str;

    /// Fail-safe gate: return `Decline` for anything the product is not validated for.
    fn decide(&self, series: &Series) -> Decision;

    /// Write the output instances into `out_dir`, which exists and is empty, and return their paths.
    fn process(&mut self, series: &Series, out_dir: &Path) -> Result<Vec<PathBuf>>;
}

/// Builds the products on the worker thread, so GPU state is created where it is used.
pub type ProductFactory = Box<dyn FnOnce() -> Result<Vec<Box<dyn Product>>> + Send>;
