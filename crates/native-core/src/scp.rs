//! DICOM receiver: answers C-ECHO and stores C-STORE instances, crash-safe.
//!
//! An instance is written to a temporary file, synced, renamed into place and recorded in the queue
//! before the success response, so an acknowledged instance survives a crash.

use std::fs::File;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use dicom_core::{DataElement, VR, dicom_value};
use dicom_dictionary_std::{tags, uids};
use dicom_encoding::TransferSyntaxIndex;
use dicom_object::{FileMetaTableBuilder, InMemDicomObject};
use dicom_transfer_syntax_registry::TransferSyntaxRegistry;
use dicom_ul::Pdu;
use dicom_ul::association::{CloseSocket, ServerAssociation, ServerAssociationOptions};
use dicom_ul::pdu::{PDataValue, PDataValueType};
use dicom_ul::prelude::*;
use tracing::{debug, error, info, warn};

use crate::config::NodeConfig;
use crate::store::{ReceivedInstance, Store, now};

/// Storage SOP classes the node accepts, plus Verification for C-ECHO.
#[allow(deprecated)]
pub const ACCEPTED_ABSTRACT_SYNTAXES: &[&str] = &[
    uids::VERIFICATION,
    uids::NUCLEAR_MEDICINE_IMAGE_STORAGE,
    uids::CT_IMAGE_STORAGE,
    uids::ENHANCED_CT_IMAGE_STORAGE,
    uids::MR_IMAGE_STORAGE,
    uids::ENHANCED_MR_IMAGE_STORAGE,
    uids::POSITRON_EMISSION_TOMOGRAPHY_IMAGE_STORAGE,
    uids::ENHANCED_PET_IMAGE_STORAGE,
    uids::SECONDARY_CAPTURE_IMAGE_STORAGE,
];

const STATUS_SUCCESS: u16 = 0x0000;
const STATUS_OUT_OF_RESOURCES: u16 = 0xA700;
const STATUS_CANNOT_UNDERSTAND: u16 = 0xC000;

/// Listen until `shutdown` is set; each association runs on its own thread.
pub fn serve(node: NodeConfig, store: Arc<Store>, shutdown: Arc<AtomicBool>) -> Result<()> {
    let listener = TcpListener::bind((node.bind.as_str(), node.port))
        .with_context(|| format!("binding {}:{}", node.bind, node.port))?;
    listener.set_nonblocking(true)?;
    info!(ae_title = %node.ae_title, "listening on {}:{}", node.bind, node.port);
    let node = Arc::new(node);
    while !shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, peer)) => {
                stream.set_nonblocking(false)?;
                let (node, store) = (node.clone(), store.clone());
                std::thread::spawn(move || {
                    if let Err(e) = handle(stream, &node, &store) {
                        warn!(%peer, "association ended with error: {e:#}");
                    }
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => error!("accept failed: {e}"),
        }
    }
    Ok(())
}

fn handle(stream: TcpStream, node: &NodeConfig, store: &Store) -> Result<()> {
    let mut options = ServerAssociationOptions::new()
        .accept_any()
        .ae_title(node.ae_title.as_str())
        .max_pdu_length(node.max_pdu_length)
        .read_timeout(Duration::from_secs(120))
        .write_timeout(Duration::from_secs(120));
    for ts in TransferSyntaxRegistry.iter() {
        if !ts.is_unsupported() {
            options = options.with_transfer_syntax(ts.uid());
        }
    }
    for uid in ACCEPTED_ABSTRACT_SYNTAXES {
        options = options.with_abstract_syntax(*uid);
    }
    let association = options.establish(stream).context("establishing association")?;
    info!(calling = association.peer_ae_title(), "association accepted");
    receive_loop(association, node, store)
}

