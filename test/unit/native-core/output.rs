use super::*;

const SERIES: &str = "1.3.12.2.1107.5.6.12.101008.30000026032608552829600001368";

#[test]
fn default_keeps_the_input_root_and_fills_64_characters() {
    let uid = OutputConfig::default().uid_for(SERIES, "supspect|1/2|0.3|model");
    assert!(uid.starts_with("1.3.12.2.1107.5.6.12.101008."), "{uid}");
    assert_eq!(uid.len(), 64);
    assert!(is_valid_uid(&uid));
    assert_ne!(uid, SERIES);
}

#[test]
fn same_input_and_salt_give_the_same_uid() {
    let c = OutputConfig::default();
    assert_eq!(c.uid_for(SERIES, "a"), c.uid_for(SERIES, "a"));
    assert_ne!(c.uid_for(SERIES, "a"), c.uid_for(SERIES, "b"), "different settings never share a UID");
    assert_ne!(c.uid_for(SERIES, "a"), c.uid_for("1.2.3.4.5", "a"));
}

#[test]
fn configured_root_is_used() {
    let c = OutputConfig { uid_root: "1.2.826.0.1.3680043.10.999".into(), ..Default::default() };
    c.validate().unwrap();
    let uid = c.uid_for(SERIES, "x");
    assert!(uid.starts_with("1.2.826.0.1.3680043.10.999.") && is_valid_uid(&uid), "{uid}");
}

#[test]
fn subtle_root_is_selected_by_name() {
    let c = OutputConfig { uid_root: "subtle".into(), ..Default::default() };
    c.validate().unwrap();
    let uid = c.uid_for(SERIES, "x");
    assert!(uid.starts_with("1.2.826.0.1.3680043.10.221.") && is_valid_uid(&uid), "{uid}");
    assert_eq!(uid.len(), 64);
}

#[test]
fn long_or_short_input_roots_still_give_valid_uids() {
    // A 63-character UID loses components until 20 digits fit.
    let long = "1.2.840.113619.2.55.3.604688119.868.1234567890123.12345678.123";
    assert!(input_root(long).unwrap().len() <= 43);
    // A UID with one component left after removing the last falls back to Subtle's root.
    assert_eq!(input_root("1.2"), None);
    let c = OutputConfig::default();
    for input in [long, "1.2", "not-a-uid"] {
        let uid = c.uid_for(input, "x");
        assert!(is_valid_uid(&uid) && !uid.ends_with('.'), "{input} -> {uid}");
    }
    assert!(c.uid_for("1.2", "x").starts_with("1.2.826.0.1.3680043.10.221."));
}

#[test]
fn hash_digits_never_start_with_zero() {
    for i in 0..500 {
        let uid = OutputConfig::default().uid_for(SERIES, &i.to_string());
        let last = uid.rsplit('.').next().unwrap();
        assert!(!last.starts_with('0'), "{uid}");
    }
}

#[test]
fn image_type_is_kept_by_default_and_replaced_in_front_when_set() {
    let input: Vec<String> = ["ORIGINAL", "PRIMARY", "RECON TOMO", "EMISSION"].map(String::from).into();
    assert_eq!(OutputConfig::default().image_type_for(&input), input);
    let c = OutputConfig { image_type: vec!["DERIVED".into(), "SECONDARY".into()], ..Default::default() };
    c.validate().unwrap();
    assert_eq!(c.image_type_for(&input), ["DERIVED", "SECONDARY", "RECON TOMO", "EMISSION"]);
}

#[test]
fn invalid_settings_are_rejected() {
    let bad_root = OutputConfig { uid_root: "1.2.3.".into(), ..Default::default() };
    assert!(bad_root.validate().is_err());
    let too_long = OutputConfig { uid_root: format!("1.{}", "2".repeat(50)), ..Default::default() };
    assert!(too_long.validate().is_err());
    let bad_type = OutputConfig { image_type: vec!["SECONDARY".into()], ..Default::default() };
    assert!(bad_type.validate().is_err());
}
