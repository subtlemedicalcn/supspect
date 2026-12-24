use super::*;

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("q.sqlite")).unwrap();
    (dir, s)
}

fn inst(series: &str, sop: &str) -> ReceivedInstance {
    ReceivedInstance {
        study_instance_uid: "1.2".into(),
        series_instance_uid: series.into(),
        sop_instance_uid: sop.into(),
        sop_class_uid: "1.2.840.10008.5.1.4.1.1.20".into(),
        modality: "NM".into(),
        path: PathBuf::from(format!("/in/{sop}.dcm")),
    }
}

fn state(s: &Store, uid: &str) -> String {
    s.series_status(uid).unwrap().unwrap().state
}

#[test]
fn series_waits_for_quiet_period_then_runs_and_sends() {
    let (_d, s) = store();
    s.record_instance(&inst("9.1", "9.1.1"), 100).unwrap();
    s.record_instance(&inst("9.1", "9.1.2"), 103).unwrap();
    assert_eq!(s.promote_ready(5, 107).unwrap(), 0, "last instance arrived 4 s ago");
    assert_eq!(s.promote_ready(5, 108).unwrap(), 1);

    let c = s.claim_ready(108).unwrap().unwrap();
    assert_eq!(c.series.instances.len(), 2);
    assert_eq!(state(&s, "9.1"), "processing");
    assert!(s.claim_ready(108).unwrap().is_none(), "a claimed series is not claimed twice");

    let outs = vec![PathBuf::from("/out/a.dcm")];
    s.finish_processing("9.1", "fake", &outs, &["pacs".into(), "archive".into()], 109).unwrap();
    assert_eq!(state(&s, "9.1"), "sending");
    let due = s.due_outputs(109, 10).unwrap();
    assert_eq!(due.len(), 2);
    s.mark_sent(due[0].id, 110).unwrap();
    assert_eq!(state(&s, "9.1"), "sending", "one destination still pending");
    s.mark_sent(due[1].id, 110).unwrap();
    assert_eq!(state(&s, "9.1"), "done");
}

#[test]
fn crash_during_processing_returns_series_to_ready() {
    let (dir, s) = store();
    s.record_instance(&inst("9.2", "9.2.1"), 0).unwrap();
    s.promote_ready(0, 0).unwrap();
    s.claim_ready(0).unwrap().unwrap();
    drop(s);
    let s = Store::open(&dir.path().join("q.sqlite")).unwrap();
    assert_eq!(s.recover(1).unwrap(), 1);
    assert_eq!(state(&s, "9.2"), "ready");
    assert!(s.claim_ready(1).unwrap().is_some());
}

#[test]
fn processing_failure_backs_off_then_fails() {
    let (_d, s) = store();
    s.record_instance(&inst("9.3", "9.3.1"), 0).unwrap();
    s.promote_ready(0, 0).unwrap();
    let c = s.claim_ready(0).unwrap().unwrap();
    assert_eq!(c.attempts, 0);
    s.fail_processing("9.3", "fake", "boom", Some(50), 1).unwrap();
    assert!(s.claim_ready(49).unwrap().is_none(), "still backing off");
    let c = s.claim_ready(50).unwrap().unwrap();
    assert_eq!(c.attempts, 1);
    s.fail_processing("9.3", "fake", "boom", None, 51).unwrap();
    let st = s.series_status("9.3").unwrap().unwrap();
    assert_eq!((st.state.as_str(), st.error.as_deref()), ("failed", Some("boom")));
}

#[test]
fn send_failure_retries_then_fails_series() {
    let (_d, s) = store();
    s.record_instance(&inst("9.4", "9.4.1"), 0).unwrap();
    s.promote_ready(0, 0).unwrap();
    s.claim_ready(0).unwrap();
    s.finish_processing("9.4", "fake", &[PathBuf::from("/o.dcm")], &["pacs".into()], 0).unwrap();
    let o = s.due_outputs(0, 10).unwrap().remove(0);
    s.mark_send_failed(o.id, "refused", Some(10), 1).unwrap();
    assert!(s.due_outputs(9, 10).unwrap().is_empty());
    let o = s.due_outputs(10, 10).unwrap().remove(0);
    assert_eq!(o.attempts, 1);
    s.mark_send_failed(o.id, "refused", None, 11).unwrap();
    assert_eq!(state(&s, "9.4"), "failed");
}

#[test]
fn skipped_series_and_resent_series_reopen() {
    let (_d, s) = store();
    s.record_instance(&inst("9.5", "9.5.1"), 0).unwrap();
    s.promote_ready(0, 0).unwrap();
    s.claim_ready(0).unwrap();
    s.skip("9.5", "not NM", 1).unwrap();
    assert_eq!(state(&s, "9.5"), "skipped");
    s.record_instance(&inst("9.5", "9.5.1"), 2).unwrap();
    assert_eq!(state(&s, "9.5"), "receiving");
    assert_eq!(s.series_status("9.5").unwrap().unwrap().error, None);
}
