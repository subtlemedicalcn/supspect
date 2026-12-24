use super::*;

const MINIMAL: &str = r#"
    [node]
    ae_title = "SUBTLE"
    data_dir = "/tmp/x"
    [[destinations]]
    name = "pacs"
    ae_title = "PACS"
    host = "127.0.0.1"
    port = 11113
"#;

#[test]
fn minimal_config_gets_defaults() {
    let c = Config::parse(MINIMAL).unwrap();
    assert_eq!(c.node.port, 11112);
    assert_eq!(c.node.series_quiet_seconds, 5);
    assert_eq!(c.retry.max_send_attempts, 10);
    assert_eq!(c.destination("pacs").unwrap().port, 11113);
}

#[test]
fn rejects_missing_destination_and_bad_ae_title() {
    let no_dest = "[node]\nae_title = \"A\"\ndata_dir = \"/tmp\"\n";
    assert!(Config::parse(no_dest).is_err());
    let long_ae = MINIMAL.replace("\"SUBTLE\"", "\"THIS_AE_TITLE_IS_TOO_LONG\"");
    assert!(Config::parse(&long_ae).is_err());
}

#[test]
fn rejects_unknown_keys() {
    assert!(Config::parse(&format!("{MINIMAL}\n[retry]\nmax_atempts = 3\n")).is_err());
}

#[test]
fn backoff_doubles_and_caps() {
    let r = RetryConfig { initial_backoff_seconds: 5, max_backoff_seconds: 60, ..Default::default() };
    assert_eq!(r.backoff_seconds(1), 5);
    assert_eq!(r.backoff_seconds(2), 10);
    assert_eq!(r.backoff_seconds(4), 40);
    assert_eq!(r.backoff_seconds(5), 60);
    assert_eq!(r.backoff_seconds(99), 60);
}
