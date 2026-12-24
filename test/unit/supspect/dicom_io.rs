use super::*;
use dicom_object::{FileMetaTableBuilder, InMemDicomObject};

const SERIES: &str = "1.3.12.2.1107.5.6.12.101008.30000026032608552829600001368";
const SOP: &str = "1.3.12.2.1107.5.6.12.101008.30000026032608552829600001369";

/// A 2-frame 16x16 NM template with a four-value Image Type, as SPECT reconstructions have.
fn template(dir: &Path) -> PathBuf {
    let mut obj = InMemDicomObject::new_empty();
    let s = |v: &str| PrimitiveValue::from(v);
    let us = |v: u16| PrimitiveValue::from(v);
    obj.put(DataElement::new(tags::SOP_CLASS_UID, VR::UI, s(uids::NUCLEAR_MEDICINE_IMAGE_STORAGE)));
    obj.put(DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, s(SOP)));
    obj.put(DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, s(SERIES)));
    let image_type = ["ORIGINAL", "PRIMARY", "RECON TOMO", "EMISSION"].map(String::from);
    obj.put(DataElement::new(tags::IMAGE_TYPE, VR::CS, PrimitiveValue::Strs(image_type.into_iter().collect())));
    obj.put(DataElement::new(tags::NUMBER_OF_FRAMES, VR::IS, s("2")));
    obj.put(DataElement::new(tags::ROWS, VR::US, us(16)));
    obj.put(DataElement::new(tags::COLUMNS, VR::US, us(16)));
    obj.put(DataElement::new(tags::BITS_ALLOCATED, VR::US, us(16)));
    obj.put(DataElement::new(tags::PIXEL_REPRESENTATION, VR::US, us(0)));
    obj.put(DataElement::new(tags::PIXEL_DATA, VR::OW, PrimitiveValue::U16(vec![0u16; 512].into())));
    let meta = FileMetaTableBuilder::new()
        .media_storage_sop_class_uid(uids::NUCLEAR_MEDICINE_IMAGE_STORAGE)
        .media_storage_sop_instance_uid(SOP)
        .transfer_syntax(uids::EXPLICIT_VR_LITTLE_ENDIAN)
        .build()
        .unwrap();
    let path = dir.join("in.dcm");
    obj.with_exact_meta(meta).write_to_file(&path).unwrap();
    path
}

fn written(dir: &Path, output: &OutputConfig, salt: &str) -> (String, String, Vec<String>) {
    let t = template(dir);
    let out = save_like_template(&[1.0; 512], &t, &dir.join(salt), "X_subtle_mix03", output, salt).unwrap();
    let obj = open_file(out).unwrap();
    let str_of = |tag| obj.element(tag).unwrap().to_str().unwrap().trim_end_matches('\0').to_string();
    let image_type = obj.element(tags::IMAGE_TYPE).unwrap().to_multi_str().unwrap().to_vec();
    assert_eq!(obj.meta().media_storage_sop_instance_uid().trim_end_matches('\0'), str_of(tags::SOP_INSTANCE_UID));
    (str_of(tags::SERIES_INSTANCE_UID), str_of(tags::SOP_INSTANCE_UID), image_type)
}

#[test]
fn default_output_keeps_input_root_and_image_type_and_repeats_uids() {
    let dir = tempfile::tempdir().unwrap();
    let (series, sop, image_type) = written(dir.path(), &OutputConfig::default(), "a");
    assert!(series.starts_with("1.3.12.2.1107.5.6.12.101008.") && series != SERIES, "{series}");
    assert!(sop.starts_with("1.3.12.2.1107.5.6.12.101008.") && sop != series, "{sop}");
    assert_eq!(image_type, ["ORIGINAL", "PRIMARY", "RECON TOMO", "EMISSION"]);
    let (again, sop_again, _) = written(dir.path(), &OutputConfig::default(), "a");
    assert_eq!((again, sop_again), (series, sop), "running the job again gives the same UIDs");
}

#[test]
fn configured_output_sets_root_and_derived_image_type() {
    let dir = tempfile::tempdir().unwrap();
    let output = OutputConfig {
        uid_root: "1.2.826.0.1.3680043.10.999".into(),
        image_type: vec!["DERIVED".into(), "SECONDARY".into()],
    };
    let (series, sop, image_type) = written(dir.path(), &output, "b");
    assert!(series.starts_with("1.2.826.0.1.3680043.10.999.") && sop.starts_with("1.2.826.0.1.3680043.10.999."));
    assert_eq!(image_type, ["DERIVED", "SECONDARY", "RECON TOMO", "EMISSION"]);
}
