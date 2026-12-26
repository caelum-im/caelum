// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! X3DH session setup and the Double Ratchet, as libsignal version 3
//! implements them (`RatchetingSession`, `SessionCipher`, `SessionRecord`),
//! which is what legacy OMEMO clients speak, and as OMEMO 2 (XEP-0384 §4)
//! specifies them. The two differ only in their KDF labels, in how a
//! message is framed and authenticated, and in the identity keys' form.

use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockModeDecrypt as _, BlockModeEncrypt as _, KeyIvInit as _};
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit as _, Mac as _};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::keys::{KeyPair, PublicKey};
use crate::proto::{
    self, AuthenticatedMessage, KeyExchange, MAC_LENGTH, MAC_LENGTH_2, OmemoMessage,
    PreKeySignalMessage, SignalMessage, VERSION,
};
use crate::{Error, Version};

/// How far ahead of the newest message a counter may jump.
const MAX_JUMP: u32 = 2000;
/// Message keys kept per receiving chain for messages that arrive late.
const MAX_SKIPPED_KEYS: usize = 2000;
/// Receiving chains kept per session, newest last.
const MAX_RECEIVER_CHAINS: usize = 5;
/// Earlier sessions with a device kept to decrypt messages still under way.
const MAX_PREVIOUS_SESSIONS: usize = 40;

type HmacSha256 = Hmac<Sha256>;

fn hkdf<const N: usize>(salt: &[u8], ikm: &[u8], info: &[u8]) -> [u8; N] {
    let mut out = [0; N];
    Hkdf::<Sha256>::new(Some(salt), ikm)
        .expand(info, &mut out)
        .expect("a valid HKDF length");
    out
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC takes any key length");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

fn split(bytes: [u8; 64]) -> ([u8; 32], [u8; 32]) {
    let mut a = [0; 32];
    let mut b = [0; 32];
    a.copy_from_slice(&bytes[..32]);
    b.copy_from_slice(&bytes[32..]);
    (a, b)
}

/// One step of the root chain: a new root key and a new chain key.
fn root_step(root: &[u8; 32], shared: &[u8; 32], version: Version) -> ([u8; 32], ChainKey) {
    let info: &[u8] = match version {
        Version::Legacy => b"WhisperRatchet",
        Version::Two => b"OMEMO Root Chain",
    };
    let (root, chain) = split(hkdf(root, shared, info));
    (
        root,
        ChainKey {
            key: chain,
            index: 0,
        },
    )
}

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
struct ChainKey {
    #[serde(with = "crate::serde_bytes::array")]
    key: [u8; 32],
    index: u32,
}

impl ChainKey {
    fn message_keys(&self, version: Version) -> MessageKeys {
        let seed = hmac(&self.key, &[&[1]]);
        let info: &[u8] = match version {
            Version::Legacy => b"WhisperMessageKeys",
            Version::Two => b"OMEMO Message Key Material",
        };
        let okm: [u8; 80] = hkdf(&[0; 32], &seed, info);
        let mut keys = MessageKeys {
            cipher: [0; 32],
            mac: [0; 32],
            iv: [0; 16],
            counter: self.index,
        };
        keys.cipher.copy_from_slice(&okm[..32]);
        keys.mac.copy_from_slice(&okm[32..64]);
        keys.iv.copy_from_slice(&okm[64..]);
        keys
    }

    fn next(&self) -> ChainKey {
        ChainKey {
            key: hmac(&self.key, &[&[2]]),
            index: self.index + 1,
        }
    }
}

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
struct MessageKeys {
    #[serde(with = "crate::serde_bytes::array")]
    cipher: [u8; 32],
    #[serde(with = "crate::serde_bytes::array")]
    mac: [u8; 32],
    #[serde(with = "crate::serde_bytes::array")]
    iv: [u8; 16],
    counter: u32,
}

#[derive(Clone, Serialize, Deserialize)]
struct ReceiverChain {
    ratchet_key: PublicKey,
    chain_key: ChainKey,
    /// Keys of messages skipped over, oldest first.
    skipped: Vec<MessageKeys>,
}

/// What an initiated session sends along until the other side answers, so
/// it can build the session too.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct PendingPreKey {
    pre_key_id: Option<u32>,
    signed_pre_key_id: u32,
    base_key: PublicKey,
}

