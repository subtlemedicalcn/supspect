//! End to end over real DICOM networking: DCMTK `storescu` plays the scanner and DCMTK `storescp` plays PACS.
//! Skipped when DCMTK is not installed.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::Result;
use dicom_core::{DataElement, PrimitiveValue, VR};
use dicom_dictionary_std::{tags, uids};
use dicom_object::{FileMetaTableBuilder, InMemDicomObject, open_file};
use native_core::{Config, Decision, Product, Series, Service};

fn have_dcmtk() -> bool {
    Command::new("storescu").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// A small synthetic multi-frame instance; no patient data.
fn write_instance(path: &Path, modality: &str, sop_class: &str, series_uid: &str, sop_uid: &str) {
    let mut obj = InMemDicomObject::new_empty();
    let s = |v: &str| PrimitiveValue::from(v);
    obj.put(DataElement::new(tags::SOP_CLASS_UID, VR::UI, s(sop_class)));
    obj.put(DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, s(sop_uid)));
    obj.put(DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, s("1.2.826.0.1.3680043.10.1")));
    obj.put(DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, s(series_uid)));
    obj.put(DataElement::new(tags::MODALITY, VR::CS, s(modality)));
    obj.put(DataElement::new(tags::PATIENT_NAME, VR::PN, s("TEST^SYNTHETIC")));
    obj.put(DataElement::new(tags::PATIENT_ID, VR::LO, s("TEST0001")));
    obj.put(DataElement::new(tags::SAMPLES_PER_PIXEL, VR::US, PrimitiveValue::from(1u16)));
    obj.put(DataElement::new(tags::PHOTOMETRIC_INTERPRETATION, VR::CS, s("MONOCHROME2")));
    obj.put(DataElement::new(tags::NUMBER_OF_FRAMES, VR::IS, s("2")));
    obj.put(DataElement::new(tags::ROWS, VR::US, PrimitiveValue::from(16u16)));
    obj.put(DataElement::new(tags::COLUMNS, VR::US, PrimitiveValue::from(16u16)));
    obj.put(DataElement::new(tags::BITS_ALLOCATED, VR::US, PrimitiveValue::from(16u16)));
    obj.put(DataElement::new(tags::BITS_STORED, VR::US, PrimitiveValue::from(16u16)));
    obj.put(DataElement::new(tags::HIGH_BIT, VR::US, PrimitiveValue::from(15u16)));
    obj.put(DataElement::new(tags::PIXEL_REPRESENTATION, VR::US, PrimitiveValue::from(0u16)));
    let pixels: Vec<u16> = (0..2 * 16 * 16).map(|i| (i % 50) as u16).collect();
    obj.put(DataElement::new(tags::PIXEL_DATA, VR::OW, PrimitiveValue::U16(pixels.into())));
    let meta = FileMetaTableBuilder::new()
        .media_storage_sop_class_uid(sop_class)
        .media_storage_sop_instance_uid(sop_uid)
        .transfer_syntax(uids::EXPLICIT_VR_LITTLE_ENDIAN)
        .build()
        .unwrap();
    obj.with_exact_meta(meta).write_to_file(path).unwrap();
}

/// Accepts NM only and writes each instance back with new UIDs, like a real product.
struct CopyProduct;

impl Product for CopyProduct {
    fn name(&self) -> &str {
        "copy"
    }
    fn decide(&self, series: &Series) -> Decision {
        if series.modality == "NM" {
            Decision::Accept
        } else {
            Decision::Decline(format!("modality {}", series.modality))
        }
    }
    fn process(&mut self, series: &Series, out_dir: &Path) -> Result<Vec<PathBuf>> {
        let new_series = format!("{}.9", series.series_instance_uid);
        let mut out = Vec::new();
        for (i, inst) in series.instances.iter().enumerate() {
            let mut obj = open_file(&inst.path)?;
            let sop = format!("{new_series}.{}", i + 1);
            obj.put(DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, PrimitiveValue::from(new_series.as_str())));
            obj.put(DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, PrimitiveValue::from(sop.as_str())));
            obj.update_meta(|m| m.media_storage_sop_instance_uid = sop.clone());
            let p = out_dir.join(format!("{sop}.dcm"));
            obj.write_to_file(&p)?;
            out.push(p);
        }
        Ok(out)
    }
}

