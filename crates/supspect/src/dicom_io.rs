//! Read a single-file multi-frame DICOM series and write the enhanced copy.
//! Mirrors `load_dicom_volume` and `save_as_multiframe_dicom` in `infer_SPECT.py`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use dicom_core::{DataElement, PrimitiveValue, VR};
use dicom_dictionary_std::{tags, uids};
use dicom_object::{DefaultDicomObject, open_file};
use dicom_pixeldata::{ConvertOptions, ModalityLutOption, PixelDecoder};
use native_core::OutputConfig;

/// Frames x rows x cols voxels in physical units (after rescale), row-major.
pub struct Volume {
    pub frames: usize,
    pub rows: usize,
    pub cols: usize,
    pub data: Vec<f32>,
}

/// The single DICOM file in `dir`, ignoring hidden files.
pub fn find_series_file(dir: &Path) -> Result<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        let hidden = entry.file_name().to_string_lossy().starts_with('.');
        if entry.file_type()?.is_file() && !hidden {
            files.push(entry.path());
        }
    }
    match files.len() {
        0 => bail!("no files found in {}", dir.display()),
        1 => Ok(files.remove(0)),
        n => {
            bail!("{} contains {n} files; only a single multi-frame DICOM file per series is supported", dir.display())
        }
    }
}

fn rescale(obj: &DefaultDicomObject) -> Result<Option<(f64, f64)>> {
    let slope = obj.element_opt(tags::RESCALE_SLOPE)?;
    let intercept = obj.element_opt(tags::RESCALE_INTERCEPT)?;
    Ok(match (slope, intercept) {
        (Some(s), Some(i)) => Some((s.to_float64()?, i.to_float64()?)),
        _ => None,
    })
}

pub fn load_volume(file: &Path) -> Result<Volume> {
    let obj = open_file(file).with_context(|| format!("opening {}", file.display()))?;
    let rows = obj.element(tags::ROWS)?.to_int::<usize>()?;
    let cols = obj.element(tags::COLUMNS)?.to_int::<usize>()?;
    let decoded = obj.decode_pixel_data().context("decoding pixel data")?;
    let frames = decoded.number_of_frames() as usize;
    let raw_opts = ConvertOptions::new().with_modality_lut(ModalityLutOption::None);
    let mut data: Vec<f32> = decoded.to_vec_with_options(&raw_opts)?;
    ensure!(data.len() == frames * rows * cols, "unexpected pixel count (multi-sample images are not supported)");

    if let Some((slope, intercept)) = rescale(&obj)? {
        data.iter_mut().for_each(|v| *v = (*v as f64 * slope + intercept) as f32);
    }
    Ok(Volume { frames, rows, cols, data })
}

fn put_str(obj: &mut DefaultDicomObject, tag: dicom_core::Tag, vr: VR, value: impl Into<String>) {
    obj.put(DataElement::new(tag, vr, PrimitiveValue::from(value.into())));
}