/// One Double Ratchet session with one device.
#[derive(Clone, Serialize, Deserialize)]
pub struct SessionState {
    #[serde(default)]
    version: Version,
    /// OMEMO 2: the initiator's and then the responder's identity key in
    /// their Ed25519 form, which every message's MAC covers.
    #[serde(default, with = "crate::serde_bytes::vec")]
    associated_data: Vec<u8>,
    local_identity: PublicKey,
    pub(crate) remote_identity: PublicKey,
    local_registration_id: u32,
    #[serde(with = "crate::serde_bytes::array")]
    root_key: [u8; 32],
    sender_ratchet: KeyPair,
    sender_chain: ChainKey,
    previous_counter: u32,
    receiver_chains: Vec<ReceiverChain>,
    pending_pre_key: Option<PendingPreKey>,
    /// The initiator's base key, which names the session in repeated
    /// pre-key messages.
    base_key: PublicKey,
}

impl Drop for SessionState {
    fn drop(&mut self) {
        self.root_key.zeroize();
    }
}

/// The parts of a device's bundle a session starts from.
pub struct RemoteBundle {
    pub version: Version,
    pub identity: PublicKey,
    /// The identity key as an OMEMO 2 bundle has it.
    pub identity_ed25519: Option<[u8; 32]>,
    pub signed_pre_key_id: u32,
    pub signed_pre_key: PublicKey,
    pub pre_key: Option<(u32, PublicKey)>,
}

/// The parts of our own keys an incoming session needs.
pub struct LocalKeys<'a> {
    pub identity: &'a KeyPair,
    pub registration_id: u32,
}

/// The X3DH secret: the root key, and (in legacy OMEMO) the first chain
/// key. OMEMO 2 derives only the root key, which is the same first 32
/// bytes of the HKDF output.
fn x3dh(parts: &[[u8; 32]], version: Version) -> ([u8; 32], [u8; 32]) {
    let mut secret = Vec::with_capacity(32 * (parts.len() + 1));
    secret.extend_from_slice(&[0xff; 32]);
    for part in parts {
        secret.extend_from_slice(part);
    }
    let info: &[u8] = match version {
        Version::Legacy => b"WhisperText",
        Version::Two => b"OMEMO X3DH",
    };
    let out = split(hkdf(&[0; 32], &secret, info));
    secret.zeroize();
    out
}

/// What starts a session: a pre-key message (legacy) or a key exchange
/// (OMEMO 2).
pub(crate) struct Initiation {
    pre_key_id: Option<u32>,
    signed_pre_key_id: u32,
    base_key: PublicKey,
    identity_key: PublicKey,
    /// OMEMO 2: the identity key as sent, in its Ed25519 form.
    identity_ed25519: Option<[u8; 32]>,
    /// The ratchet message it carries.
    pub(crate) message: Vec<u8>,
}

impl Initiation {
    pub(crate) fn parse(version: Version, bytes: &[u8]) -> Result<Self, Error> {
        Ok(match version {
            Version::Legacy => {
                let m = PreKeySignalMessage::parse(bytes)?;
                Self {
                    pre_key_id: m.pre_key_id,
                    signed_pre_key_id: m.signed_pre_key_id,
                    base_key: m.base_key,
                    identity_key: m.identity_key,
                    identity_ed25519: None,
                    message: m.message,
                }
            }
            Version::Two => {
                let k = KeyExchange::decode(bytes)?;
                Self {
                    pre_key_id: Some(k.pk_id),
                    signed_pre_key_id: k.spk_id,
                    base_key: k.ek,
                    identity_key: PublicKey::from_ed25519(&k.ik)?,
                    identity_ed25519: Some(k.ik),
                    message: k.message,
                }
            }
        })
    }
}