struct Pacs(Child);
impl Drop for Pacs {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}
fn start_pacs(port: u16, dir: &Path) -> Pacs {
    std::fs::create_dir_all(dir).unwrap();
    let child = Command::new("storescp")
        .args(["-aet", "PACS", "-od"])
        .arg(dir)
        .arg(port.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    Pacs(child)
}

fn config(data: &Path, port: u16, pacs_port: u16) -> Config {
    Config::parse(&format!(
        r#"
        [node]
        ae_title = "SUBTLE"
        bind = "127.0.0.1"
        port = {port}
        data_dir = "{}"
        series_quiet_seconds = 1
        [retry]
        initial_backoff_seconds = 1
        max_backoff_seconds = 2
        [[destinations]]
        name = "pacs"
        ae_title = "PACS"
        host = "127.0.0.1"
        port = {pacs_port}
        "#,
        data.display()
    ))
    .unwrap()
}

fn scanner_send(port: u16, file: &Path) {
    let ok = Command::new("storescu")
        .args(["-aet", "SCANNER", "-aec", "SUBTLE", "127.0.0.1", &port.to_string()])
        .arg(file)
        .status()
        .unwrap()
        .success();
    assert!(ok, "storescu failed for {}", file.display());
}

fn wait_for(service: &Service, series: &str, want: &str, timeout: Duration) {
    let start = Instant::now();
    loop {
        let st = service.store.series_status(series).unwrap();
        if st.as_ref().map(|s| s.state.as_str()) == Some(want) {
            return;
        }
        assert!(start.elapsed() < timeout, "series {series}: wanted {want}, have {st:?}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn received(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).map(|r| r.flatten().map(|e| e.path()).collect()).unwrap_or_default()
}

#[test]
fn receive_process_send_and_skip() {
    if !have_dcmtk() {
        eprintln!("skipped: DCMTK not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (port, pacs_port) = (free_port(), free_port());
    let _pacs = start_pacs(pacs_port, &tmp.path().join("pacs"));
    let service = Service::start(
        config(&tmp.path().join("data"), port, pacs_port),
        Box::new(|| Ok(vec![Box::new(CopyProduct) as Box<dyn Product>])),
    )
    .unwrap();

    let echo = Command::new("echoscu").args(["-aec", "SUBTLE", "127.0.0.1", &port.to_string()]).status().unwrap();
    assert!(echo.success(), "C-ECHO failed");

    let nm = tmp.path().join("nm.dcm");
    let ct = tmp.path().join("ct.dcm");
    write_instance(
        &nm,
        "NM",
        uids::NUCLEAR_MEDICINE_IMAGE_STORAGE,
        "1.2.826.0.1.3680043.10.2",
        "1.2.826.0.1.3680043.10.2.1",
    );
    write_instance(&ct, "CT", uids::CT_IMAGE_STORAGE, "1.2.826.0.1.3680043.10.3", "1.2.826.0.1.3680043.10.3.1");
    scanner_send(port, &nm);
    scanner_send(port, &ct);

    wait_for(&service, "1.2.826.0.1.3680043.10.2", "done", Duration::from_secs(30));
    wait_for(&service, "1.2.826.0.1.3680043.10.3", "skipped", Duration::from_secs(30));

    let got = received(&tmp.path().join("pacs"));
    assert_eq!(got.len(), 1, "PACS receives only the enhanced NM series: {got:?}");
    let obj = open_file(&got[0]).unwrap();
    assert_eq!(
        obj.element(tags::SERIES_INSTANCE_UID).unwrap().to_str().unwrap().trim_end_matches('\0'),
        "1.2.826.0.1.3680043.10.2.9"
    );
    service.stop();
}

#[test]
fn retries_until_pacs_comes_up() {
    if !have_dcmtk() {
        eprintln!("skipped: DCMTK not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (port, pacs_port) = (free_port(), free_port());
    let service = Service::start(
        config(&tmp.path().join("data"), port, pacs_port),
        Box::new(|| Ok(vec![Box::new(CopyProduct) as Box<dyn Product>])),
    )
    .unwrap();

    let nm = tmp.path().join("nm.dcm");
    write_instance(
        &nm,
        "NM",
        uids::NUCLEAR_MEDICINE_IMAGE_STORAGE,
        "1.2.826.0.1.3680043.10.4",
        "1.2.826.0.1.3680043.10.4.1",
    );
    scanner_send(port, &nm);
    wait_for(&service, "1.2.826.0.1.3680043.10.4", "sending", Duration::from_secs(30));
    std::thread::sleep(Duration::from_secs(2)); // at least one failed attempt while PACS is down

    let _pacs = start_pacs(pacs_port, &tmp.path().join("pacs"));
    wait_for(&service, "1.2.826.0.1.3680043.10.4", "done", Duration::from_secs(30));
    assert_eq!(received(&tmp.path().join("pacs")).len(), 1);
    service.stop();
}

#[test]
fn queue_survives_restart() {
    if !have_dcmtk() {
        eprintln!("skipped: DCMTK not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (port, pacs_port) = (free_port(), free_port());
    let data = tmp.path().join("data");

    // PACS is down, so the output stays queued when the service stops.
    let service = Service::start(
        config(&data, port, pacs_port),
        Box::new(|| Ok(vec![Box::new(CopyProduct) as Box<dyn Product>])),
    )
    .unwrap();
    let nm = tmp.path().join("nm.dcm");
    write_instance(
        &nm,
        "NM",
        uids::NUCLEAR_MEDICINE_IMAGE_STORAGE,
        "1.2.826.0.1.3680043.10.5",
        "1.2.826.0.1.3680043.10.5.1",
    );
    scanner_send(port, &nm);
    wait_for(&service, "1.2.826.0.1.3680043.10.5", "sending", Duration::from_secs(30));
    service.stop();

    // Restart with PACS up: the queued output is delivered without resending from the scanner.
    let _pacs = start_pacs(pacs_port, &tmp.path().join("pacs"));
    let service = Service::start(
        config(&data, port, pacs_port),
        Box::new(|| Ok(vec![Box::new(CopyProduct) as Box<dyn Product>])),
    )
    .unwrap();
    wait_for(&service, "1.2.826.0.1.3680043.10.5", "done", Duration::from_secs(30));
    assert_eq!(received(&tmp.path().join("pacs")).len(), 1);
    service.stop();
}

#[test]
fn echo_reaches_pacs_and_the_service_and_reports_a_dead_port() {
    if !have_dcmtk() {
        eprintln!("skipped: DCMTK not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (port, pacs_port) = (free_port(), free_port());
    let _pacs = start_pacs(pacs_port, &tmp.path().join("pacs"));
    let config = config(&tmp.path().join("data"), port, pacs_port);
    let service = Service::start(config.clone(), Box::new(|| Ok(vec![]))).unwrap();

    native_core::scu::echo("SUBTLE", &config.destinations[0]).expect("C-ECHO to PACS");
    let me = native_core::config::Destination {
        name: "self".into(),
        ae_title: "SUBTLE".into(),
        host: "127.0.0.1".into(),
        port,
    };
    native_core::scu::echo("CHECK", &me).expect("C-ECHO to the service");
    let dead = native_core::config::Destination { port: free_port(), ..me };
    assert!(native_core::scu::echo("CHECK", &dead).is_err());
    service.stop();
}
