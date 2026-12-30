use ::hpke::aead::AesGcm256;
use ::hpke::kdf::HkdfSha256;
use ::hpke::kem::DhP256HkdfSha256;
use ::hpke::{Deserializable, OpModeR, OpModeS, Serializable, single_shot_open, single_shot_seal};
use p256::SecretKey;

use super::*;
use crate::keystore::KeyStoreKind;

type Kem = DhP256HkdfSha256;

struct Memory(SecretKey);

impl KeyStore for Memory {
    fn kind(&self) -> KeyStoreKind {
        KeyStoreKind::File
    }
    fn public_key(&self) -> PublicKey {
        self.0.public_key()
    }
    fn agree(&self, peer: &PublicKey) -> Result<SharedSecret> {
        Ok(p256::ecdh::diffie_hellman(self.0.to_nonzero_scalar(), peer.as_affine()))
    }
}

fn store() -> Memory {
    Memory(SecretKey::random(&mut OsRng))
}

#[test]
fn opens_what_an_independent_implementation_seals() {
    let s = store();
    let key = <Kem as ::hpke::Kem>::PublicKey::from_bytes(&point(&s.public_key())).unwrap();
    let (enc, sealed) = single_shot_seal::<AesGcm256, HkdfSha256, Kem, _>(
        &OpModeS::Base,
        &key,
        b"info",
        b"model key",
        b"aad",
        &mut OsRng,
    )
    .unwrap();
    assert_eq!(open(&s, &enc.to_bytes(), b"info", b"aad", &sealed).unwrap().as_slice(), b"model key");
}

#[test]
fn seals_what_an_independent_implementation_opens() {
    let s = store();
    let (enc, sealed) = seal(&s.public_key(), b"info", b"aad", b"model key").unwrap();
    let key = <Kem as ::hpke::Kem>::PrivateKey::from_bytes(&s.0.to_bytes()).unwrap();
    let enc = <Kem as ::hpke::Kem>::EncappedKey::from_bytes(&enc).unwrap();
    let plain =
        single_shot_open::<AesGcm256, HkdfSha256, Kem>(&OpModeR::Base, &key, &enc, b"info", &sealed, b"aad").unwrap();
    assert_eq!(plain, b"model key");
}

#[test]
fn a_changed_input_does_not_open() {
    let s = store();
    let (enc, sealed) = seal(&s.public_key(), b"info", b"aad", b"model key").unwrap();
    assert!(open(&s, &enc, b"info", b"aad", &sealed).is_ok());
    assert!(open(&store(), &enc, b"info", b"aad", &sealed).is_err(), "another appliance");
    assert!(open(&s, &enc, b"other", b"aad", &sealed).is_err());
    assert!(open(&s, &enc, b"info", b"other", &sealed).is_err());
    assert!(open(&s, &enc[1..], b"info", b"aad", &sealed).is_err());
    let mut bad = sealed.clone();
    bad[0] ^= 1;
    assert!(open(&s, &enc, b"info", b"aad", &bad).is_err());
}
