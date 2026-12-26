// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! STUN messages (RFC 8489) as far as finding out this device's public
//! address and using a TURN server (RFC 8656) take. The connectivity checks
//! between the two sides of a call are str0m's.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use hmac::{Hmac, KeyInit as _, Mac as _};
use sha1::Sha1;

const MAGIC: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];
const HEADER: usize = 20;
/// What the checksum is mixed with, so that it differs from others.
const FINGERPRINT_MIX: u32 = 0x5354_554e;

pub const BINDING: u16 = 0x001;
pub const ALLOCATE: u16 = 0x003;
pub const REFRESH: u16 = 0x004;
pub const SEND: u16 = 0x006;
pub const DATA: u16 = 0x007;
pub const CREATE_PERMISSION: u16 = 0x008;
pub const CHANNEL_BIND: u16 = 0x009;

pub const MAPPED_ADDRESS: u16 = 0x0001;
pub const USERNAME: u16 = 0x0006;
const MESSAGE_INTEGRITY: u16 = 0x0008;
pub const ERROR_CODE: u16 = 0x0009;
pub const CHANNEL_NUMBER: u16 = 0x000c;
pub const LIFETIME: u16 = 0x000d;
pub const XOR_PEER_ADDRESS: u16 = 0x0012;
pub const DATA_ATTRIBUTE: u16 = 0x0013;
pub const REALM: u16 = 0x0014;
pub const NONCE: u16 = 0x0015;
pub const XOR_RELAYED_ADDRESS: u16 = 0x0016;
pub const REQUESTED_TRANSPORT: u16 = 0x0019;
pub const XOR_MAPPED_ADDRESS: u16 = 0x0020;
const FINGERPRINT: u16 = 0x8028;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Request,
    Indication,
    Success,
    Error,
}

/// What an answer is matched to its request by.
pub type Transaction = [u8; 12];

pub fn transaction() -> Transaction {
    let mut id = [0; 12];
    // Without randomness nothing else of a call would work either.
    getrandom::fill(&mut id).expect("the system has randomness");
    id
}

/// Whether a datagram is STUN rather than something else on the same port.
pub fn is_stun(data: &[u8]) -> bool {
    data.len() >= HEADER && data[0] < 4 && data[4..8] == MAGIC
}

/// A message being written.
pub struct Builder(Vec<u8>);

impl Builder {
    pub fn new(method: u16, class: Class, transaction: &Transaction) -> Self {
        let class = match class {
            Class::Request => 0x000,
            Class::Indication => 0x010,
            Class::Success => 0x100,
            Class::Error => 0x110,
        };
        // The class's bits sit between those of the method.
        let method = (method & 0x000f) | ((method & 0x0070) << 1) | ((method & 0x0f80) << 2);
        let mut bytes = Vec::with_capacity(128);
        bytes.extend_from_slice(&(method | class).to_be_bytes());
        bytes.extend_from_slice(&[0, 0]);
        bytes.extend_from_slice(&MAGIC);
        bytes.extend_from_slice(transaction);
        Self(bytes)
    }

    pub fn attribute(mut self, kind: u16, value: &[u8]) -> Self {
        self.push(kind, value);
        self
    }

    pub fn address(self, kind: u16, address: SocketAddr) -> Self {
        let mut value = vec![0, if address.is_ipv4() { 1 } else { 2 }];
        value.extend_from_slice(&address.port().to_be_bytes());
        match address.ip() {
            IpAddr::V4(ip) => value.extend_from_slice(&ip.octets()),
            IpAddr::V6(ip) => value.extend_from_slice(&ip.octets()),
        }
        mask(&mut value, &self.0[4..HEADER]);
        self.attribute(kind, &value)
    }

    fn push(&mut self, kind: u16, value: &[u8]) {
        self.0.extend_from_slice(&kind.to_be_bytes());
        self.0
            .extend_from_slice(&(value.len() as u16).to_be_bytes());
        self.0.extend_from_slice(value);
        self.0.resize(self.0.len().next_multiple_of(4), 0);
    }

