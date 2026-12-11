//! The two protobuf messages of the Signal protocol version 3 wire format
//! (libsignal's `WhisperTextProtocol.proto`), encoded by hand: they are
//! small, flat, and fixed.

use crate::Error;
use crate::keys::PublicKey;

/// The version byte before each message: version 3, and the highest
/// version the sender understands, also 3.
pub const VERSION: u8 = 0x33;
/// The truncated HMAC-SHA256 after a `SignalMessage`.
pub const MAC_LENGTH: usize = 8;

/// `SignalMessage` (OMEMO's `WhisperMessage`, oldmemo's `OMEMOMessage`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalMessage {
    pub ratchet_key: PublicKey,
    pub counter: u32,
    pub previous_counter: u32,
    pub ciphertext: Vec<u8>,
}

/// `PreKeySignalMessage`, which also starts a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreKeySignalMessage {
    pub registration_id: u32,
    pub pre_key_id: Option<u32>,
    pub signed_pre_key_id: u32,
    pub base_key: PublicKey,
    pub identity_key: PublicKey,
    /// A whole serialized `SignalMessage`: version byte, body and MAC.
    pub message: Vec<u8>,
}

impl SignalMessage {
    /// The body without the version byte or MAC.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.ciphertext.len() + 48);
        put_bytes(&mut out, 1, &self.ratchet_key.serialize());
        put_uint(&mut out, 2, self.counter);
        put_uint(&mut out, 3, self.previous_counter);
        put_bytes(&mut out, 4, &self.ciphertext);
        out
    }

    pub fn decode(body: &[u8]) -> Result<Self, Error> {
        let (mut ratchet_key, mut counter, mut previous, mut ciphertext) = (None, None, 0, None);
        for field in Fields(body) {
            match field? {
                (1, Value::Bytes(b)) => ratchet_key = Some(PublicKey::parse(b)?),
                (2, Value::Varint(v)) => counter = Some(to_u32(v)?),
                (3, Value::Varint(v)) => previous = to_u32(v)?,
                (4, Value::Bytes(b)) => ciphertext = Some(b.to_vec()),
                _ => {}
            }
        }
        Ok(Self {
            ratchet_key: ratchet_key.ok_or(Error::InvalidMessage("no ratchet key"))?,
            counter: counter.ok_or(Error::InvalidMessage("no counter"))?,
            previous_counter: previous,
            ciphertext: ciphertext.ok_or(Error::InvalidMessage("no ciphertext"))?,
        })
    }
}

impl PreKeySignalMessage {
    /// The whole message: version byte, then the body.
    pub fn serialize(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.message.len() + 96);
        out.push(VERSION);
        if let Some(id) = self.pre_key_id {
            put_uint(&mut out, 1, id);
        }
        put_bytes(&mut out, 2, &self.base_key.serialize());
        put_bytes(&mut out, 3, &self.identity_key.serialize());
        put_bytes(&mut out, 4, &self.message);
        put_uint(&mut out, 5, self.registration_id);
        put_uint(&mut out, 6, self.signed_pre_key_id);
        out
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        let body = check_version(bytes)?;
        let mut registration_id = 0;
        let (mut pre_key_id, mut signed_pre_key_id, mut base_key, mut identity_key, mut message) =
            (None, None, None, None, None);
        for field in Fields(body) {
            match field? {
                (1, Value::Varint(v)) => pre_key_id = Some(to_u32(v)?),
                (2, Value::Bytes(b)) => base_key = Some(PublicKey::parse(b)?),
                (3, Value::Bytes(b)) => identity_key = Some(PublicKey::parse(b)?),
                (4, Value::Bytes(b)) => message = Some(b.to_vec()),
                (5, Value::Varint(v)) => registration_id = to_u32(v)?,
                (6, Value::Varint(v)) => signed_pre_key_id = Some(to_u32(v)?),
                _ => {}
            }
        }
        Ok(Self {
            registration_id,
            pre_key_id,
            signed_pre_key_id: signed_pre_key_id
                .ok_or(Error::InvalidMessage("no signed pre key id"))?,
            base_key: base_key.ok_or(Error::InvalidMessage("no base key"))?,
            identity_key: identity_key.ok_or(Error::InvalidMessage("no identity key"))?,
            message: message.ok_or(Error::InvalidMessage("no message"))?,
        })
    }
}

