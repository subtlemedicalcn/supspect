use super::*;
use dicom_core::{DataElement, PrimitiveValue, VR};
use dicom_object::{FileMetaTableBuilder, InMemDicomObject};
use native_core::Instance;

fn nm_file(dir: &Path, name: &str, frames: &str, rows: u16, description: &str) -> PathBuf {
    let mut obj = InMemDicomObject::new_empty();
    let s = |v: &str| PrimitiveValue::from(v);
    obj.put(DataElement::new(tags::SOP_CLASS_UID, VR::UI, s(uids::NUCLEAR_MEDICINE_IMAGE_STORAGE)));
    obj.put(DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, s("1.2.3.4")));
    obj.put(DataElement::new(tags::MODALITY, VR::CS, s("NM")));
    obj.put(DataElement::new(tags::SERIES_DESCRIPTION, VR::LO, s(description)));
    obj.put(DataElement::new(tags::NUMBER_OF_FRAMES, VR::IS, s(frames)));
    obj.put(DataElement::new(tags::ROWS, VR::US, PrimitiveValue::from(rows)));
    obj.put(DataElement::new(tags::COLUMNS, VR::US, PrimitiveValue::from(rows)));
    obj.put(DataElement::new(tags::BITS_ALLOCATED, VR::US, PrimitiveValue::from(16u16)));
    let meta = FileMetaTableBuilder::new()
        .media_storage_sop_class_uid(uids::NUCLEAR_MEDICINE_IMAGE_STORAGE)
        .media_storage_sop_instance_uid("1.2.3.4")
        .transfer_syntax(uids::EXPLICIT_VR_LITTLE_ENDIAN)
        .build()
        .unwrap();
    let path = dir.join(name);
    obj.with_exact_meta(meta).write_to_file(&path).unwrap();
    path
}

fn series(modality: &str, paths: &[PathBuf]) -> Series {
    Series {
        study_instance_uid: "1.2".into(),
        series_instance_uid: "1.2.3".into(),
        modality: modality.into(),
        instances: paths
            .iter()
            .map(|p| Instance {
                sop_instance_uid: "1.2.3.4".into(),
                sop_class_uid: uids::NUCLEAR_MEDICINE_IMAGE_STORAGE.into(),
                path: p.clone(),
            })
            .collect(),
    }
}

#[test]
fn accepts_a_multiframe_nm_volume() {
    let d = tempfile::tempdir().unwrap();
    let f = nm_file(d.path(), "a.dcm", "60", 128, "Perfusion Tomo");
    assert!(check(&series("NM", &[f])).is_ok());
}

#[test]
fn declines_what_the_model_was_not_validated_on() {
    let d = tempfile::tempdir().unwrap();
    let ok = nm_file(d.path(), "a.dcm", "60", 128, "Perfusion Tomo");
    let cases = [
        (series("CT", std::slice::from_ref(&ok)), "modality"),
        (series("NM", &[ok.clone(), ok.clone()]), "instances"),
        (series("NM", &[nm_file(d.path(), "b.dcm", "1", 128, "x")]), "single frame"),
        (series("NM", &[nm_file(d.path(), "c.dcm", "60", 100, "x")]), "divisible"),
        (series("NM", &[nm_file(d.path(), "e.dcm", "60", 128, "Tomo_subtle_mix03")]), "already enhanced"),
    ];
    for (s, want) in cases {
        let err = format!("{:#}", check(&s).unwrap_err());
        assert!(err.contains(want), "expected {want:?} in {err:?}");
    }
}

#[test]
fn output_salt_names_the_version_settings_and_model() {
    let dir = tempfile::tempdir().unwrap();
    let model = dir.path().join("m.pth");
    std::fs::write(&model, b"weights").unwrap();
    let salt = output_salt(DoseFraction::Half, 0.3, &model).unwrap();
    assert!(salt.contains(env!("CARGO_PKG_VERSION")), "{salt}");
    assert_ne!(salt, output_salt(DoseFraction::Half, 0.4, &model).unwrap());
    std::fs::write(&model, b"other weights").unwrap();
    assert_ne!(salt, output_salt(DoseFraction::Half, 0.3, &model).unwrap());
}

#[test]
fn supspect_runs_on_the_cpu_unless_configured() {
    let c: SupSpectConfig = toml::from_str("model = \"m.pth\"\ndose = \"1/2\"").unwrap();
    assert_eq!(c.device, DeviceChoice::Cpu);
    let c: SupSpectConfig = toml::from_str("model = \"m.pth\"\ndose = \"1/2\"\ndevice = \"auto\"").unwrap();
    assert_eq!(c.device, DeviceChoice::Auto);
}