fn receive_loop<S: Read + Write + CloseSocket>(
    mut association: ServerAssociation<S>,
    node: &NodeConfig,
    store: &Store,
) -> Result<()> {
    let mut command_buf = Vec::new();
    let mut data_buf = Vec::new();
    let mut pending: Option<StoreRequest> = None;
    loop {
        let pdu = match association.receive() {
            Ok(pdu) => pdu,
            Err(e) => {
                debug!("receive ended: {e}");
                return Ok(());
            }
        };
        match pdu {
            Pdu::PData { data } => {
                for pdv in data {
                    match pdv.value_type {
                        PDataValueType::Command => {
                            command_buf.extend_from_slice(&pdv.data);
                            if !pdv.is_last {
                                continue;
                            }
                            let cmd = read_command(&command_buf)?;
                            command_buf.clear();
                            data_buf.clear();
                            let field = cmd.element(tags::COMMAND_FIELD)?.to_int::<u16>()?;
                            let message_id = cmd.element(tags::MESSAGE_ID)?.to_int::<u16>()?;
                            match field {
                                0x0030 => {
                                    send_command(&mut association, pdv.presentation_context_id, echo_rsp(message_id))?;
                                }
                                0x0001 => {
                                    pending = Some(StoreRequest {
                                        message_id,
                                        sop_class_uid: cmd
                                            .element(tags::AFFECTED_SOP_CLASS_UID)?
                                            .to_str()?
                                            .trim_end_matches('\0')
                                            .to_string(),
                                        sop_instance_uid: cmd
                                            .element(tags::AFFECTED_SOP_INSTANCE_UID)?
                                            .to_str()?
                                            .trim_end_matches('\0')
                                            .to_string(),
                                    });
                                }
                                other => warn!("ignoring unsupported command field {other:#06x}"),
                            }
                        }
                        PDataValueType::Data => {
                            data_buf.extend_from_slice(&pdv.data);
                            if !pdv.is_last {
                                continue;
                            }
                            let Some(req) = pending.take() else {
                                bail!("data set received without a C-STORE request");
                            };
                            let ts_uid = association
                                .presentation_contexts()
                                .iter()
                                .find(|pc| pc.id == pdv.presentation_context_id)
                                .map(|pc| pc.transfer_syntax.clone())
                                .ok_or_else(|| {
                                    anyhow!("unknown presentation context {}", pdv.presentation_context_id)
                                })?;
                            let status = match store_instance(&data_buf, &ts_uid, &req, node, store) {
                                Ok(path) => {
                                    info!(sop = %req.sop_instance_uid, "stored {}", path.display());
                                    STATUS_SUCCESS
                                }
                                Err(StoreError::Invalid(e)) => {
                                    warn!(sop = %req.sop_instance_uid, "rejected: {e:#}");
                                    STATUS_CANNOT_UNDERSTAND
                                }
                                Err(StoreError::Io(e)) => {
                                    error!(sop = %req.sop_instance_uid, "could not store: {e:#}");
                                    STATUS_OUT_OF_RESOURCES
                                }
                            };
                            data_buf.clear();
                            send_command(&mut association, pdv.presentation_context_id, store_rsp(&req, status))?;
                        }
                    }
                }
            }
            Pdu::ReleaseRQ => {
                association.send(&Pdu::ReleaseRP).ok();
                info!(calling = association.peer_ae_title(), "association released");
                return Ok(());
            }
            Pdu::AbortRQ { source } => {
                warn!("association aborted by {source:?}");
                return Ok(());
            }
            other => debug!("ignoring PDU {}", other.short_description()),
        }
    }
}

struct StoreRequest {
    message_id: u16,
    sop_class_uid: String,
    sop_instance_uid: String,
}

enum StoreError {
    /// The data set is malformed or lacks required attributes.
    Invalid(anyhow::Error),
    /// Disk or queue failure.
    Io(anyhow::Error),
}

fn store_instance(
    bytes: &[u8],
    ts_uid: &str,
    req: &StoreRequest,
    node: &NodeConfig,
    store: &Store,
) -> std::result::Result<PathBuf, StoreError> {
    let ts = TransferSyntaxRegistry
        .get(ts_uid)
        .ok_or_else(|| StoreError::Invalid(anyhow!("unknown transfer syntax {ts_uid}")))?;
    let obj = InMemDicomObject::read_dataset_with_ts(bytes, ts).map_err(|e| StoreError::Invalid(e.into()))?;
    let get = |tag, name: &str| -> std::result::Result<String, StoreError> {
        let v = obj
            .element(tag)
            .map_err(|_| StoreError::Invalid(anyhow!("missing {name}")))?
            .to_str()
            .map_err(|e| StoreError::Invalid(e.into()))?;
        Ok(v.trim_end_matches(['\0', ' ']).to_string())
    };
    let sop_uid = get(tags::SOP_INSTANCE_UID, "SOP Instance UID")?;
    let series_uid = get(tags::SERIES_INSTANCE_UID, "Series Instance UID")?;
    let study_uid = get(tags::STUDY_INSTANCE_UID, "Study Instance UID")?;
    let modality = get(tags::MODALITY, "Modality").unwrap_or_default();
    if sop_uid != req.sop_instance_uid {
        return Err(StoreError::Invalid(anyhow!("SOP Instance UID differs from the C-STORE request")));
    }
    for uid in [&sop_uid, &series_uid, &study_uid] {
        if !is_valid_uid(uid) {
            return Err(StoreError::Invalid(anyhow!("invalid UID {uid:?}")));
        }
    }

    let meta = FileMetaTableBuilder::new()
        .media_storage_sop_class_uid(req.sop_class_uid.as_str())
        .media_storage_sop_instance_uid(sop_uid.as_str())
        .transfer_syntax(ts_uid)
        .build()
        .map_err(|e| StoreError::Invalid(e.into()))?;
    let file_obj = obj.with_exact_meta(meta);

    let dir = node.data_dir.join("incoming").join(&series_uid);
    let path = dir.join(format!("{sop_uid}.dcm"));
    let io = |e: anyhow::Error| StoreError::Io(e);
    std::fs::create_dir_all(&dir).map_err(|e| io(e.into()))?;
    let tmp = dir.join(format!(".{sop_uid}.tmp"));
    file_obj.write_to_file(&tmp).map_err(|e| io(e.into()))?;
    durable_rename(&tmp, &path).map_err(io)?;

    let record = ReceivedInstance {
        study_instance_uid: study_uid,
        series_instance_uid: series_uid,
        sop_instance_uid: sop_uid,
        sop_class_uid: req.sop_class_uid.clone(),
        modality,
        path: path.clone(),
    };
    store.record_instance(&record, now()).map_err(io)?;
    Ok(path)
}

