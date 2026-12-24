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
