// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Curve25519 keys as the Signal protocol uses them: X25519 for key
//! agreement, XEdDSA for signatures, and the one-byte type prefix of the
//! wire format. OMEMO 2 publishes identity keys in their Ed25519 form,
//! which converts to and from the Curve25519 form kept here.

use curve25519_dalek::edwards::{CompressedEdwardsY, EdwardsPoint};
use curve25519_dalek::montgomery::MontgomeryPoint;
use curve25519_dalek::scalar::{Scalar, clamp_integer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::Error;

/// The type byte libsignal puts before every serialized Curve25519 key.
pub const DJB_TYPE: u8 = 0x05;

/// Fills `buf` from the operating system's random source.
pub(crate) fn random(buf: &mut [u8]) {
    // There is no sensible way to go on without randomness.
    getrandom::fill(buf).expect("the operating system has no random source");
}

pub(crate) fn random_array<const N: usize>() -> [u8; N] {
    let mut out = [0; N];
    random(&mut out);
    out
}

/// A Curve25519 (Montgomery) public key.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PublicKey(#[serde(with = "crate::serde_bytes::array")] pub [u8; 32]);

impl std::fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PublicKey({})", &self.fingerprint()[..8])
    }
}

impl PublicKey {
    /// The wire form: the type byte, then the key.
    pub fn serialize(&self) -> [u8; 33] {
        let mut out = [0; 33];
        out[0] = DJB_TYPE;
        out[1..].copy_from_slice(&self.0);
        out
    }

    /// Reads the wire form. A bare 32-byte key is accepted too, as some
    /// clients publish keys without the type byte.
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        let key: &[u8] = match bytes.len() {
            33 if bytes[0] == DJB_TYPE => &bytes[1..],
            32 => bytes,
            _ => return Err(Error::InvalidKey),
        };
        Ok(Self(key.try_into().expect("checked length")))
    }

    /// The key as lowercase hex, which clients show as its fingerprint.
    pub fn fingerprint(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The Ed25519 form of this key with a clear sign bit, as OMEMO 2
    /// publishes our identity key: the key XEdDSA signatures verify with.
    pub fn to_ed25519(&self) -> [u8; 32] {
        MontgomeryPoint(self.0)
            .to_edwards(0)
            .map(|e| e.compress().to_bytes())
            // Only the twist's points have no Edwards form, and no key
            // generated here is one.
            .unwrap_or_default()
    }

    /// The Curve25519 form of an Ed25519 public key, as OMEMO 2 sends
    /// identity keys. Invalid and small-order points are refused.
    pub fn from_ed25519(bytes: &[u8]) -> Result<Self, Error> {
        let bytes: [u8; 32] = bytes.try_into().map_err(|_| Error::InvalidKey)?;
        let point = CompressedEdwardsY(bytes)
            .decompress()
            .filter(|p| !p.is_small_order())
            .ok_or(Error::InvalidKey)?;
        Ok(Self(point.to_montgomery().to_bytes()))
    }

    /// Checks an XEdDSA signature made with the private half of this key.
    ///
    /// The Edwards form of a Montgomery key has two candidates. XEdDSA
    /// always signs with the one whose sign bit is clear, but libsignal's
    /// older signatures (and python-omemo's) carry the sign bit in the top
    /// bit of the signature instead, so the bit is read from there as
    /// libsignal does. Signatures following the XEdDSA paper have it clear.
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        let Ok(signature) = <[u8; 64]>::try_from(signature) else {
            return false;
        };
        let sign = signature[63] >> 7;
        let Some(a) = MontgomeryPoint(self.0).to_edwards(sign) else {
            return false;
        };
        let mut signature = signature;
        signature[63] &= 0x7f;
        verify_edwards(&a, message, &signature)
    }
}

/// Checks an Ed25519 signature (RFC 8032) by an Ed25519 public key, as
/// OMEMO 2 signs signed pre keys.
pub fn verify_ed25519(key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let (Ok(key), Ok(signature)) = (<[u8; 32]>::try_from(key), <[u8; 64]>::try_from(signature))
    else {
        return false;
    };
    match CompressedEdwardsY(key).decompress() {
        Some(a) => verify_edwards(&a, message, &signature),
        None => false,
    }
}

