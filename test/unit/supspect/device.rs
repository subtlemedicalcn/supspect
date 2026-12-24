use super::*;

#[test]
fn choice_parses_from_config() {
    #[derive(Deserialize)]
    struct T {
        #[serde(default)]
        device: DeviceChoice,
    }
    let parse = |s: &str| toml::from_str::<T>(s).map(|t| t.device);
    assert_eq!(parse("").unwrap(), DeviceChoice::Auto, "auto is the default");
    assert_eq!(parse(r#"device = "cuda""#).unwrap(), DeviceChoice::Cuda);
    assert_eq!(parse(r#"device = "cpu""#).unwrap(), DeviceChoice::Cpu);
    assert!(parse(r#"device = "gpu""#).is_err());
}

#[test]
fn cpu_is_never_a_fallback() {
    let s = select(DeviceChoice::Cpu).unwrap();
    assert!(s.device.is_cpu() && s.fallback.is_none());
}

// Without the cuda feature no GPU is usable, which is how the fallback is tested on any machine.
#[cfg(not(feature = "cuda"))]
#[test]
fn auto_falls_back_to_cpu_and_says_why() {
    let s = select(DeviceChoice::Auto).unwrap();
    assert!(s.device.is_cpu());
    assert!(s.fallback.unwrap().contains("no usable CUDA GPU"));
}

#[cfg(not(feature = "cuda"))]
#[test]
fn cuda_fails_without_a_gpu() {
    let err = select(DeviceChoice::Cuda).err().expect("no GPU in a CPU-only build");
    assert!(format!("{err:#}").contains("no usable CUDA GPU"));
}
