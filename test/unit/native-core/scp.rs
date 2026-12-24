use super::*;

#[test]
fn uid_validation_rejects_path_tricks() {
    assert!(is_valid_uid("1.2.840.10008.5.1.4.1.1.20"));
    assert!(!is_valid_uid("../etc/passwd"));
    assert!(!is_valid_uid("1..2"));
    assert!(!is_valid_uid(""));
    assert!(!is_valid_uid(&"1".repeat(65)));
}
