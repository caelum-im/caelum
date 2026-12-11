//! Symmetric encryption of what the ratchet protects: message bodies
//! (AES-128-GCM, legacy OMEMO) and shared files (AES-256-GCM, XEP-0454).

use aes_gcm::aead::array::Array;
use aes_gcm::aead::consts::{U12, U16};
use aes_gcm::aead::{Aead as _, KeyInit as _};
use aes_gcm::{AesGcm, aes::Aes128, aes::Aes256};
use zeroize::Zeroizing;

use crate::Error;
use crate::keys::{random, random_array};

const TAG: usize = 16;

/// An encrypted body: the key material for the ratchet (the AES key and
/// then the GCM tag, as Conversations sends it) and the payload.
pub struct Sealed {
    pub key_material: Zeroizing<Vec<u8>>,
    pub iv: [u8; 12],
    pub payload: Vec<u8>,
}

/// Encrypts a message body.
pub fn seal(plaintext: &[u8]) -> Sealed {
    let key: Zeroizing<[u8; 16]> = Zeroizing::new(random_array());
    let iv: [u8; 12] = random_array();
    let mut payload = AesGcm::<Aes128, U12>::new(&Array::from(*key))
        .encrypt(&Array::from(iv), plaintext)
        .expect("in-memory encryption does not fail");
    let tag = payload.split_off(payload.len() - TAG);
    let mut key_material = Zeroizing::new(key.to_vec());
    key_material.extend_from_slice(&tag);
    Sealed {
        key_material,
        iv,
        payload,
    }
}

/// Decrypts a message body. The key material holds the key and the tag;
/// very old clients sent only the key and kept the tag in the payload. The
/// IV is 12 bytes, or 16 from older clients.
pub fn open(key_material: &[u8], iv: &[u8], payload: &[u8]) -> Result<Vec<u8>, Error> {
    let (key, tag) = match key_material.len() {
        32 => key_material.split_at(16),
        16 => (key_material, &[][..]),
        _ => return Err(Error::Payload),
    };
    let key: [u8; 16] = key.try_into().expect("16 bytes");
    let mut data = Vec::with_capacity(payload.len() + tag.len());
    data.extend_from_slice(payload);
    data.extend_from_slice(tag);
    let result = match iv.len() {
        12 => AesGcm::<Aes128, U12>::new(&Array::from(key)).decrypt(
            &Array::<u8, U12>::try_from(iv).expect("12 bytes"),
            &data[..],
        ),
        16 => AesGcm::<Aes128, U16>::new(&Array::from(key)).decrypt(
            &Array::<u8, U16>::try_from(iv).expect("16 bytes"),
            &data[..],
        ),
        _ => return Err(Error::Payload),
    };
    result.map_err(|_| Error::Payload)
}

/// Encrypts a file for upload (XEP-0454). Returns the data to upload and
/// the URL fragment that carries the IV and key.
pub fn seal_file(plaintext: &[u8]) -> (Vec<u8>, String) {
    let key: Zeroizing<[u8; 32]> = Zeroizing::new(random_array());
    let iv: [u8; 12] = random_array();
    let data = AesGcm::<Aes256, U12>::new(&Array::from(*key))
        .encrypt(&Array::from(iv), plaintext)
        .expect("in-memory encryption does not fail");
    let fragment = iv
        .iter()
        .chain(key.iter())
        .map(|b| format!("{b:02x}"))
        .collect();
    (data, fragment)
}

/// Decrypts a downloaded file shared with an `aesgcm://` link (XEP-0454).
/// The fragment is the IV (12 or 16 bytes) and the 32-byte key in hex.
pub fn open_file(data: &[u8], fragment: &str) -> Result<Vec<u8>, Error> {
    if !fragment.is_ascii() || !fragment.len().is_multiple_of(2) {
        return Err(Error::Payload);
    }
    let bytes: Zeroizing<Vec<u8>> = Zeroizing::new(
        (0..fragment.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&fragment[i..i + 2], 16))
            .collect::<Result<_, _>>()
            .map_err(|_| Error::Payload)?,
    );
    let (iv, key) = match bytes.len() {
        44 | 48 => bytes.split_at(bytes.len() - 32),
        _ => return Err(Error::Payload),
    };
    let key: [u8; 32] = key.try_into().expect("32 bytes");
    let result = if iv.len() == 12 {
        AesGcm::<Aes256, U12>::new(&Array::from(key))
            .decrypt(&Array::<u8, U12>::try_from(iv).expect("12 bytes"), data)
    } else {
        AesGcm::<Aes256, U16>::new(&Array::from(key))
            .decrypt(&Array::<u8, U16>::try_from(iv).expect("16 bytes"), data)
    };
    result.map_err(|_| Error::Payload)
}

/// Encrypts the state files with a key the platform's secret store keeps.
pub(crate) fn seal_store(key: &[u8; 32], plaintext: &[u8]) -> Vec<u8> {
    let mut nonce = [0; 12];
    random(&mut nonce);
    let mut out = nonce.to_vec();
    out.extend(
        AesGcm::<Aes256, U12>::new(&Array::from(*key))
            .encrypt(&Array::from(nonce), plaintext)
            .expect("in-memory encryption does not fail"),
    );
    out
}

pub(crate) fn open_store(key: &[u8; 32], data: &[u8]) -> Result<Vec<u8>, Error> {
    if data.len() < 12 + TAG {
        return Err(Error::Storage("the state file is truncated".into()));
    }
    let (nonce, ciphertext) = data.split_at(12);
    AesGcm::<Aes256, U12>::new(&Array::from(*key))
        .decrypt(
            &Array::<u8, U12>::try_from(nonce).expect("12 bytes"),
            ciphertext,
        )
        .map_err(|_| Error::Storage("the state file does not match its key".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bodies_round_trip() {
        let sealed = seal("héllo".as_bytes());
        assert_eq!(sealed.key_material.len(), 32);
        assert_eq!(
            open(&sealed.key_material, &sealed.iv, &sealed.payload).unwrap(),
            "héllo".as_bytes()
        );
        let mut bad = sealed.payload.clone();
        bad[0] ^= 1;
        assert!(open(&sealed.key_material, &sealed.iv, &bad).is_err());
    }

    #[test]
    fn old_style_bodies_with_the_tag_in_the_payload() {
        let key = [7u8; 16];
        let iv = [9u8; 16];
        let payload = AesGcm::<Aes128, U16>::new(&Array::from(key))
            .encrypt(&Array::from(iv), &b"legacy"[..])
            .unwrap();
        assert_eq!(open(&key, &iv, &payload).unwrap(), b"legacy");
    }

    #[test]
    fn files_round_trip() {
        let (data, fragment) = seal_file(b"file contents");
        assert_eq!(fragment.len(), 88);
        assert_eq!(open_file(&data, &fragment).unwrap(), b"file contents");
        assert!(open_file(&data, &fragment[2..]).is_err());
        assert!(open_file(&data, "zz").is_err());
    }
}