/// Skips the version byte, refusing versions other than 3.
pub fn check_version(bytes: &[u8]) -> Result<&[u8], Error> {
    match bytes.split_first() {
        Some((&v, rest)) if v >> 4 == 3 => Ok(rest),
        Some(_) => Err(Error::InvalidMessage("unsupported protocol version")),
        None => Err(Error::InvalidMessage("empty message")),
    }
}

fn to_u32(v: u64) -> Result<u32, Error> {
    u32::try_from(v).map_err(|_| Error::InvalidMessage("number out of range"))
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_uint(out: &mut Vec<u8>, field: u32, v: u32) {
    put_varint(out, u64::from(field << 3));
    put_varint(out, u64::from(v));
}

fn put_bytes(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    put_varint(out, u64::from(field << 3 | 2));
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed,
}

/// Iterates over the fields of a protobuf message.
struct Fields<'a>(&'a [u8]);

impl Fields<'_> {
    fn varint(&mut self) -> Result<u64, Error> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = self
                .0
                .split_first()
                .ok_or(Error::InvalidMessage("truncated number"))?;
            self.0 = rest;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(Error::InvalidMessage("number too long"))
    }

    fn take(&mut self, n: usize) -> Result<&[u8], Error> {
        if n > self.0.len() {
            return Err(Error::InvalidMessage("truncated field"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }
}

impl<'a> Iterator for Fields<'a> {
    type Item = Result<(u64, Value<'a>), Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_empty() {
            return None;
        }
        let field = (|| {
            let key = self.varint()?;
            let value = match key & 7 {
                0 => Value::Varint(self.varint()?),
                1 => {
                    self.take(8)?;
                    Value::Fixed
                }
                2 => {
                    let len = usize::try_from(self.varint()?)
                        .map_err(|_| Error::InvalidMessage("field too long"))?;
                    let start = self.0;
                    self.take(len)?;
                    Value::Bytes(&start[..len])
                }
                5 => {
                    self.take(4)?;
                    Value::Fixed
                }
                _ => return Err(Error::InvalidMessage("unknown wire type")),
            };
            Ok((key >> 3, value))
        })();
        if field.is_err() {
            // Stop after the first error.
            self.0 = &[];
        }
        Some(field)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::KeyPair;

    #[test]
    fn messages_round_trip() {
        let message = SignalMessage {
            ratchet_key: KeyPair::generate().public,
            counter: 300,
            previous_counter: 7,
            ciphertext: vec![9; 48],
        };
        assert_eq!(SignalMessage::decode(&message.encode()).unwrap(), message);

        let prekey = PreKeySignalMessage {
            registration_id: 4242,
            pre_key_id: Some(17),
            signed_pre_key_id: 1,
            base_key: KeyPair::generate().public,
            identity_key: KeyPair::generate().public,
            message: vec![1, 2, 3],
        };
        let bytes = prekey.serialize();
        assert_eq!(bytes[0], VERSION);
        assert_eq!(PreKeySignalMessage::parse(&bytes).unwrap(), prekey);
    }

    #[test]
    fn malformed_input_is_an_error() {
        assert!(SignalMessage::decode(&[0x0a, 0x21, 0x05]).is_err());
        assert!(SignalMessage::decode(&[0x10, 0xff]).is_err());
        assert!(PreKeySignalMessage::parse(&[0x23, 0x08, 0x01]).is_err());
        assert!(PreKeySignalMessage::parse(&[]).is_err());
        // Unknown fields are skipped.
        let message = SignalMessage {
            ratchet_key: KeyPair::generate().public,
            counter: 0,
            previous_counter: 0,
            ciphertext: vec![],
        };
        let mut body = message.encode();
        body.extend_from_slice(&[0x3d, 1, 2, 3, 4]);
        assert_eq!(SignalMessage::decode(&body).unwrap(), message);
    }
}
