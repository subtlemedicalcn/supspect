//! Normalize -> per-slice U-Net inference -> denormalize and blend.
//! Mirrors `caseSPECT` in the original `infer_SPECT.py`.

use anyhow::{Result, ensure};
use candle_core::{Device, Module, Tensor};

use crate::dicom_io::Volume;
use crate::model::{DEPTH, UNet2D};

/// Dose fraction of the low-dose acquisition; the model was trained per fraction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum DoseFraction {
    #[value(name = "1/2")]
    Half,
    #[value(name = "1/4")]
    Quarter,
    #[value(name = "1/8")]
    Eighth,
}

impl DoseFraction {
    /// Count compensation factor applied to the normalization ceiling.
    pub fn factor(self) -> f64 {
        match self {
            Self::Half => 2.0,
            Self::Quarter => 4.0,
            Self::Eighth => 8.0,
        }
    }
}

/// `q`-th percentile with linear interpolation (numpy's default method).
pub fn percentile(values: &[f32], q: f64) -> f64 {
    let mut v: Vec<f32> = values.to_vec();
    v.sort_unstable_by(|a, b| a.total_cmp(b));
    let pos = q / 100.0 * (v.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = (lo + 1).min(v.len() - 1);
    let frac = pos - lo as f64;
    v[lo] as f64 + (v[hi] as f64 - v[lo] as f64) * frac
}

/// Enhance a low-dose volume; returns values in the same physical units as `low`.
///
/// `mix` blends the network output with the input: `out = pred * (1 - mix) + low * mix`.
pub fn enhance(
    model: &UNet2D,
    low: &Volume,
    dose: DoseFraction,
    mix: f64,
    device: &Device,
    batch_size: usize,
) -> Result<Vec<f64>> {
    let m = 1 << DEPTH;
    ensure!(
        low.rows.is_multiple_of(m) && low.cols.is_multiple_of(m),
        "image size {}x{} must be divisible by {m}",
        low.rows,
        low.cols
    );

    let mut max_val = percentile(&low.data, 99.5) * dose.factor();
    if max_val == 0.0 {
        max_val = 1e-5;
    }
    let norm: Vec<f32> = low.data.iter().map(|&v| (v as f64 / max_val).clamp(0.0, 1.0) as f32).collect();
    let input = Tensor::from_vec(norm, (low.frames, 1, low.rows, low.cols), device)?;

    let mut pred = Vec::with_capacity(low.data.len());
    for start in (0..low.frames).step_by(batch_size.max(1)) {
        let len = batch_size.min(low.frames - start);
        let out = model.forward(&input.narrow(0, start, len)?)?;
        pred.extend(out.flatten_all()?.to_vec1::<f32>()?);
    }

    Ok(pred
        .iter()
        .zip(&low.data)
        .map(|(&p, &l)| p as f64 * max_val * (1.0 - mix) + l as f64 * mix)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_matches_numpy() {
        // np.percentile([1,2,3,4,10], 99.5) == 9.88
        assert!((percentile(&[4., 1., 10., 3., 2.], 99.5) - 9.88).abs() < 1e-9);
        assert_eq!(percentile(&[5.], 99.5), 5.0);
    }
}
