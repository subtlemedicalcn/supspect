use std::path::PathBuf;

use anyhow::{Context, Result};
use candle_core::DType;
use candle_nn::VarBuilder;
use clap::Parser;

use native_core::OutputConfig;
use supspect::device::{DeviceChoice, select};
use supspect::dicom_io::{find_series_file, load_volume, save_like_template};
use supspect::model::UNet2D;
use supspect::pipeline::{DoseFraction, enhance};
use supspect::product::output_salt;

/// Enhance a low-dose SPECT series with the U-Net model and write it as a new DICOM series.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// PyTorch state_dict of the UNet2D model (e.g. best_spect.pth).
    #[arg(long)]
    model: PathBuf,

    /// Directory holding the low-dose series as one multi-frame DICOM file.
    #[arg(long)]
    input: PathBuf,

    /// Dose fraction of the input acquisition.
    #[arg(long)]
    dose: DoseFraction,

    /// Weight of the original image in the output: pred * (1 - mix) + input * mix.
    #[arg(long, default_value_t = 0.3)]
    mix: f64,

    /// Output series description [default: <input dir name>_subtle_mixNN].
    #[arg(long)]
    series_description: Option<String>,

    /// Output directory [default: sibling of the input named after the series description].
    #[arg(long)]
    output: Option<PathBuf>,

    /// Slices per inference batch.
    #[arg(long, default_value_t = 16)]
    batch_size: usize,

    /// Where to run: the GPU, falling back to the CPU when no GPU is usable (auto), the GPU only, or the CPU only.
    #[arg(long, value_enum, default_value_t = DeviceChoice::Auto)]
    device: DeviceChoice,
}

fn main() -> Result<()> {
    let args = Args::parse();
    anyhow::ensure!((0.0..=1.0).contains(&args.mix), "--mix must be in [0, 1]");

    let input_dir = args.input.canonicalize().with_context(|| format!("input {}", args.input.display()))?;
    let input_name = input_dir.file_name().context("input has no directory name")?.to_string_lossy();
    let description = args
        .series_description
        .unwrap_or_else(|| format!("{input_name}_subtle_mix{:02}", (args.mix * 10.0).round() as u32));
    let output_dir = args.output.unwrap_or_else(|| input_dir.with_file_name(&description));

    let selected = select(args.device)?;
    if let Some(reason) = &selected.fallback {
        eprintln!("warning: {reason}; running on the CPU, many times slower");
    }
    let device = selected.device;
    let vb = VarBuilder::from_pth(&args.model, DType::F32, &device)
        .with_context(|| format!("loading {}", args.model.display()))?;
    let model = UNet2D::new(vb).context("model weights do not match UNet2D")?;
    println!("Loaded model weights: {} ({device:?})", args.model.display());

    let file = find_series_file(&input_dir)?;
    let volume = load_volume(&file)?;
    println!("Loaded {}: {}x{}x{}", file.display(), volume.frames, volume.rows, volume.cols);

    let enhanced = enhance(&model, &volume, args.dose, args.mix, &device, args.batch_size)?;
    let salt = output_salt(args.dose, args.mix, &args.model)?;
    let out = save_like_template(&enhanced, &file, &output_dir, &description, &OutputConfig::default(), &salt)?;
    println!("Wrote {}", out.display());
    Ok(())
}
