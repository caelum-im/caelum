// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Symmetric encryption of what the ratchet protects: message bodies
//! (AES-128-GCM, legacy OMEMO), OMEMO 2 payloads (AES-256-CBC with
//! HMAC-SHA-256) and shared files (XEP-0454, XEP-0448).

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

/// The length of OMEMO 2's key material: the key, then the truncated
/// HMAC of the ciphertext.
pub const KEY_MATERIAL_2: usize = 48;

/// OMEMO 2's encryption key, authentication key and IV for a payload key.
fn payload_keys_2(key: &[u8]) -> Zeroizing<[u8; 80]> {
    let mut okm = Zeroizing::new([0; 80]);
    hkdf::Hkdf::<sha2::Sha256>::new(Some(&[0; 32]), key)
        .expand(b"OMEMO Payload", &mut okm[..])
        .expect("a valid HKDF length");
    okm
}

fn payload_mac_2(auth_key: &[u8], ciphertext: &[u8]) -> [u8; 16] {
    use hmac::{KeyInit as _, Mac as _};
    let mut mac =
        hmac::Hmac::<sha2::Sha256>::new_from_slice(auth_key).expect("HMAC takes any key length");
    mac.update(ciphertext);
    let full: [u8; 32] = mac.finalize().into_bytes().into();
    full[..16].try_into().expect("16 bytes")
}

/// Encrypts an OMEMO 2 payload (an SCE envelope). Returns the key material
/// for the ratchet and the ciphertext.
pub fn seal_2(plaintext: &[u8]) -> (Zeroizing<Vec<u8>>, Vec<u8>) {
    use cbc::cipher::block_padding::Pkcs7;
    use cbc::cipher::{BlockModeEncrypt as _, KeyIvInit as _};
    let key: Zeroizing<[u8; 32]> = Zeroizing::new(random_array());
    let okm = payload_keys_2(&key[..]);
    let cipher_key: [u8; 32] = okm[..32].try_into().expect("32 bytes");
    let iv: [u8; 16] = okm[64..].try_into().expect("16 bytes");
    let ciphertext = cbc::Encryptor::<Aes256>::new(&cipher_key.into(), &iv.into())
        .encrypt_padded_vec::<Pkcs7>(plaintext);
    let mut key_material = Zeroizing::new(key.to_vec());
    key_material.extend_from_slice(&payload_mac_2(&okm[32..64], &ciphertext));
    (key_material, ciphertext)
}

/// Decrypts an OMEMO 2 payload with the key material from the ratchet.
pub fn open_2(key_material: &[u8], payload: &[u8]) -> Result<Vec<u8>, Error> {
    use cbc::cipher::block_padding::Pkcs7;
    use cbc::cipher::{BlockModeDecrypt as _, KeyIvInit as _};
    if key_material.len() != KEY_MATERIAL_2 {
        return Err(Error::Payload);
    }
    let (key, tag) = key_material.split_at(32);
    let okm = payload_keys_2(key);
    let expected = payload_mac_2(&okm[32..64], payload);
    if expected
        .iter()
        .zip(tag)
        .fold(0, |acc, (a, b)| acc | (a ^ b))
        != 0
    {
        return Err(Error::Payload);
    }
    let cipher_key: [u8; 32] = okm[..32].try_into().expect("32 bytes");
    let iv: [u8; 16] = okm[64..].try_into().expect("16 bytes");
    cbc::Decryptor::<Aes256>::new(&cipher_key.into(), &iv.into())
        .decrypt_padded_vec::<Pkcs7>(payload)
        .map_err(|_| Error::Payload)
}

/// How a shared file is encrypted (XEP-0448 §4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileCipher {
    Aes128Gcm,
    Aes256Gcm,
    /// With PKCS#7 padding. Nothing in it tells whether the data was
    /// changed: the file's hash has to.
    Aes256Cbc,
}

/// What decrypts a shared file.
#[derive(Clone, PartialEq, Eq)]
pub struct FileKey {
    pub cipher: FileCipher,
    pub key: Zeroizing<Vec<u8>>,
    pub iv: Vec<u8>,
}

impl std::fmt::Debug for FileKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileKey")
            .field("cipher", &self.cipher)
            .finish_non_exhaustive()
    }
}

impl FileKey {
    pub fn new(cipher: FileCipher, key: Vec<u8>, iv: Vec<u8>) -> Self {
        Self {
            cipher,
            key: Zeroizing::new(key),
            iv,
        }
    }

