//! Where inference runs: the GPU when one is usable, otherwise the CPU.

use anyhow::{Context, Result};
use candle_core::Device;
use serde::Deserialize;

/// Device preference, from the service configuration or the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum DeviceChoice {
    /// The first CUDA GPU, or the CPU with a warning when no GPU is usable.
    #[default]
    Auto,
    /// The first CUDA GPU; fail when it is not usable.
    Cuda,
    /// The CPU only.
    Cpu,
}

/// The device to run on, and why the GPU is not used when `Auto` fell back to the CPU.
pub struct Selected {
    pub device: Device,
    pub fallback: Option<String>,
}

const NO_GPU: &str = "no usable CUDA GPU (build with --features cuda and check the NVIDIA driver)";

pub fn select(choice: DeviceChoice) -> Result<Selected> {
    match choice {
        DeviceChoice::Cpu => Ok(Selected { device: Device::Cpu, fallback: None }),
        DeviceChoice::Cuda => Ok(Selected { device: Device::new_cuda(0).context(NO_GPU)?, fallback: None }),
        DeviceChoice::Auto => Ok(match Device::new_cuda(0) {
            Ok(device) => Selected { device, fallback: None },
            Err(e) => Selected { device: Device::Cpu, fallback: Some(format!("{NO_GPU}: {e}")) },
        }),
    }
}

#[cfg(test)]
#[path = "../../../test/unit/supspect/device.rs"]
mod tests;
