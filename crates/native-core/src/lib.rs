//! Subtle Native Core: the shared DICOM node behind SupSPECT, SupCT and SupMR.
//!
//! A scanner sends a series to the receiver ([`scp`]), which stores each instance and records it in the
//! crash-safe queue ([`store`]). When the series is complete, the worker hands it to the first
//! [`product::Product`] that accepts it, and the sender ([`scu`]) delivers the outputs to every destination,
//! with retries. Series that no product accepts are never enhanced.

pub mod config;
mod hpke;
pub mod keystore;
pub mod license;
pub mod model_file;
pub mod output;
pub mod product;
pub mod scp;
pub mod scu;
pub mod service;
pub mod store;

pub use config::Config;
pub use output::OutputConfig;
pub use product::{Decision, Instance, Product, ProductFactory, Series};
pub use service::Service;
