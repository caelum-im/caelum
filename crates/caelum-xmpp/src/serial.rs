// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! How types of other crates are written in the files kept of a
//! conversation (see `messages`), for serde's `with`.

/// A file's hash, as its algorithm's name and base64.
pub mod hash {
    use serde::{Deserialize as _, Deserializer, Serialize as _, Serializer};
    use tokio_xmpp::parsers::hashes::{Algo, Hash};

    pub fn serialize<S: Serializer>(hash: &Option<Hash>, s: S) -> Result<S::Ok, S::Error> {
        hash.as_ref()
            .map(|hash| (String::from(hash.algo.clone()), super::encode(&hash.hash)))
            .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Hash>, D::Error> {
        let hash = Option::<(String, String)>::deserialize(d)?;
        Ok(hash.and_then(|(algo, hash)| {
            Some(Hash::new(algo.parse::<Algo>().ok()?, super::decode(&hash)?))
        }))
    }
}

/// What decrypts a file.
pub mod file_key {
    use caelum_omemo::payload::{FileCipher, FileKey};
    use serde::{Deserialize as _, Deserializer, Serialize as _, Serializer};

    pub fn serialize<S: Serializer>(key: &Option<FileKey>, s: S) -> Result<S::Ok, S::Error> {
        key.as_ref()
            .map(|key| {
                let cipher = match key.cipher {
                    FileCipher::Aes128Gcm => "aes-128-gcm",
                    FileCipher::Aes256Gcm => "aes-256-gcm",
                    FileCipher::Aes256Cbc => "aes-256-cbc",
                };
                (cipher, super::encode(&key.key), super::encode(&key.iv))
            })
            .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<FileKey>, D::Error> {
        let key = Option::<(String, String, String)>::deserialize(d)?;
        Ok(key.and_then(|(cipher, key, iv)| {
            Some(FileKey {
                cipher: match cipher.as_str() {
                    "aes-128-gcm" => FileCipher::Aes128Gcm,
                    "aes-256-gcm" => FileCipher::Aes256Gcm,
                    "aes-256-cbc" => FileCipher::Aes256Cbc,
                    _ => return None,
                },
                key: super::decode(&key)?.into(),
                iv: super::decode(&iv)?,
            })
        }))
    }
}

/// A small picture, as base64.
pub mod bytes {
    use std::sync::Arc;

    use serde::{Deserialize as _, Deserializer, Serialize as _, Serializer};

    pub fn serialize<S: Serializer>(bytes: &Option<Arc<Vec<u8>>>, s: S) -> Result<S::Ok, S::Error> {
        bytes.as_ref().map(|b| super::encode(b)).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Arc<Vec<u8>>>, D::Error> {
        let bytes = Option::<String>::deserialize(d)?;
        Ok(bytes.and_then(|b| super::decode(&b)).map(Arc::new))
    }
}

/// An address.
pub mod jid {
    use serde::{Deserialize as _, Deserializer, Serialize as _, Serializer};
    use tokio_xmpp::jid::BareJid;

    pub fn serialize<S: Serializer>(jid: &Option<BareJid>, s: S) -> Result<S::Ok, S::Error> {
        jid.as_ref().map(|jid| jid.as_str()).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<BareJid>, D::Error> {
        let jid = Option::<String>::deserialize(d)?;
        Ok(jid.and_then(|jid| BareJid::new(&jid).ok()))
    }
}

fn encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::prelude::BASE64_STANDARD.encode(bytes)
}

fn decode(text: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    base64::prelude::BASE64_STANDARD.decode(text).ok()
}