    /// The fragment of an `aesgcm://` link (XEP-0454): the IV and the key
    /// in hex.
    pub fn fragment(&self) -> String {
        self.iv
            .iter()
            .chain(self.key.iter())
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// Reads such a fragment, whose IV has 12 or 16 bytes and whose key 32.
    pub fn from_fragment(fragment: &str) -> Result<Self, Error> {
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
        Ok(Self {
            cipher: FileCipher::Aes256Gcm,
            key: Zeroizing::new(key.to_vec()),
            iv: iv.to_vec(),
        })
    }
}

/// Encrypts a file for upload with AES-256-GCM, its tag at the end, as both
/// XEP-0454 and XEP-0448 have it. Returns the data to upload.
pub fn seal_file(plaintext: &[u8]) -> (Vec<u8>, FileKey) {
    let key: Zeroizing<[u8; 32]> = Zeroizing::new(random_array());
    let iv: [u8; 12] = random_array();
    let data = AesGcm::<Aes256, U12>::new(&Array::from(*key))
        .encrypt(&Array::from(iv), plaintext)
        .expect("in-memory encryption does not fail");
    let key = FileKey {
        cipher: FileCipher::Aes256Gcm,
        key: Zeroizing::new(key.to_vec()),
        iv: iv.to_vec(),
    };
    (data, key)
}

/// Decrypts a downloaded file.
pub fn open_file(data: &[u8], key: &FileKey) -> Result<Vec<u8>, Error> {
    use cbc::cipher::block_padding::Pkcs7;
    use cbc::cipher::{BlockModeDecrypt as _, KeyIvInit as _};
    /// AES-GCM with either length of IV in use.
    macro_rules! gcm {
        ($aes:ty) => {{
            let aes_key = Array::try_from(&key.key[..]).map_err(|_| Error::Payload)?;
            match key.iv.len() {
                12 => AesGcm::<$aes, U12>::new(&aes_key).decrypt(
                    &Array::<u8, U12>::try_from(&key.iv[..]).expect("12 bytes"),
                    data,
                ),
                16 => AesGcm::<$aes, U16>::new(&aes_key).decrypt(
                    &Array::<u8, U16>::try_from(&key.iv[..]).expect("16 bytes"),
                    data,
                ),
                _ => return Err(Error::Payload),
            }
            .map_err(|_| Error::Payload)
        }};
    }
    match key.cipher {
        FileCipher::Aes128Gcm => gcm!(Aes128),
        FileCipher::Aes256Gcm => gcm!(Aes256),
        FileCipher::Aes256Cbc => cbc::Decryptor::<Aes256>::new_from_slices(&key.key, &key.iv)
            .map_err(|_| Error::Payload)?
            .decrypt_padded_vec::<Pkcs7>(data)
            .map_err(|_| Error::Payload),
    }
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
    fn omemo_2_payloads_round_trip() {
        let (key_material, ciphertext) = seal_2(b"<envelope/>");
        assert_eq!(key_material.len(), KEY_MATERIAL_2);
        assert_eq!(open_2(&key_material, &ciphertext).unwrap(), b"<envelope/>");
        let mut bad = ciphertext.clone();
        bad[0] ^= 1;
        assert!(open_2(&key_material, &bad).is_err());
        assert!(open_2(&key_material[..32], &ciphertext).is_err());
    }

    #[test]
    fn files_round_trip() {
        let (data, key) = seal_file(b"file contents");
        let fragment = key.fragment();
        assert_eq!(fragment.len(), 88);
        assert_eq!(FileKey::from_fragment(&fragment).unwrap(), key);
        assert_eq!(open_file(&data, &key).unwrap(), b"file contents");
        assert!(FileKey::from_fragment(&fragment[2..]).is_err());
        assert!(FileKey::from_fragment("zz").is_err());
        let other = seal_file(b"").1;
        assert!(open_file(&data, &other).is_err());
        assert!(!format!("{key:?}").contains(&fragment[24..32]));
    }

    #[test]
    fn files_from_other_ciphers_open() {
        use cbc::cipher::block_padding::Pkcs7;
        use cbc::cipher::{BlockModeEncrypt as _, KeyIvInit as _};
        let data = cbc::Encryptor::<Aes256>::new(&[1; 32].into(), &[2; 16].into())
            .encrypt_padded_vec::<Pkcs7>(b"file contents");
        let key = |cipher, key: &[u8], iv: &[u8]| FileKey {
            cipher,
            key: Zeroizing::new(key.to_vec()),
            iv: iv.to_vec(),
        };
        let cbc = key(FileCipher::Aes256Cbc, &[1; 32], &[2; 16]);
        assert_eq!(open_file(&data, &cbc).unwrap(), b"file contents");
        let data = AesGcm::<Aes128, U12>::new(&Array::from([1; 16]))
            .encrypt(&Array::from([2; 12]), &b"file contents"[..])
            .unwrap();
        let gcm = key(FileCipher::Aes128Gcm, &[1; 16], &[2; 12]);
        assert_eq!(open_file(&data, &gcm).unwrap(), b"file contents");
        // Keys and IVs of the wrong length are refused, not a panic.
        for bad in [
            key(FileCipher::Aes128Gcm, &[1; 32], &[2; 12]),
            key(FileCipher::Aes256Gcm, &[1; 32], &[2; 8]),
            key(FileCipher::Aes256Cbc, &[1; 32], &[2; 12]),
        ] {
            assert!(open_file(&data, &bad).is_err());
        }
    }
}