/// Sync `tmp`, rename it to `path` and sync the directory, so the file survives power loss.
pub(crate) fn durable_rename(tmp: &Path, path: &Path) -> Result<()> {
    File::open(tmp)?.sync_all()?;
    std::fs::rename(tmp, path)?;
    if let Some(dir) = path.parent() {
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// A DICOM UID: digits and dots, at most 64 characters; also safe as a file name.
pub fn is_valid_uid(uid: &str) -> bool {
    !uid.is_empty()
        && uid.len() <= 64
        && uid.chars().all(|c| c.is_ascii_digit() || c == '.')
        && !uid.starts_with('.')
        && !uid.ends_with('.')
        && !uid.contains("..")
}

pub(crate) fn read_command(bytes: &[u8]) -> Result<InMemDicomObject> {
    let ts = dicom_transfer_syntax_registry::entries::IMPLICIT_VR_LITTLE_ENDIAN.erased();
    InMemDicomObject::read_dataset_with_ts(bytes, &ts).context("reading DICOM command")
}

pub(crate) fn encode_command(cmd: &InMemDicomObject) -> Result<Vec<u8>> {
    let ts = dicom_transfer_syntax_registry::entries::IMPLICIT_VR_LITTLE_ENDIAN.erased();
    let mut out = Vec::new();
    cmd.write_dataset_with_ts(&mut out, &ts)?;
    Ok(out)
}

fn send_command<S: Read + Write + CloseSocket>(
    association: &mut ServerAssociation<S>,
    pc_id: u8,
    cmd: InMemDicomObject,
) -> Result<()> {
    let data = encode_command(&cmd)?;
    association.send(&Pdu::PData {
        data: vec![PDataValue {
            presentation_context_id: pc_id,
            value_type: PDataValueType::Command,
            is_last: true,
            data,
        }],
    })?;
    Ok(())
}

fn echo_rsp(message_id: u16) -> InMemDicomObject {
    InMemDicomObject::command_from_element_iter([
        DataElement::new(tags::AFFECTED_SOP_CLASS_UID, VR::UI, dicom_value!(Str, uids::VERIFICATION)),
        DataElement::new(tags::COMMAND_FIELD, VR::US, dicom_value!(U16, [0x8030])),
        DataElement::new(tags::MESSAGE_ID_BEING_RESPONDED_TO, VR::US, dicom_value!(U16, [message_id])),
        DataElement::new(tags::COMMAND_DATA_SET_TYPE, VR::US, dicom_value!(U16, [0x0101])),
        DataElement::new(tags::STATUS, VR::US, dicom_value!(U16, [STATUS_SUCCESS])),
    ])
}

fn store_rsp(req: &StoreRequest, status: u16) -> InMemDicomObject {
    InMemDicomObject::command_from_element_iter([
        DataElement::new(tags::AFFECTED_SOP_CLASS_UID, VR::UI, dicom_value!(Str, req.sop_class_uid.as_str())),
        DataElement::new(tags::COMMAND_FIELD, VR::US, dicom_value!(U16, [0x8001])),
        DataElement::new(tags::MESSAGE_ID_BEING_RESPONDED_TO, VR::US, dicom_value!(U16, [req.message_id])),
        DataElement::new(tags::COMMAND_DATA_SET_TYPE, VR::US, dicom_value!(U16, [0x0101])),
        DataElement::new(tags::STATUS, VR::US, dicom_value!(U16, [status])),
        DataElement::new(tags::AFFECTED_SOP_INSTANCE_UID, VR::UI, dicom_value!(Str, req.sop_instance_uid.as_str())),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uid_validation_rejects_path_tricks() {
        assert!(is_valid_uid("1.2.840.10008.5.1.4.1.1.20"));
        assert!(!is_valid_uid("../etc/passwd"));
        assert!(!is_valid_uid("1..2"));
        assert!(!is_valid_uid(""));
        assert!(!is_valid_uid(&"1".repeat(65)));
    }
}