/// OMEMO 2's associated data: both identity keys in their Ed25519 form,
/// the initiator's first.
fn associated_data(initiator: [u8; 32], responder: [u8; 32]) -> Vec<u8> {
    let mut ad = initiator.to_vec();
    ad.extend_from_slice(&responder);
    ad
}

impl SessionState {
    /// Starts a session from another device's bundle (X3DH, initiator).
    pub fn initiate(local: &LocalKeys, bundle: &RemoteBundle) -> Result<Self, Error> {
        let version = bundle.version;
        let associated_data = match version {
            Version::Legacy => Vec::new(),
            Version::Two => {
                if bundle.pre_key.is_none() {
                    return Err(Error::NoPreKeys);
                }
                let theirs = bundle.identity_ed25519.ok_or(Error::InvalidKey)?;
                associated_data(local.identity.public.to_ed25519(), theirs)
            }
        };
        let base = KeyPair::generate();
        let mut parts = vec![
            local.identity.dh(&bundle.signed_pre_key)?,
            base.dh(&bundle.identity)?,
            base.dh(&bundle.signed_pre_key)?,
        ];
        if let Some((_, pre_key)) = &bundle.pre_key {
            parts.push(base.dh(pre_key)?);
        }
        let (root, chain) = x3dh(&parts, version);
        parts.zeroize();
        let sender_ratchet = KeyPair::generate();
        let (root, sender_chain) =
            root_step(&root, &sender_ratchet.dh(&bundle.signed_pre_key)?, version);
        // libsignal keeps a receiving chain for the signed pre key; the
        // Double Ratchet of OMEMO 2 has none until the first answer.
        let receiver_chains = match version {
            Version::Legacy => vec![ReceiverChain {
                ratchet_key: bundle.signed_pre_key,
                chain_key: ChainKey {
                    key: chain,
                    index: 0,
                },
                skipped: Vec::new(),
            }],
            Version::Two => Vec::new(),
        };
        Ok(Self {
            version,
            associated_data,
            local_identity: local.identity.public,
            remote_identity: bundle.identity,
            local_registration_id: local.registration_id,
            root_key: root,
            sender_ratchet,
            sender_chain,
            previous_counter: 0,
            receiver_chains,
            pending_pre_key: Some(PendingPreKey {
                pre_key_id: bundle.pre_key.as_ref().map(|(id, _)| *id),
                signed_pre_key_id: bundle.signed_pre_key_id,
                base_key: base.public,
            }),
            base_key: base.public,
        })
    }

    /// Starts a session from a pre-key message or key exchange (X3DH,
    /// responder).
    fn respond(
        version: Version,
        local: &LocalKeys,
        signed_pre_key: &KeyPair,
        pre_key: Option<&KeyPair>,
        message: &Initiation,
    ) -> Result<Self, Error> {
        let associated_data = match message.identity_ed25519 {
            Some(theirs) => associated_data(theirs, local.identity.public.to_ed25519()),
            None => Vec::new(),
        };
        let mut parts = vec![
            signed_pre_key.dh(&message.identity_key)?,
            local.identity.dh(&message.base_key)?,
            signed_pre_key.dh(&message.base_key)?,
        ];
        if let Some(pre_key) = pre_key {
            parts.push(pre_key.dh(&message.base_key)?);
        }
        let (root, chain) = x3dh(&parts, version);
        parts.zeroize();
        Ok(Self {
            version,
            associated_data,
            local_identity: local.identity.public,
            remote_identity: message.identity_key,
            local_registration_id: local.registration_id,
            root_key: root,
            sender_ratchet: signed_pre_key.clone(),
            sender_chain: ChainKey {
                key: chain,
                index: 0,
            },
            previous_counter: 0,
            receiver_chains: Vec::new(),
            pending_pre_key: None,
            base_key: message.base_key,
        })
    }

