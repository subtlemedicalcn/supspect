//! DICOM sender: C-STORE of produced instances to one destination per association.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use dicom_core::{DataElement, VR, dicom_value};
use dicom_dictionary_std::{tags, uids};
use dicom_encoding::TransferSyntaxIndex;
use dicom_object::open_file;
use dicom_transfer_syntax_registry::TransferSyntaxRegistry;
use dicom_ul::Pdu;
use dicom_ul::association::ClientAssociationOptions;
use dicom_ul::pdu::{PDataValue, PDataValueType, PresentationContextResultReason};

use crate::config::Destination;
use crate::scp::{encode_command, read_command};

/// Native transfer syntaxes the sender can write any uncompressed instance in.
const NATIVE_TS: [&str; 2] = [uids::EXPLICIT_VR_LITTLE_ENDIAN, uids::IMPLICIT_VR_LITTLE_ENDIAN];

struct Prepared {
    path: PathBuf,
    sop_class: String,
    sop_instance: String,
    file_ts: String,
}

/// Send `files` to `dest` in one association; returns one result per file, in order.
///
/// Connection or negotiation failures fail every file.
pub fn send_files(calling_ae: &str, dest: &Destination, files: &[PathBuf]) -> Vec<Result<()>> {
    match send_inner(calling_ae, dest, files) {
        Ok(results) => results,
        Err(e) => {
            let msg = format!("{e:#}");
            files.iter().map(|_| Err(anyhow!("{msg}"))).collect()
        }
    }
}

fn send_inner(calling_ae: &str, dest: &Destination, files: &[PathBuf]) -> Result<Vec<Result<()>>> {
    let prepared: Vec<Result<Prepared>> = files.iter().map(|p| prepare(p)).collect();

    let mut options = ClientAssociationOptions::new()
        .calling_ae_title(calling_ae)
        .called_ae_title(dest.ae_title.as_str())
        .connection_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(120))
        .write_timeout(Duration::from_secs(120));
    let mut classes: Vec<(&str, &str)> = Vec::new();
    for p in prepared.iter().flatten() {
        if !classes.contains(&(p.sop_class.as_str(), p.file_ts.as_str())) {
            classes.push((p.sop_class.as_str(), p.file_ts.as_str()));
        }
    }
    if classes.is_empty() {
        return Ok(prepared.into_iter().map(|p| p.map(|_| ())).collect());
    }
    for (class, file_ts) in &classes {
        let mut ts: Vec<&str> = vec![*file_ts];
        ts.extend(NATIVE_TS.iter().copied().filter(|t| t != file_ts));
        options = options.with_presentation_context(*class, ts);
    }
    let address = format!("{}:{}", dest.host, dest.port);
    let mut scu =
        options.establish(address.as_str()).with_context(|| format!("connecting to {} at {address}", dest.name))?;

    let mut results = Vec::with_capacity(files.len());
    for (message_id, p) in (1u16..).zip(prepared) {
        let r = p.and_then(|p| send_one(&mut scu, &p, message_id));
        results.push(r);
    }
    scu.release().ok();
    Ok(results)
}

fn prepare(path: &Path) -> Result<Prepared> {
    let obj = open_file(path).with_context(|| format!("opening {}", path.display()))?;
    let meta = obj.meta();
    Ok(Prepared {
        path: path.to_path_buf(),
        sop_class: meta.media_storage_sop_class_uid().trim_end_matches('\0').to_string(),
        sop_instance: meta.media_storage_sop_instance_uid().trim_end_matches('\0').to_string(),
        file_ts: meta.transfer_syntax().trim_end_matches('\0').to_string(),
    })
}

