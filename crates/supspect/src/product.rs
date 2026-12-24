//! SupSPECT as a Native Core product.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use candle_core::{DType, Device, Module, Tensor};
use candle_nn::VarBuilder;
use dicom_dictionary_std::{tags, uids};
use dicom_object::OpenFileOptions;
use native_core::{Decision, OutputConfig, Product, Series};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::device::{self, DeviceChoice};
use crate::dicom_io::{load_volume, save_like_template};
use crate::model::{DEPTH, UNet2D};
use crate::pipeline::{DoseFraction, enhance};

/// `[products.supspect]` in the service configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupSpectConfig {
    /// PyTorch state_dict of the UNet2D model.
    pub model: PathBuf,
    /// Dose fraction of the acquisitions this site sends: "1/2", "1/4" or "1/8".
    pub dose: String,
    #[serde(default = "default_mix")]
    pub mix: f64,
    #[serde(default = "default_batch")]
    pub batch_size: usize,
    /// "cpu" (default: SupECT Engine appliances have no GPU), "auto" (the GPU, or the CPU when no GPU is
    /// usable) or "cuda".
    #[serde(default = "default_device")]
    pub device: DeviceChoice,
}

fn default_device() -> DeviceChoice {
    DeviceChoice::Cpu
}

fn default_mix() -> f64 {
    0.3
}
fn default_batch() -> usize {
    16
}

/// Marks series this product wrote, so a series routed back to the node is never enhanced twice.
const OUTPUT_MARK: &str = "_subtle_mix";

pub struct SupSpect {
    model: UNet2D,
    output: OutputConfig,
    salt: String,
    fallback: Option<String>,
    device: Device,
    dose: DoseFraction,
    mix: f64,
    batch_size: usize,
}

impl SupSpect {
    /// Load the model onto the configured device; see [`DeviceChoice`].
    pub fn new(config: &SupSpectConfig, output: &OutputConfig) -> Result<Self> {
        anyhow::ensure!((0.0..=1.0).contains(&config.mix), "supspect.mix must be in [0, 1]");
        let dose = match config.dose.as_str() {
            "1/2" => DoseFraction::Half,
            "1/4" => DoseFraction::Quarter,
            "1/8" => DoseFraction::Eighth,
            other => bail!("supspect.dose must be 1/2, 1/4 or 1/8, not {other:?}"),
        };
        anyhow::ensure!(config.model.is_file(), "supspect.model {} is not a file", config.model.display());
        let selected = device::select(config.device)?;
        if let Some(reason) = &selected.fallback {
            tracing::warn!("{reason}; SupSPECT runs on the CPU, many times slower");
        }
        let mut fallback = selected.fallback.clone();
        let (model, device) = match load(&config.model, &selected.device) {
            Ok(model) => (model, selected.device),
            // A GPU that opens but cannot hold the model counts as unusable too.
            Err(e) if config.device == DeviceChoice::Auto && selected.device.is_cuda() => {
                tracing::warn!("cannot run the model on the GPU ({e:#}); SupSPECT runs on the CPU, many times slower");
                fallback = Some(format!("cannot run the model on the GPU: {e:#}"));
                (load(&config.model, &Device::Cpu)?, Device::Cpu)
            }
            Err(e) => return Err(e),
        };
        let salt = output_salt(dose, config.mix, &config.model)?;
        Ok(Self {
            model,
            output: output.clone(),
            salt,
            fallback,
            device,
            dose,
            mix: config.mix,
            batch_size: config.batch_size,
        })
    }

    /// Where inference runs, after any fallback to the CPU.
    pub fn device(&self) -> &Device {
        &self.device
    }

    /// Why inference runs on the CPU, when the device was `auto` and the GPU was not usable.
    pub fn fallback(&self) -> Option<&str> {
        self.fallback.as_deref()
    }

    /// Enhance a synthetic volume, as a canary of the model and device; returns the time it took.
    pub fn canary(&self, frames: usize) -> Result<std::time::Duration> {
        let (rows, cols) = (128, 128);
        let data: Vec<f32> = (0..frames * rows * cols)
            .map(|i| {
                let (y, x) = ((i / cols) % rows, i % cols);
                let r2 = (y as f32 - 64.0).powi(2) + (x as f32 - 64.0).powi(2);
                if r2 < 40.0 * 40.0 { 100.0 + (i % 7) as f32 } else { 0.0 }
            })
            .collect();
        let volume = crate::dicom_io::Volume { frames, rows, cols, data };
        let started = std::time::Instant::now();
        let out = enhance(&self.model, &volume, self.dose, self.mix, &self.device, self.batch_size)?;
        let elapsed = started.elapsed();
        anyhow::ensure!(out.len() == frames * rows * cols, "canary output has the wrong size");
        anyhow::ensure!(out.iter().all(|v| v.is_finite()), "canary output is not finite");
        Ok(elapsed)
    }
}