fn verify_edwards(a: &EdwardsPoint, message: &[u8], signature: &[u8; 64]) -> bool {
    let a_bytes = a.compress().to_bytes();
    let r_bytes: [u8; 32] = signature[..32].try_into().expect("32 bytes");
    let s_bytes: [u8; 32] = signature[32..].try_into().expect("32 bytes");
    let Some(s) = Option::<Scalar>::from(Scalar::from_canonical_bytes(s_bytes)) else {
        return false;
    };
    // Reject a non-canonical or small-order R, as Ed25519 does.
    let Some(r) = CompressedEdwardsY(r_bytes).decompress() else {
        return false;
    };
    if r.is_small_order() || a.is_small_order() {
        return false;
    }
    let h = Scalar::from_bytes_mod_order_wide(
        &Sha512::new()
            .chain_update(r_bytes)
            .chain_update(a_bytes)
            .chain_update(message)
            .finalize()
            .into(),
    );
    // R == sB - hA
    let check = EdwardsPoint::vartime_double_scalar_mul_basepoint(&-h, a, &s);
    check.compress().to_bytes() == r_bytes
}

/// A Curve25519 key pair. The private half is wiped when dropped.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct KeyPair {
    #[zeroize(skip)]
    pub public: PublicKey,
    #[serde(with = "crate::serde_bytes::array")]
    secret: [u8; 32],
}

impl std::fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyPair")
            .field("public", &self.public)
            .finish_non_exhaustive()
    }
}

impl KeyPair {
    pub fn generate() -> Self {
        Self::from_secret(random_array())
    }

    pub fn from_secret(secret: [u8; 32]) -> Self {
        let public = x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(secret));
        Self {
            public: PublicKey(public.to_bytes()),
            secret,
        }
    }

    /// X25519 with `their` key. A result that does not depend on our
    /// private key (a small-order public key) is refused.
    pub fn dh(&self, their: &PublicKey) -> Result<[u8; 32], Error> {
        let shared = x25519_dalek::StaticSecret::from(self.secret)
            .diffie_hellman(&x25519_dalek::PublicKey::from(their.0));
        if !shared.was_contributory() {
            return Err(Error::InvalidKey);
        }
        Ok(shared.to_bytes())
    }

    /// An XEdDSA signature (Perrin, "The XEdDSA and VXEdDSA Signature
    /// Schemes", 2016), which any Signal client verifies with the public key.
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        // calculate_key_pair: the Edwards key with a clear sign bit, and the
        // private scalar that goes with it.
        let k = Scalar::from_bytes_mod_order(clamp_integer(self.secret));
        let e = EdwardsPoint::mul_base(&k);
        let mut a_bytes = e.compress().to_bytes();
        let a = if a_bytes[31] & 0x80 != 0 { -k } else { k };
        a_bytes[31] &= 0x7f;

        let nonce: [u8; 64] = random_array();
        // hash_1: SHA-512 with the 32-byte prefix 0xFE, 0xFF × 31.
        let mut prefix = [0xff; 32];
        prefix[0] = 0xfe;
        let r = Scalar::from_bytes_mod_order_wide(
            &Sha512::new()
                .chain_update(prefix)
                .chain_update(a.to_bytes())
                .chain_update(message)
                .chain_update(nonce)
                .finalize()
                .into(),
        );
        let r_point = EdwardsPoint::mul_base(&r).compress().to_bytes();
        let h = Scalar::from_bytes_mod_order_wide(
            &Sha512::new()
                .chain_update(r_point)
                .chain_update(a_bytes)
                .chain_update(message)
                .finalize()
                .into(),
        );
        let s = r + h * a;
        let mut signature = [0; 64];
        signature[..32].copy_from_slice(&r_point);
        signature[32..].copy_from_slice(&s.to_bytes());
        signature
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_verify_and_reject_tampering() {
        for _ in 0..32 {
            let pair = KeyPair::generate();
            let signature = pair.sign(b"signed pre key");
            assert!(pair.public.verify(b"signed pre key", &signature));
            assert!(!pair.public.verify(b"signed pre kez", &signature));
            let mut bad = signature;
            bad[5] ^= 1;
            assert!(!pair.public.verify(b"signed pre key", &bad));
            let other = KeyPair::generate();
            assert!(!other.public.verify(b"signed pre key", &signature));
        }
    }

    #[test]
    fn key_agreement_matches_both_ways() {
        let a = KeyPair::generate();
        let b = KeyPair::generate();
        assert_eq!(a.dh(&b.public).unwrap(), b.dh(&a.public).unwrap());
        // The all-zero point is small order.
        assert!(a.dh(&PublicKey([0; 32])).is_err());
    }

    #[test]
    fn keys_round_trip_through_the_wire_form() {
        let key = KeyPair::generate().public;
        assert_eq!(PublicKey::parse(&key.serialize()).unwrap(), key);
        assert_eq!(PublicKey::parse(&key.0).unwrap(), key);
        assert!(PublicKey::parse(&key.serialize()[1..20]).is_err());
        let mut wrong_type = key.serialize();
        wrong_type[0] = 0x06;
        assert!(PublicKey::parse(&wrong_type).is_err());
    }
}
