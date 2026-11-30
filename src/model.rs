//! 2D U-Net matching `UNet2D` in the original `infer_SPECT.py`, so that a PyTorch
//! `state_dict` saved from that class loads here by the same parameter names.

use candle_core::{Module, ModuleT, Result, Tensor};
use candle_nn::{
    BatchNorm, Conv2d, Conv2dConfig, ConvTranspose2d, ConvTranspose2dConfig, VarBuilder,
    batch_norm, conv_transpose2d, conv2d,
};

const LEAKY_SLOPE: f64 = 0.2;
const FEATURES: [usize; 4] = [32, 64, 128, 256];

/// Number of 2x2 max-pool stages; input height and width must be divisible by `2^DEPTH`.
pub const DEPTH: usize = FEATURES.len();

/// Pad by one pixel along `dim` with reflection (PyTorch `padding_mode='reflect'`).
fn reflect_pad1(x: &Tensor, dim: usize) -> Result<Tensor> {
    let n = x.dim(dim)?;
    let first = x.narrow(dim, 1, 1)?;
    let last = x.narrow(dim, n - 2, 1)?;
    Tensor::cat(&[&first, x, &last], dim)
}

/// 3x3 convolution with reflect padding of 1 on both spatial axes.
struct ReflectConv3x3(Conv2d);

impl ReflectConv3x3 {
    fn new(in_c: usize, out_c: usize, vb: VarBuilder) -> Result<Self> {
        Ok(Self(conv2d(in_c, out_c, 3, Conv2dConfig::default(), vb)?))
    }
}

impl Module for ReflectConv3x3 {
    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let x = reflect_pad1(&reflect_pad1(x, 2)?, 3)?;
        self.0.forward(&x)
    }
}

/// (Conv3x3 -> BatchNorm -> LeakyReLU) x 2.
/// PyTorch indices inside `double_conv`: 0 conv, 1 bn, 2 act, 3 conv, 4 bn, 5 act.
struct DoubleConv {
    conv1: ReflectConv3x3,
    bn1: BatchNorm,
    conv2: ReflectConv3x3,
    bn2: BatchNorm,
}

impl DoubleConv {
    fn new(in_c: usize, out_c: usize, vb: VarBuilder) -> Result<Self> {
        let vb = vb.pp("double_conv");
        Ok(Self {
            conv1: ReflectConv3x3::new(in_c, out_c, vb.pp("0"))?,
            bn1: batch_norm(out_c, 1e-5, vb.pp("1"))?,
            conv2: ReflectConv3x3::new(out_c, out_c, vb.pp("3"))?,
            bn2: batch_norm(out_c, 1e-5, vb.pp("4"))?,
        })
    }
}

impl Module for DoubleConv {
    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let x = self.bn1.forward_t(&self.conv1.forward(x)?, false)?;
        let x = candle_nn::ops::leaky_relu(&x, LEAKY_SLOPE)?;
        let x = self.bn2.forward_t(&self.conv2.forward(&x)?, false)?;
        candle_nn::ops::leaky_relu(&x, LEAKY_SLOPE)
    }
}

/// Inference-only U-Net: 1 input channel, 1 sigmoid output channel.
pub struct UNet2D {
    downs: Vec<DoubleConv>,
    bottleneck: DoubleConv,
    up_samples: Vec<ConvTranspose2d>,
    up_convs: Vec<DoubleConv>,
    final_conv: Conv2d,
}

impl UNet2D {
    pub fn new(vb: VarBuilder) -> Result<Self> {
        let mut downs = Vec::with_capacity(DEPTH);
        let mut in_c = 1;
        for (i, &f) in FEATURES.iter().enumerate() {
            downs.push(DoubleConv::new(in_c, f, vb.pp(format!("downs.{i}")))?);
            in_c = f;
        }
        let last = FEATURES[DEPTH - 1];
        let bottleneck = DoubleConv::new(last, last * 2, vb.pp("bottleneck"))?;

        // `ups` alternates ConvTranspose2d (even index) and DoubleConv (odd index).
        let up_cfg = ConvTranspose2dConfig { stride: 2, ..Default::default() };
        let mut up_samples = Vec::with_capacity(DEPTH);
        let mut up_convs = Vec::with_capacity(DEPTH);
        for (j, &f) in FEATURES.iter().rev().enumerate() {
            up_samples.push(conv_transpose2d(f * 2, f, 2, up_cfg, vb.pp(format!("ups.{}", 2 * j)))?);
            up_convs.push(DoubleConv::new(f * 2, f, vb.pp(format!("ups.{}", 2 * j + 1)))?);
        }
        let final_conv = conv2d(FEATURES[0], 1, 1, Conv2dConfig::default(), vb.pp("final_conv.0"))?;
        Ok(Self { downs, bottleneck, up_samples, up_convs, final_conv })
    }
}

impl Module for UNet2D {
    /// `x`: (N, 1, H, W) with H and W divisible by `2^DEPTH`.
    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let mut skips = Vec::with_capacity(DEPTH);
        let mut x = x.clone();
        for down in &self.downs {
            x = down.forward(&x)?;
            skips.push(x.clone());
            x = x.max_pool2d(2)?;
        }
        x = self.bottleneck.forward(&x)?;
        for ((up, conv), skip) in self.up_samples.iter().zip(&self.up_convs).zip(skips.iter().rev()) {
            x = up.forward(&x)?;
            x = conv.forward(&Tensor::cat(&[skip, &x], 1)?)?;
        }
        candle_nn::ops::sigmoid(&self.final_conv.forward(&x)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use candle_core::Device;

    #[test]
    fn reflect_pad_matches_pytorch() -> Result<()> {
        // torch.nn.functional.pad([[1,2,3]], (1,1), mode='reflect') == [[2,1,2,3,2]]
        let x = Tensor::new(&[[1f32, 2., 3.]], &Device::Cpu)?;
        let y = reflect_pad1(&x, 1)?;
        assert_eq!(y.to_vec2::<f32>()?, vec![vec![2., 1., 2., 3., 2.]]);
        Ok(())
    }
}