    /// Says how long the message is with `more` bytes to come.
    fn set_length(&mut self, more: usize) {
        let length = (self.0.len() - HEADER + more) as u16;
        self.0[2..4].copy_from_slice(&length.to_be_bytes());
    }

    /// The message, signed with `key` if there is one.
    pub fn build(mut self, key: Option<&[u8]>) -> Vec<u8> {
        if let Some(key) = key {
            self.set_length(24);
            let signature = sign(key, &[&self.0]);
            self.push(MESSAGE_INTEGRITY, &signature);
        }
        self.set_length(8);
        let checksum = crc32fast::hash(&self.0) ^ FINGERPRINT_MIX;
        self.push(FINGERPRINT, &checksum.to_be_bytes());
        self.0
    }
}

fn sign(key: &[u8], parts: &[&[u8]]) -> [u8; 20] {
    let mut mac = Hmac::<Sha1>::new_from_slice(key).expect("HMAC takes keys of any length");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

/// Addresses go mixed with the header, as some routers rewrite addresses
/// they find in what passes through.
fn mask(value: &mut [u8], header: &[u8]) {
    value[2] ^= header[0];
    value[3] ^= header[1];
    for (byte, mask) in value[4..].iter_mut().zip(header) {
        *byte ^= mask;
    }
}

/// A message that arrived.
#[derive(Debug)]
pub struct Message<'a> {
    pub method: u16,
    pub class: Class,
    pub transaction: Transaction,
    whole: &'a [u8],
    attributes: Vec<(u16, &'a [u8])>,
    /// Where the signature starts.
    signature: Option<usize>,
}

impl<'a> Message<'a> {
    /// Reads a message, or gives `None` where it is damaged.
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if !is_stun(data) {
            return None;
        }
        let kind = u16::from_be_bytes([data[0], data[1]]);
        let length = usize::from(u16::from_be_bytes([data[2], data[3]]));
        let whole = data.get(..HEADER + length)?;
        let class = match kind & 0x110 {
            0x000 => Class::Request,
            0x010 => Class::Indication,
            0x100 => Class::Success,
            _ => Class::Error,
        };
        let method = (kind & 0x000f) | ((kind >> 1) & 0x0070) | ((kind >> 2) & 0x0f80);
        let mut attributes = Vec::new();
        let mut signature = None;
        let mut at = HEADER;
        while at < whole.len() {
            let head = whole.get(at..at + 4)?;
            let kind = u16::from_be_bytes([head[0], head[1]]);
            let length = usize::from(u16::from_be_bytes([head[2], head[3]]));
            let value = whole.get(at + 4..at + 4 + length)?;
            if kind == MESSAGE_INTEGRITY {
                signature = Some(at);
            }
            // What follows the signature is not covered by it.
            if signature.is_none() || kind == MESSAGE_INTEGRITY {
                attributes.push((kind, value));
            }
            at += 4 + length.next_multiple_of(4);
        }
        Some(Self {
            method,
            class,
            transaction: data[8..HEADER].try_into().ok()?,
            whole,
            attributes,
            signature,
        })
    }

    pub fn attribute(&self, kind: u16) -> Option<&'a [u8]> {
        self.attributes
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, value)| *value)
    }

    pub fn address(&self, kind: u16) -> Option<SocketAddr> {
        let mut value = self.attribute(kind)?.to_vec();
        if value.len() < 8 {
            return None;
        }
        if kind != MAPPED_ADDRESS {
            mask(&mut value, &self.whole[4..HEADER]);
        }
        let port = u16::from_be_bytes([value[2], value[3]]);
        let ip = match (value[1], value.len()) {
            (1, 8) => Ipv4Addr::from(<[u8; 4]>::try_from(&value[4..]).ok()?).into(),
            (2, 20) => Ipv6Addr::from(<[u8; 16]>::try_from(&value[4..]).ok()?).into(),
            _ => return None,
        };
        Some(SocketAddr::new(ip, port))
    }

    pub fn number(&self, kind: u16) -> Option<u32> {
        Some(u32::from_be_bytes(self.attribute(kind)?.try_into().ok()?))
    }

    /// The error's number, such as 401, and what the server says of it.
    pub fn error(&self) -> Option<(u16, String)> {
        let value = self.attribute(ERROR_CODE)?;
        let (class, number) = (value.get(2)? & 7, value.get(3)?);
        let text = String::from_utf8_lossy(&value[4..]).into_owned();
        Some((u16::from(class) * 100 + u16::from(*number), text))
    }

    /// Whether someone who knows `key` wrote it.
    pub fn is_signed(&self, key: &[u8]) -> bool {
        let Some((at, given)) = self
            .signature
            .zip(self.attribute(MESSAGE_INTEGRITY))
            .filter(|(_, given)| given.len() == 20)
        else {
            return false;
        };
        // Signed as if nothing followed the signature.
        let length = ((at + 24 - HEADER) as u16).to_be_bytes();
        let expected = sign(key, &[&self.whole[..2], &length, &self.whole[4..at]]);
        expected
            .iter()
            .zip(given)
            .fold(0, |differ, (a, b)| differ | (a ^ b))
            == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hex: &str) -> Vec<u8> {
        hex.split_whitespace()
            .map(|b| u8::from_str_radix(b, 16).unwrap())
            .collect()
    }

    /// The IPv4 response of RFC 5769 §2.2.
    #[test]
    fn reads_the_example_of_the_rfc() {
        let data = bytes(
            "01 01 00 3c 21 12 a4 42 b7 e7 a7 01 bc 34 d6 86 fa 87 df ae \
             80 22 00 0b 74 65 73 74 20 76 65 63 74 6f 72 20 \
             00 20 00 08 00 01 a1 47 e1 12 a6 43 \
             00 08 00 14 2b 91 f5 99 fd 9e 90 c3 8c 74 89 f9 2a f9 ba 53 f0 6b e7 d7 \
             80 28 00 04 c0 7d 4c 96",
        );
        let message = Message::parse(&data).unwrap();
        assert_eq!((message.method, message.class), (BINDING, Class::Success));
        assert_eq!(
            message.address(XOR_MAPPED_ADDRESS),
            Some("192.0.2.1:32853".parse().unwrap())
        );
        assert!(message.is_signed(b"VOkJxbRl1RmTxUk/WvJxBt"));
        assert!(!message.is_signed(b"another"));
    }

    #[test]
    fn what_is_written_reads_back() {
        let id = transaction();
        for address in ["203.0.113.9:4000", "[2001:db8::7]:65000"] {
            let address = address.parse().unwrap();
            for method in [ALLOCATE, CHANNEL_BIND, DATA] {
                let data = Builder::new(method, Class::Indication, &id)
                    .address(XOR_PEER_ADDRESS, address)
                    .attribute(DATA_ATTRIBUTE, b"hello")
                    .build(Some(b"key"));
                let message = Message::parse(&data).unwrap();
                assert_eq!((message.method, message.class), (method, Class::Indication));
                assert_eq!(message.transaction, id);
                assert_eq!(message.address(XOR_PEER_ADDRESS), Some(address));
                assert_eq!(message.attribute(DATA_ATTRIBUTE), Some(&b"hello"[..]));
                assert!(message.is_signed(b"key"));
                let end = data.len() - 4;
                let checksum = crc32fast::hash(&data[..end - 4]) ^ FINGERPRINT_MIX;
                assert_eq!(data[end..], checksum.to_be_bytes());
            }
        }
    }

    #[test]
    fn damaged_messages_are_refused() {
        let data = Builder::new(ALLOCATE, Class::Error, &transaction())
            .attribute(ERROR_CODE, b"\0\0\x04\x01Unauthorized")
            .build(None);
        let message = Message::parse(&data).unwrap();
        assert_eq!(message.error(), Some((401, "Unauthorized".into())));
        for end in 0..data.len() {
            assert!(Message::parse(&data[..end]).is_none(), "{end}");
        }
        let mut longer = data.clone();
        longer[HEADER + 3] = 0xff;
        assert!(Message::parse(&longer).is_none());
    }
}