    /// Encrypts `plaintext`. Returns the serialized message and whether it
    /// is a pre-key message.
    pub fn encrypt(&mut self, plaintext: &[u8]) -> (Vec<u8>, bool) {
        match self.version {
            Version::Legacy => self.encrypt_legacy(plaintext),
            Version::Two => self.encrypt_2(plaintext),
        }
    }

    fn encrypt_2(&mut self, plaintext: &[u8]) -> (Vec<u8>, bool) {
        let keys = self.sender_chain.message_keys(Version::Two);
        let ciphertext = cbc::Encryptor::<aes::Aes256>::new(&keys.cipher.into(), &keys.iv.into())
            .encrypt_padded_vec::<Pkcs7>(plaintext);
        let message = OmemoMessage {
            n: self.sender_chain.index,
            pn: self.previous_counter,
            dh_pub: self.sender_ratchet.public,
            ciphertext,
        }
        .encode();
        let mac = hmac(&keys.mac, &[&self.associated_data, &message]);
        let authenticated = AuthenticatedMessage {
            mac: mac[..MAC_LENGTH_2].to_vec(),
            message,
        }
        .encode();
        self.sender_chain = self.sender_chain.next();
        match &self.pending_pre_key {
            Some(pending) => {
                let mut ik = [0; 32];
                ik.copy_from_slice(&self.associated_data[..32]);
                (
                    KeyExchange {
                        pk_id: pending.pre_key_id.unwrap_or_default(),
                        spk_id: pending.signed_pre_key_id,
                        ik,
                        ek: pending.base_key,
                        message: authenticated,
                    }
                    .encode(),
                    true,
                )
            }
            None => (authenticated, false),
        }
    }

    fn encrypt_legacy(&mut self, plaintext: &[u8]) -> (Vec<u8>, bool) {
        let keys = self.sender_chain.message_keys(Version::Legacy);
        let ciphertext = cbc::Encryptor::<aes::Aes256>::new(&keys.cipher.into(), &keys.iv.into())
            .encrypt_padded_vec::<Pkcs7>(plaintext);
        let mut message = vec![VERSION];
        message.extend(
            SignalMessage {
                ratchet_key: self.sender_ratchet.public,
                counter: self.sender_chain.index,
                previous_counter: self.previous_counter,
                ciphertext,
            }
            .encode(),
        );
        let mac = hmac(
            &keys.mac,
            &[
                &self.local_identity.serialize(),
                &self.remote_identity.serialize(),
                &message,
            ],
        );
        message.extend_from_slice(&mac[..MAC_LENGTH]);
        self.sender_chain = self.sender_chain.next();

        match &self.pending_pre_key {
            Some(pending) => (
                PreKeySignalMessage {
                    registration_id: self.local_registration_id,
                    pre_key_id: pending.pre_key_id,
                    signed_pre_key_id: pending.signed_pre_key_id,
                    base_key: pending.base_key,
                    identity_key: self.local_identity,
                    message,
                }
                .serialize(),
                true,
            ),
            None => (message, false),
        }
    }

    /// Decrypts a serialized `SignalMessage` (legacy) or
    /// `OMEMOAuthenticatedMessage` (OMEMO 2). Changes the state only when
    /// decryption succeeds.
    fn decrypt(&mut self, bytes: &[u8]) -> Result<Vec<u8>, Error> {
        match self.version {
            Version::Legacy => self.decrypt_legacy(bytes),
            Version::Two => self.decrypt_2(bytes),
        }
    }

