//! SupSPECT as a Native Core product.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use candle_core::{DType, Device, Module, Tensor};
use candle_nn::VarBuilder;
use dicom_dictionary_std::{tags, uids};
use dicom_object::OpenFileOptions;
use native_core::{Decision, Product, Series};
use serde::Deserialize;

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
    /// "auto" (the GPU, or the CPU when no GPU is usable), "cuda" or "cpu".
    #[serde(default)]
    pub device: DeviceChoice,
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
    device: Device,
    dose: DoseFraction,
    mix: f64,
    batch_size: usize,
}

impl SupSpect {
    /// Load the model onto the configured device; see [`DeviceChoice`].
    pub fn new(config: &SupSpectConfig) -> Result<Self> {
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
        let (model, device) = match load(&config.model, &selected.device) {
            Ok(model) => (model, selected.device),
            // A GPU that opens but cannot hold the model counts as unusable too.
            Err(e) if config.device == DeviceChoice::Auto && selected.device.is_cuda() => {
                tracing::warn!("cannot run the model on the GPU ({e:#}); SupSPECT runs on the CPU, many times slower");
                (load(&config.model, &Device::Cpu)?, Device::Cpu)
            }
            Err(e) => return Err(e),
        };
        Ok(Self { model, device, dose, mix: config.mix, batch_size: config.batch_size })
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
        let out = save_like_template(&enhanced, input, out_dir, &description)?;
        Ok(vec![out])
    }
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
