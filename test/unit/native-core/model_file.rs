use super::*;

const MODEL: &[u8] = b"pretend these are safetensors bytes";

fn sealed(key: &ModelKey) -> Vec<u8> {
    encrypt("supspect", "1.0.0", MODEL, key).unwrap()
}

fn open(bytes: &[u8], key: &ModelKey) -> Result<(Header, Zeroizing<Vec<u8>>)> {
    decrypt_from(&mut &bytes[..], key)
}

#[test]
fn a_model_file_round_trips() {
    let key = ModelKey::generate();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.snm");
    let bytes = sealed(&key);
    assert!(!bytes.windows(MODEL.len()).any(|w| w == MODEL), "the model is not in the file in the clear");
    std::fs::write(&path, bytes).unwrap();

    let header = read_header(&path).unwrap();
    assert_eq!((header.product.as_str(), header.version.as_str()), ("supspect", "1.0.0"));
    assert_eq!(header.sha256, format!("{:x}", Sha256::digest(MODEL)));
    let (decrypted_header, model) = decrypt(&path, &ModelKey::from_bytes(key.as_bytes()).unwrap()).unwrap();
    assert_eq!(decrypted_header, header);
    assert_eq!(model.as_slice(), MODEL);
}

#[test]
fn encrypting_again_changes_the_file_but_not_the_model_hash() {
    let key = ModelKey::generate();
    let (a, b) = (sealed(&key), sealed(&key));
    assert_ne!(a, b, "a nonce is never used twice");
    assert_eq!(open(&a, &key).unwrap().0.sha256, open(&b, &key).unwrap().0.sha256);
}

#[test]
fn any_changed_byte_is_refused() {
    let key = ModelKey::generate();
    let good = sealed(&key);
    for i in 0..good.len() {
        let mut bad = good.clone();
        bad[i] ^= 1;
        assert!(open(&bad, &key).is_err(), "byte {i} changed unnoticed");
    }
}

#[test]
fn a_changed_header_that_still_parses_is_refused() {
    let key = ModelKey::generate();
    let good = sealed(&key);
    let at = good.windows(5).position(|w| w == b"1.0.0").unwrap();
    let mut bad = good.clone();
    bad[at] = b'2';
    let error = format!("{:#}", open(&bad, &key).unwrap_err());
    assert!(error.contains("cannot decrypt the model"), "{error}");
}

#[test]
fn a_wrong_key_or_a_cut_file_is_refused() {
    let key = ModelKey::generate();
    let good = sealed(&key);
    assert!(open(&good, &ModelKey::generate()).is_err());
    for len in 0..good.len() {
        assert!(open(&good[..len], &key).is_err(), "accepted the first {len} bytes");
    }
    assert!(ModelKey::from_bytes(&[0; 16]).is_err());
}

#[test]
fn a_plain_model_or_a_huge_header_length_is_refused() {
    let key = ModelKey::generate();
    let error = format!("{:#}", open(b"PK\x03\x04 a PyTorch file", &key).unwrap_err());
    assert!(error.contains("not an encrypted model file"), "{error}");
    let mut huge = MAGIC.to_vec();
    huge.extend_from_slice(&u32::MAX.to_le_bytes());
    let error = format!("{:#}", open(&huge, &key).unwrap_err());
    assert!(error.contains("header is damaged"), "{error}");
}
