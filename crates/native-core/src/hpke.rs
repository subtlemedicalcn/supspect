//! HPKE (RFC 9180) in base mode with DHKEM(P-256, HKDF-SHA256), HKDF-SHA256 and AES-256-GCM, for one message.
//!
//! It is written here because the receiving key may be in a TPM, which only offers key agreement through
//! [`KeyStore::agree`], while the HPKE crates need the private key itself. The unit tests check it against one.

use aes_gcm::aead::{Aead, KeyInit, OsRng, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{Result, anyhow};
use hkdf::Hkdf;
use p256::PublicKey;
use p256::ecdh::{EphemeralSecret, SharedSecret};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::keystore::KeyStore;

const KEM_SUITE: &[u8] = b"KEM\x00\x10";
const HPKE_SUITE: &[u8] = b"HPKE\x00\x10\x00\x01\x00\x02";

/// Encrypt `plain` to `recipient`; returns the encapsulated key and the ciphertext.
pub fn seal(recipient: &PublicKey, info: &[u8], aad: &[u8], plain: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let ephemeral = EphemeralSecret::random(&mut OsRng);
    let enc = point(&ephemeral.public_key());
    let (cipher, nonce) = schedule(&ephemeral.diffie_hellman(recipient), &enc, recipient, info)?;
    let sealed = cipher
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: plain, aad })
        .map_err(|_| anyhow!("cannot wrap the key"))?;
    Ok((enc, sealed))
}

/// Decrypt what [`seal`] made for the key in `store`, with the same `info` and `aad`.
pub fn open(store: &dyn KeyStore, enc: &[u8], info: &[u8], aad: &[u8], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let peer = PublicKey::from_sec1_bytes(enc).map_err(|_| anyhow!("the wrapped key is damaged"))?;
    let (cipher, nonce) = schedule(&store.agree(&peer)?, enc, &store.public_key(), info)?;
    cipher
        .decrypt(Nonce::from_slice(&nonce), Payload { msg: sealed, aad })
        .map(Zeroizing::new)
        .map_err(|_| anyhow!("the wrapped key does not open: it is for another appliance, license or model"))
}

fn point(key: &PublicKey) -> Vec<u8> {
    key.to_encoded_point(false).as_bytes().to_vec()
}

fn schedule(dh: &SharedSecret, enc: &[u8], recipient: &PublicKey, info: &[u8]) -> Result<(Aes256Gcm, [u8; 12])> {
    let kem_context = [enc, &point(recipient)].concat();
    let mut shared = Zeroizing::new([0; 32]);
    expand(
        &extract(KEM_SUITE, b"", b"eae_prk", dh.raw_secret_bytes()),
        KEM_SUITE,
        b"shared_secret",
        &kem_context,
        shared.as_mut(),
    )?;

    // Base mode: mode 0, with an empty pre-shared key and ID.
    let mut context = vec![0];
    context.extend_from_slice(&extract_bytes(b"psk_id_hash", b""));
    context.extend_from_slice(&extract_bytes(b"info_hash", info));
    let secret = extract(HPKE_SUITE, shared.as_ref(), b"secret", b"");
    let mut key = Zeroizing::new([0; 32]);
    let mut nonce = [0; 12];
    expand(&secret, HPKE_SUITE, b"key", &context, key.as_mut())?;
    expand(&secret, HPKE_SUITE, b"base_nonce", &context, &mut nonce)?;
    Ok((Aes256Gcm::new_from_slice(key.as_ref())?, nonce))
}

/// RFC 9180's LabeledExtract.
fn extract(suite: &[u8], salt: &[u8], label: &[u8], ikm: &[u8]) -> Hkdf<Sha256> {
    Hkdf::new(Some(salt), &Zeroizing::new([b"HPKE-v1", suite, label, ikm].concat()))
}

fn extract_bytes(label: &[u8], ikm: &[u8]) -> [u8; 32] {
    Hkdf::<Sha256>::extract(Some(b""), &[b"HPKE-v1", HPKE_SUITE, label, ikm].concat()).0.into()
}

/// RFC 9180's LabeledExpand.
fn expand(prk: &Hkdf<Sha256>, suite: &[u8], label: &[u8], info: &[u8], out: &mut [u8]) -> Result<()> {
    let length = (out.len() as u16).to_be_bytes();
    prk.expand(&[&length, b"HPKE-v1".as_slice(), suite, label, info].concat(), out)
        .map_err(|_| anyhow!("cannot derive the wrapping key"))
}

#[cfg(test)]
#[path = "../../../test/unit/native-core/hpke.rs"]
mod tests;