/// Load the model and warm it up, so the first patient job does not pay for kernel setup.
fn load(path: &Path, device: &Device) -> Result<UNet2D> {
    let vb = VarBuilder::from_pth(path, DType::F32, device).with_context(|| format!("loading {}", path.display()))?;
    let model = UNet2D::new(vb).context("model weights do not match UNet2D")?;
    let started = std::time::Instant::now();
    let side = 1 << (DEPTH + 3);
    let warm = Tensor::zeros((1, 1, side, side), DType::F32, device)?;
    model.forward(&warm)?.flatten_all()?.to_vec1::<f32>()?;
    tracing::info!(device = ?device, "SupSPECT model loaded and warmed up in {:.2?}", started.elapsed());
    Ok(model)
}

impl Product for SupSpect {
    fn name(&self) -> &str {
        "supspect"
    }

    fn decide(&self, series: &Series) -> Decision {
        match check(series) {
            Ok(()) => Decision::Accept,
            Err(e) => Decision::Decline(format!("{e:#}")),
        }
    }

    fn process(&mut self, series: &Series, out_dir: &Path) -> Result<Vec<PathBuf>> {
        let input = &series.instances[0].path;
        let volume = load_volume(input)?;
        let enhanced = enhance(&self.model, &volume, self.dose, self.mix, &self.device, self.batch_size)?;
        let header = OpenFileOptions::new().read_until(tags::PIXEL_DATA).open_file(input)?;
        let original = header
            .element_opt(tags::SERIES_DESCRIPTION)?
            .map(|e| e.to_str().map(|s| s.trim().to_string()))
            .transpose()?
            .unwrap_or_else(|| "SPECT".into());
        let description = format!("{original}{OUTPUT_MARK}{:02}", (self.mix * 10.0).round() as u32);
        let out = save_like_template(&enhanced, input, out_dir, &description, &self.output, &self.salt)?;
        Ok(vec![out])
    }
}

/// Names everything that changes SupSPECT's output, so output UIDs change exactly when the output can.
pub fn output_salt(dose: DoseFraction, mix: f64, model: &Path) -> Result<String> {
    let bytes = std::fs::read(model).with_context(|| format!("reading {}", model.display()))?;
    let version = env!("CARGO_PKG_VERSION");
    Ok(format!("supspect|{version}|{dose:?}|{mix}|{:x}", Sha256::digest(&bytes)))
}

/// Fail-safe gate: accept only what the model was validated on.
fn check(series: &Series) -> Result<()> {
    if series.modality != "NM" {
        bail!("modality is {}, not NM", series.modality);
    }
    if series.instances.len() != 1 {
        bail!("{} instances; a SPECT reconstruction must be one multi-frame instance", series.instances.len());
    }
    let inst = &series.instances[0];
    if inst.sop_class_uid != uids::NUCLEAR_MEDICINE_IMAGE_STORAGE {
        bail!("SOP class {} is not NM Image Storage", inst.sop_class_uid);
    }
    let obj = OpenFileOptions::new().read_until(tags::PIXEL_DATA).open_file(&inst.path)?;
    let int = |tag| -> Result<usize> { Ok(obj.element(tag)?.to_int::<usize>()?) };
    let frames = obj.element_opt(tags::NUMBER_OF_FRAMES)?.map(|e| e.to_int::<usize>()).transpose()?.unwrap_or(1);
    let (rows, cols) = (int(tags::ROWS)?, int(tags::COLUMNS)?);
    if frames < 2 {
        bail!("single frame; not a volume");
    }
    let m = 1 << DEPTH;
    if rows % m != 0 || cols % m != 0 {
        bail!("image size {rows}x{cols} is not divisible by {m}");
    }
    if int(tags::BITS_ALLOCATED)? != 16 {
        bail!("only 16-bit pixel data is supported");
    }
    if let Some(desc) = obj.element_opt(tags::SERIES_DESCRIPTION)?
        && desc.to_str()?.contains(OUTPUT_MARK)
    {
        bail!("already enhanced by SupSPECT");
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../../test/unit/supspect/product.rs"]
mod tests;