    fn decrypt_2(&mut self, bytes: &[u8]) -> Result<Vec<u8>, Error> {
        let authenticated = AuthenticatedMessage::decode(bytes)?;
        let message = OmemoMessage::decode(&authenticated.message)?;
        let mut next = self.clone();
        let chain = next.receiver_chain(&message.dh_pub)?;
        let keys = next.receiver_chains[chain].message_keys(message.n, Version::Two)?;
        let mac = hmac(&keys.mac, &[&next.associated_data, &authenticated.message]);
        if !constant_time_eq(&mac[..MAC_LENGTH_2], &authenticated.mac) {
            return Err(Error::BadMac);
        }
        let plaintext = cbc::Decryptor::<aes::Aes256>::new(&keys.cipher.into(), &keys.iv.into())
            .decrypt_padded_vec::<Pkcs7>(&message.ciphertext)
            .map_err(|_| Error::InvalidMessage("bad padding"))?;
        next.pending_pre_key = None;
        *self = next;
        Ok(plaintext)
    }

    fn decrypt_legacy(&mut self, bytes: &[u8]) -> Result<Vec<u8>, Error> {
        if bytes.len() < 1 + MAC_LENGTH {
            return Err(Error::InvalidMessage("message too short"));
        }
        let (signed, their_mac) = bytes.split_at(bytes.len() - MAC_LENGTH);
        let message = SignalMessage::decode(proto::check_version(signed)?)?;

        let mut next = self.clone();
        let chain = next.receiver_chain(&message.ratchet_key)?;
        let keys = next.receiver_chains[chain].message_keys(message.counter, Version::Legacy)?;
        let mac = hmac(
            &keys.mac,
            &[
                &next.remote_identity.serialize(),
                &next.local_identity.serialize(),
                signed,
            ],
        );
        if !constant_time_eq(&mac[..MAC_LENGTH], their_mac) {
            return Err(Error::BadMac);
        }
        let plaintext = cbc::Decryptor::<aes::Aes256>::new(&keys.cipher.into(), &keys.iv.into())
            .decrypt_padded_vec::<Pkcs7>(&message.ciphertext)
            .map_err(|_| Error::InvalidMessage("bad padding"))?;
        // An answer means the other side has the session.
        next.pending_pre_key = None;
        *self = next;
        Ok(plaintext)
    }

    /// The index of the receiving chain for `ratchet_key`, stepping the
    /// ratchet when the key is new.
    fn receiver_chain(&mut self, ratchet_key: &PublicKey) -> Result<usize, Error> {
        if let Some(i) = self
            .receiver_chains
            .iter()
            .position(|c| c.ratchet_key == *ratchet_key)
        {
            return Ok(i);
        }
        let version = self.version;
        let (root, receiving) = root_step(
            &self.root_key,
            &self.sender_ratchet.dh(ratchet_key)?,
            version,
        );
        let ratchet = KeyPair::generate();
        let (root, sending) = root_step(&root, &ratchet.dh(ratchet_key)?, version);
        self.root_key = root;
        self.receiver_chains.push(ReceiverChain {
            ratchet_key: *ratchet_key,
            chain_key: receiving,
            skipped: Vec::new(),
        });
        if self.receiver_chains.len() > MAX_RECEIVER_CHAINS {
            self.receiver_chains.remove(0);
        }
        // The number of messages in the previous sending chain, as the
        // Double Ratchet specifies; libsignal ignores it when receiving.
        self.previous_counter = self.sender_chain.index;
        self.sender_ratchet = ratchet;
        self.sender_chain = sending;
        Ok(self.receiver_chains.len() - 1)
    }
}