/// Write `values` (physical units) as a new series using `template` for all other attributes.
/// UIDs and Image Type follow `output`, with `salt` naming what produced the values.
/// The output file keeps the template's file name inside `output_dir`.
pub fn save_like_template(
    values: &[f64],
    template: &Path,
    output_dir: &Path,
    series_description: &str,
    output: &OutputConfig,
    salt: &str,
) -> Result<PathBuf> {
    let mut obj = open_file(template).with_context(|| format!("opening {}", template.display()))?;
    let frames = obj.element_opt(tags::NUMBER_OF_FRAMES)?.map(|e| e.to_int::<usize>()).transpose()?.unwrap_or(1);
    let rows = obj.element(tags::ROWS)?.to_int::<usize>()?;
    let cols = obj.element(tags::COLUMNS)?.to_int::<usize>()?;
    ensure!(values.len() == frames * rows * cols, "prediction size does not match template {frames}x{rows}x{cols}");
    ensure!(obj.element(tags::BITS_ALLOCATED)?.to_int::<u16>()? == 16, "only 16-bit pixel data is supported");
    let signed = obj.element(tags::PIXEL_REPRESENTATION)?.to_int::<u16>()? == 1;

    // Physical value = stored * slope + intercept.
    let (slope, intercept) = rescale(&obj)?.unwrap_or((1.0, 0.0));
    let (lo, hi) = if signed { (i16::MIN as f64, i16::MAX as f64) } else { (0.0, u16::MAX as f64) };
    let stored: Vec<f64> = values.iter().map(|v| ((v - intercept) / slope).round_ties_even().clamp(lo, hi)).collect();
    let min = stored.iter().copied().fold(f64::INFINITY, f64::min);
    let max = stored.iter().copied().fold(f64::NEG_INFINITY, f64::max);

    let words: Vec<u16> = stored.iter().map(|&v| if signed { v as i16 as u16 } else { v as u16 }).collect();
    obj.put(DataElement::new(tags::PIXEL_DATA, VR::OW, PrimitiveValue::U16(words.into())));

    let uid = |tag| -> Result<String> { Ok(obj.element(tag)?.to_str()?.trim_end_matches(['\0', ' ']).to_string()) };
    let series_uid = output.uid_for(&uid(tags::SERIES_INSTANCE_UID)?, salt);
    let sop_uid = output.uid_for(&uid(tags::SOP_INSTANCE_UID)?, salt);
    if !output.image_type.is_empty() {
        let input: Vec<String> = match obj.element_opt(tags::IMAGE_TYPE)? {
            Some(e) => e.to_multi_str()?.iter().map(|s| s.trim().to_string()).collect(),
            None => Vec::new(),
        };
        let values: Vec<String> = output.image_type_for(&input);
        obj.put(DataElement::new(tags::IMAGE_TYPE, VR::CS, PrimitiveValue::Strs(values.into_iter().collect())));
    }
    let now = chrono::Local::now();
    put_str(&mut obj, tags::SERIES_DESCRIPTION, VR::LO, series_description);
    put_str(&mut obj, tags::SERIES_INSTANCE_UID, VR::UI, series_uid);
    put_str(&mut obj, tags::SOP_INSTANCE_UID, VR::UI, sop_uid.clone());
    put_str(&mut obj, tags::CONTENT_DATE, VR::DA, now.format("%Y%m%d").to_string());
    put_str(&mut obj, tags::CONTENT_TIME, VR::TM, now.format("%H%M%S%.6f").to_string());
    put_str(&mut obj, tags::WINDOW_WIDTH, VR::DS, format!("{}", max.trunc()));
    put_str(&mut obj, tags::WINDOW_CENTER, VR::DS, format!("{}", (max / 2.0).trunc()));
    let (pix_vr, min_v, max_v) = if signed {
        (VR::SS, PrimitiveValue::from(min as i16), PrimitiveValue::from(max as i16))
    } else {
        (VR::US, PrimitiveValue::from(min as u16), PrimitiveValue::from(max as u16))
    };
    obj.put(DataElement::new(tags::SMALLEST_IMAGE_PIXEL_VALUE, pix_vr, min_v));
    obj.put(DataElement::new(tags::LARGEST_IMAGE_PIXEL_VALUE, pix_vr, max_v));
    if let Some(n) = obj.element_opt(tags::SERIES_NUMBER)?.and_then(|e| e.to_int::<i32>().ok()) {
        put_str(&mut obj, tags::SERIES_NUMBER, VR::IS, (n + 1000).to_string());
    }

    obj.update_meta(|meta| {
        meta.transfer_syntax = uids::EXPLICIT_VR_LITTLE_ENDIAN.to_string();
        meta.media_storage_sop_instance_uid = sop_uid;
    });

    std::fs::create_dir_all(output_dir)?;
    let out = output_dir.join(template.file_name().context("template has no file name")?);
    if out.exists() && std::fs::canonicalize(&out)? == std::fs::canonicalize(template)? {
        bail!("refusing to overwrite the input file {}", template.display());
    }
    obj.write_to_file(&out).with_context(|| format!("writing {}", out.display()))?;
    Ok(out)
}

#[cfg(test)]
#[path = "../../../test/unit/supspect/dicom_io.rs"]
mod tests;