fn send_one<S>(scu: &mut dicom_ul::ClientAssociation<S>, p: &Prepared, message_id: u16) -> Result<()>
where
    S: std::io::Read + std::io::Write + dicom_ul::association::CloseSocket,
{
    let pc = scu
        .presentation_contexts()
        .iter()
        .find(|pc| pc.abstract_syntax == p.sop_class && pc.reason == PresentationContextResultReason::Acceptance)
        .ok_or_else(|| anyhow!("destination did not accept SOP class {}", p.sop_class))?
        .clone();
    if pc.transfer_syntax != p.file_ts && !NATIVE_TS.contains(&p.file_ts.as_str()) {
        bail!(
            "destination wants {} but the file is {} and transcoding is not supported",
            pc.transfer_syntax,
            p.file_ts
        );
    }
    let ts = TransferSyntaxRegistry
        .get(&pc.transfer_syntax)
        .ok_or_else(|| anyhow!("unknown transfer syntax {}", pc.transfer_syntax))?;

    let obj = open_file(&p.path)?;
    let mut data = Vec::new();
    obj.write_dataset_with_ts(&mut data, ts).context("encoding data set")?;
    let cmd = encode_command(&dicom_object::InMemDicomObject::command_from_element_iter([
        DataElement::new(tags::AFFECTED_SOP_CLASS_UID, VR::UI, dicom_value!(Str, p.sop_class.as_str())),
        DataElement::new(tags::COMMAND_FIELD, VR::US, dicom_value!(U16, [0x0001])),
        DataElement::new(tags::MESSAGE_ID, VR::US, dicom_value!(U16, [message_id])),
        DataElement::new(tags::PRIORITY, VR::US, dicom_value!(U16, [0x0000])),
        DataElement::new(tags::COMMAND_DATA_SET_TYPE, VR::US, dicom_value!(U16, [0x0000])),
        DataElement::new(tags::AFFECTED_SOP_INSTANCE_UID, VR::UI, dicom_value!(Str, p.sop_instance.as_str())),
    ]))?;

    scu.send(&Pdu::PData {
        data: vec![PDataValue {
            presentation_context_id: pc.id,
            value_type: PDataValueType::Command,
            is_last: true,
            data: cmd,
        }],
    })?;
    {
        let mut writer = scu.send_pdata(pc.id);
        writer.write_all(&data)?;
    }

    match scu.receive()? {
        Pdu::PData { data } => {
            let pdv = data.first().ok_or_else(|| anyhow!("empty response"))?;
            let rsp = read_command(&pdv.data)?;
            let status = rsp.element(tags::STATUS)?.to_int::<u16>()?;
            match status {
                0x0000 | 0x0001 | 0x0107 | 0x0116 | 0xB000..=0xBFFF => Ok(()),
                // Output UIDs are stable, so PACS already holding this UID means it holds this output.
                0x0111 => {
                    tracing::info!(sop = %p.sop_instance, "destination already has this instance");
                    Ok(())
                }
                s => bail!("C-STORE failed with status {s:#06X}"),
            }
        }
        other => bail!("unexpected response {}", other.short_description()),
    }
}

/// C-ECHO `dest`, to check that it is reachable and accepts `calling_ae`.
pub fn echo(calling_ae: &str, dest: &Destination) -> Result<()> {
    let address = format!("{}:{}", dest.host, dest.port);
    let mut scu = ClientAssociationOptions::new()
        .calling_ae_title(calling_ae)
        .called_ae_title(dest.ae_title.as_str())
        .with_presentation_context(uids::VERIFICATION, vec![uids::IMPLICIT_VR_LITTLE_ENDIAN])
        .connection_timeout(Duration::from_secs(5))
        .read_timeout(Duration::from_secs(10))
        .establish(address.as_str())
        .with_context(|| format!("connecting to {} at {address}", dest.name))?;
    let pc = scu
        .presentation_contexts()
        .iter()
        .find(|pc| pc.reason == PresentationContextResultReason::Acceptance)
        .ok_or_else(|| anyhow!("{} does not accept Verification", dest.name))?
        .clone();
    let cmd = encode_command(&dicom_object::InMemDicomObject::command_from_element_iter([
        DataElement::new(tags::AFFECTED_SOP_CLASS_UID, VR::UI, dicom_value!(Str, uids::VERIFICATION)),
        DataElement::new(tags::COMMAND_FIELD, VR::US, dicom_value!(U16, [0x0030])),
        DataElement::new(tags::MESSAGE_ID, VR::US, dicom_value!(U16, [1])),
        DataElement::new(tags::COMMAND_DATA_SET_TYPE, VR::US, dicom_value!(U16, [0x0101])),
    ]))?;
    scu.send(&Pdu::PData {
        data: vec![PDataValue {
            presentation_context_id: pc.id,
            value_type: PDataValueType::Command,
            is_last: true,
            data: cmd,
        }],
    })?;
    let result = match scu.receive()? {
        Pdu::PData { data } => {
            let pdv = data.first().ok_or_else(|| anyhow!("empty response"))?;
            match read_command(&pdv.data)?.element(tags::STATUS)?.to_int::<u16>()? {
                0x0000 => Ok(()),
                s => Err(anyhow!("C-ECHO failed with status {s:#06X}")),
            }
        }
        other => Err(anyhow!("unexpected response {}", other.short_description())),
    };
    scu.release().ok();
    result
}