impl ReceiverChain {
    fn message_keys(&mut self, counter: u32, version: Version) -> Result<MessageKeys, Error> {
        if counter < self.chain_key.index {
            let i = self
                .skipped
                .iter()
                .position(|k| k.counter == counter)
                .ok_or(Error::Duplicate)?;
            return Ok(self.skipped.remove(i));
        }
        if counter - self.chain_key.index > MAX_JUMP {
            return Err(Error::InvalidMessage("too many skipped messages"));
        }
        while self.chain_key.index < counter {
            self.skipped.push(self.chain_key.message_keys(version));
            self.chain_key = self.chain_key.next();
        }
        if self.skipped.len() > MAX_SKIPPED_KEYS {
            let excess = self.skipped.len() - MAX_SKIPPED_KEYS;
            self.skipped.drain(..excess);
        }
        let keys = self.chain_key.message_keys(version);
        self.chain_key = self.chain_key.next();
        Ok(keys)
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// All sessions with one device: the current one, and earlier ones whose
/// messages may still arrive.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct SessionRecord {
    current: Option<SessionState>,
    previous: Vec<SessionState>,
}

/// What a pre-key message needs from our own keys.
pub trait PreKeyLookup {
    fn signed_pre_key(&self, id: u32) -> Option<&KeyPair>;
    fn pre_key(&self, id: u32) -> Option<&KeyPair>;
}

/// The outcome of decrypting a pre-key message.
pub struct PreKeyDecrypted {
    pub plaintext: Vec<u8>,
    /// The one-time pre key the message used up, to delete and replace.
    pub used_pre_key: Option<u32>,
    pub remote_identity: PublicKey,
}

impl SessionRecord {
    pub fn current(&self) -> Option<&SessionState> {
        self.current.as_ref()
    }

    pub fn current_mut(&mut self) -> Option<&mut SessionState> {
        self.current.as_mut()
    }

    /// Makes `state` the current session, keeping the old one for late
    /// messages.
    pub fn promote(&mut self, state: SessionState) {
        if let Some(old) = self.current.replace(state) {
            self.previous.insert(0, old);
            self.previous.truncate(MAX_PREVIOUS_SESSIONS);
        }
    }

    /// Decrypts a `SignalMessage` with the current session, or an earlier
    /// one, which then becomes current again.
    pub fn decrypt(&mut self, bytes: &[u8]) -> Result<(Vec<u8>, PublicKey), Error> {
        let mut first_error = Error::NoSession;
        if let Some(current) = &mut self.current {
            match current.decrypt(bytes) {
                Ok(plaintext) => return Ok((plaintext, current.remote_identity)),
                Err(e) => first_error = e,
            }
        }
        for i in 0..self.previous.len() {
            if let Ok(plaintext) = self.previous[i].decrypt(bytes) {
                let state = self.previous.remove(i);
                let identity = state.remote_identity;
                self.promote(state);
                return Ok((plaintext, identity));
            }
        }
        Err(first_error)
    }

    /// Decrypts a pre-key message (or OMEMO 2 key exchange), building the
    /// session it starts unless an earlier message already did. Changes
    /// nothing unless decryption succeeds.
    pub fn decrypt_pre_key(
        &mut self,
        version: Version,
        local: &LocalKeys,
        keys: &dyn PreKeyLookup,
        bytes: &[u8],
    ) -> Result<PreKeyDecrypted, Error> {
        let message = Initiation::parse(version, bytes)?;
        let known = std::iter::once(&self.current)
            .flatten()
            .chain(&self.previous)
            .any(|s| s.base_key == message.base_key);
        if known {
            let mut record = self.clone();
            let (plaintext, identity) = record.decrypt(&message.message)?;
            if identity != message.identity_key {
                return Err(Error::InvalidMessage(
                    "identity key changed within a session",
                ));
            }
            *self = record;
            return Ok(PreKeyDecrypted {
                plaintext,
                used_pre_key: None,
                remote_identity: identity,
            });
        }
        let signed_pre_key = keys
            .signed_pre_key(message.signed_pre_key_id)
            .ok_or(Error::UnknownPreKey)?;
        let pre_key = match message.pre_key_id {
            Some(id) => Some(keys.pre_key(id).ok_or_else(|| {
                log::debug!(
                    "OMEMO {version:?}: no pre key {id} (signed {})",
                    message.signed_pre_key_id
                );
                Error::UnknownPreKey
            })?),
            None => None,
        };
        let mut state = SessionState::respond(version, local, signed_pre_key, pre_key, &message)?;
        let plaintext = state.decrypt(&message.message)?;
        self.promote(state);
        Ok(PreKeyDecrypted {
            plaintext,
            used_pre_key: message.pre_key_id,
            remote_identity: message.identity_key,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;

    use super::*;

    pub(crate) struct Device {
        pub identity: KeyPair,
        pub registration_id: u32,
        pub signed: (u32, KeyPair),
        pub pre_keys: HashMap<u32, KeyPair>,
    }

    impl Device {
        pub fn new() -> Self {
            Self {
                identity: KeyPair::generate(),
                registration_id: 1234,
                signed: (1, KeyPair::generate()),
                pre_keys: (1..=5).map(|i| (i, KeyPair::generate())).collect(),
            }
        }

        fn local(&self) -> LocalKeys<'_> {
            LocalKeys {
                identity: &self.identity,
                registration_id: self.registration_id,
            }
        }

        fn bundle(&self, version: Version, pre_key: u32) -> RemoteBundle {
            RemoteBundle {
                version,
                identity: self.identity.public,
                identity_ed25519: Some(self.identity.public.to_ed25519()),
                signed_pre_key_id: self.signed.0,
                signed_pre_key: self.signed.1.public,
                pre_key: Some((pre_key, self.pre_keys[&pre_key].public)),
            }
        }
    }

    impl PreKeyLookup for Device {
        fn signed_pre_key(&self, id: u32) -> Option<&KeyPair> {
            (id == self.signed.0).then_some(&self.signed.1)
        }
        fn pre_key(&self, id: u32) -> Option<&KeyPair> {
            self.pre_keys.get(&id)
        }
    }

    /// Alice starts a session with Bob; returns both records after Bob
    /// decrypted the first message.
    fn start(alice: &Device, bob: &Device, version: Version) -> (SessionRecord, SessionRecord) {
        let mut a = SessionRecord::default();
        a.promote(SessionState::initiate(&alice.local(), &bob.bundle(version, 3)).unwrap());
        let (first, prekey) = a.current_mut().unwrap().encrypt(b"hello bob");
        assert!(prekey);
        let mut b = SessionRecord::default();
        let out = b
            .decrypt_pre_key(version, &bob.local(), bob, &first)
            .unwrap();
        assert_eq!(out.plaintext, b"hello bob");
        assert_eq!(out.used_pre_key, Some(3));
        assert_eq!(out.remote_identity, alice.identity.public);
        (a, b)
    }

    #[test]
    fn a_conversation_ratchets_both_ways() {
        for version in Version::ALL {
            let (alice, bob) = (Device::new(), Device::new());
            let (mut a, mut b) = start(&alice, &bob, version);
            for round in 0..4 {
                let text = format!("bob says {round}");
                let (m, prekey) = b.current_mut().unwrap().encrypt(text.as_bytes());
                assert!(!prekey);
                assert_eq!(a.decrypt(&m).unwrap().0, text.as_bytes());
                for i in 0..3 {
                    let text = format!("alice says {round}.{i}");
                    let (m, prekey) = a.current_mut().unwrap().encrypt(text.as_bytes());
                    // Bob answered, so Alice stops sending pre-key messages.
                    assert!(!prekey);
                    assert_eq!(b.decrypt(&m).unwrap().0, text.as_bytes());
                }
            }
        }
    }

    #[test]
    fn pre_key_messages_repeat_until_answered() {
        for version in Version::ALL {
            let (alice, bob) = (Device::new(), Device::new());
            let (mut a, mut b) = start(&alice, &bob, version);
            let (second, prekey) = a.current_mut().unwrap().encrypt(b"again");
            assert!(prekey);
            let out = b
                .decrypt_pre_key(version, &bob.local(), &bob, &second)
                .unwrap();
            assert_eq!(out.plaintext, b"again");
            // The session already exists, so no pre key is used up twice.
            assert_eq!(out.used_pre_key, None);
            assert!(b.previous.is_empty());
        }
    }

    #[test]
    fn late_and_duplicate_messages() {
        for version in Version::ALL {
            let (alice, bob) = (Device::new(), Device::new());
            let (mut a, mut b) = start(&alice, &bob, version);
            let (reply, _) = b.current_mut().unwrap().encrypt(b"ack");
            a.decrypt(&reply).unwrap();
            let messages: Vec<Vec<u8>> = (0..5)
                .map(|i| a.current_mut().unwrap().encrypt(&[i]).0)
                .collect();
            assert_eq!(b.decrypt(&messages[4]).unwrap().0, [4]);
            assert_eq!(b.decrypt(&messages[1]).unwrap().0, [1]);
            assert!(matches!(b.decrypt(&messages[1]), Err(Error::Duplicate)));
            assert_eq!(b.decrypt(&messages[0]).unwrap().0, [0]);

            // A message from a chain before the latest ratchet step.
            let (old, _) = b.current_mut().unwrap().encrypt(b"old chain");
            let (newer, _) = b.current_mut().unwrap().encrypt(b"newer");
            assert_eq!(a.decrypt(&newer).unwrap().0, b"newer");
            let (from_a, _) = a.current_mut().unwrap().encrypt(b"step");
            b.decrypt(&from_a).unwrap();
            let (from_b, _) = b.current_mut().unwrap().encrypt(b"new chain");
            assert_eq!(a.decrypt(&from_b).unwrap().0, b"new chain");
            assert_eq!(a.decrypt(&old).unwrap().0, b"old chain");
        }
    }

    #[test]
    fn tampering_fails_without_changing_state() {
        for version in Version::ALL {
            let (alice, bob) = (Device::new(), Device::new());
            let (mut a, mut b) = start(&alice, &bob, version);
            let (reply, _) = b.current_mut().unwrap().encrypt(b"ack");
            let mut bad = reply.clone();
            let n = bad.len();
            bad[n - 12] ^= 1;
            assert!(matches!(a.decrypt(&bad), Err(Error::BadMac)));
            assert_eq!(a.decrypt(&reply).unwrap().0, b"ack");
        }
    }

    #[test]
    fn unknown_pre_keys_are_refused() {
        for version in Version::ALL {
            let (alice, bob) = (Device::new(), Device::new());
            let mut a = SessionRecord::default();
            let mut bundle = bob.bundle(version, 3);
            bundle.pre_key = Some((99, KeyPair::generate().public));
            a.promote(SessionState::initiate(&alice.local(), &bundle).unwrap());
            let (first, _) = a.current_mut().unwrap().encrypt(b"x");
            let mut b = SessionRecord::default();
            assert!(matches!(
                b.decrypt_pre_key(version, &bob.local(), &bob, &first),
                Err(Error::UnknownPreKey)
            ));
            assert!(b.current().is_none());
        }
    }

    #[test]
    fn a_new_session_replaces_the_old_one_but_old_messages_still_decrypt() {
        for version in Version::ALL {
            let (alice, bob) = (Device::new(), Device::new());
            let (mut a1, mut b) = start(&alice, &bob, version);
            let (late, _) = a1.current_mut().unwrap().encrypt(b"late");
            // Alice lost her session and starts over with another pre key.
            let mut a2 = SessionRecord::default();
            a2.promote(SessionState::initiate(&alice.local(), &bob.bundle(version, 4)).unwrap());
            let (first, _) = a2.current_mut().unwrap().encrypt(b"fresh");
            let out = b
                .decrypt_pre_key(version, &bob.local(), &bob, &first)
                .unwrap();
            assert_eq!(out.plaintext, b"fresh");
            assert_eq!(out.used_pre_key, Some(4));
            let late_inner = Initiation::parse(version, &late).unwrap().message;
            assert_eq!(b.decrypt(&late_inner).unwrap().0, b"late");
        }
    }
}
