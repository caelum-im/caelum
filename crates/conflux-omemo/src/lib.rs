//! OMEMO end-to-end encryption for XMPP, in the legacy form every OMEMO
//! client speaks (XEP-0384 version 0.3, `eu.siacs.conversations.axolotl`,
//! the Signal protocol version 3).
//!
//! [`Omemo`] is one account's OMEMO state: its own keys, the devices of the
//! people it talks to with their trust, the sessions with them, and a cache
//! of decrypted message bodies (a message key works only once, so a message
//! loaded again from the archive is read from the cache). The state is kept
//! encrypted on disk with a key the caller keeps in the platform's secret
//! store. The XMPP side (PEP, stanzas) is the caller's: this crate provides
//! the elements in [`xml`].

mod keys;
pub mod payload;
mod proto;
mod ratchet;
mod serde_bytes;
pub mod xml;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

pub use keys::{KeyPair, PublicKey};
use ratchet::{LocalKeys, PreKeyLookup, RemoteBundle, SessionRecord, SessionState};
pub use xml::{Bundle, Encrypted, KeyElement};

/// One-time pre keys kept published.
const PRE_KEYS: usize = 100;
/// How long a signed pre key is used before a new one replaces it.
const SIGNED_PRE_KEY_LIFETIME_MS: i64 = 7 * 24 * 3600 * 1000;
/// Signed pre keys kept, newest last, so sessions started from a recently
/// replaced one still work.
const SIGNED_PRE_KEYS_KEPT: usize = 4;
/// Decrypted bodies remembered for archive reloads.
const HISTORY_LIMIT: usize = 20_000;

const STATE_FILE: &str = "omemo-state";
const HISTORY_FILE: &str = "omemo-history";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid key")]
    InvalidKey,
    #[error("invalid OMEMO message: {0}")]
    InvalidMessage(&'static str),
    #[error("message authentication failed")]
    BadMac,
    #[error("this message was already decrypted")]
    Duplicate,
    #[error("no session with that device")]
    NoSession,
    #[error("the message uses a pre key this device no longer has")]
    UnknownPreKey,
    #[error("the bundle's signature does not match its identity key")]
    BadSignature,
    #[error("the bundle has no pre keys")]
    NoPreKeys,
    #[error("the message was not encrypted for this device")]
    NotForThisDevice,
    #[error("the message content could not be decrypted")]
    Payload,
    #[error("OMEMO storage: {0}")]
    Storage(String),
}

/// Whether messages are encrypted for a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Trust {
    /// Not decided; not encrypted for. A new device of someone with a
    /// verified device starts here.
    #[default]
    Undecided,
    /// Trusted without verification ("blind trust before verification"),
    /// as long as none of the owner's devices is verified.
    Blind,
    /// The user compared the fingerprint.
    Verified,
    /// The user refused it.
    Untrusted,
}

impl Trust {
    /// Whether messages are encrypted for a device with this trust.
    pub fn is_trusted(self) -> bool {
        matches!(self, Trust::Blind | Trust::Verified)
    }
}

/// A device as the UI lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub id: u32,
    /// The identity key's fingerprint, once known.
    pub fingerprint: Option<String>,
    pub trust: Trust,
    /// Listed in the owner's current device list.
    pub active: bool,
}

/// What [`Omemo::decrypt`] found.
#[derive(Debug)]
pub struct Decrypted {
    /// The body; `None` for a key transport message.
    pub body: Option<String>,
    pub device: u32,
    pub trust: Trust,
    /// A one-time pre key was used up and replaced: publish the bundle.
    pub republish: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct SignedPreKey {
    id: u32,
    pair: KeyPair,
    #[serde(with = "serde_bytes::vec")]
    signature: Vec<u8>,
    created_ms: i64,
}

#[derive(Default, Serialize, Deserialize)]
struct Device {
    identity: Option<PublicKey>,
    trust: Trust,
    session: SessionRecord,
}

#[derive(Default, Serialize, Deserialize)]
struct Contact {
    /// The owner's published device list, once fetched.
    device_list: Option<Vec<u32>>,
    devices: BTreeMap<u32, Device>,
    /// Whether to encrypt messages to this contact, once the user chose.
    encryption: Option<bool>,
}

impl Contact {
    fn is_active(&self, id: u32) -> bool {
        self.device_list.as_ref().is_some_and(|l| l.contains(&id))
    }

    /// The trust a newly seen device starts with.
    fn new_device_trust(&self) -> Trust {
        if self.devices.values().any(|d| d.trust == Trust::Verified) {
            Trust::Undecided
        } else {
            Trust::Blind
        }
    }

    /// Records the identity key of a device. A device whose key changed is
    /// treated as new.
    fn learn_identity(&mut self, id: u32, identity: PublicKey) -> Trust {
        let trust = self.new_device_trust();
        let device = self.devices.entry(id).or_default();
        match device.identity {
            Some(known) if known == identity => {}
            Some(_) => {
                log::warn!("OMEMO device {id} changed its identity key");
                device.identity = Some(identity);
                device.trust = trust;
                device.session = SessionRecord::default();
            }
            None => {
                device.identity = Some(identity);
                device.trust = trust;
            }
        }
        device.trust
    }
}

#[derive(Serialize, Deserialize)]
struct State {
    device_id: u32,
    registration_id: u32,
    identity: KeyPair,
    signed_pre_keys: Vec<SignedPreKey>,
    pre_keys: BTreeMap<u32, KeyPair>,
    next_pre_key_id: u32,
    /// Whether the published bundle matches these keys.
    bundle_published: bool,
    contacts: BTreeMap<String, Contact>,
}

impl PreKeyLookup for State {
    fn signed_pre_key(&self, id: u32) -> Option<&KeyPair> {
        self.signed_pre_keys
            .iter()
            .find(|k| k.id == id)
            .map(|k| &k.pair)
    }

    fn pre_key(&self, id: u32) -> Option<&KeyPair> {
        self.pre_keys.get(&id)
    }
}

impl State {
    fn new() -> Self {
        let mut id = [0u8; 4];
        keys::random(&mut id);
        // Device ids are 31-bit and never 0.
        let device_id = (u32::from_be_bytes(id) & 0x7fff_ffff).max(1);
        let mut reg = [0u8; 2];
        keys::random(&mut reg);
        let mut state = Self {
            device_id,
            registration_id: (u16::from_be_bytes(reg) & 0x3fff).max(1).into(),
            identity: KeyPair::generate(),
            signed_pre_keys: Vec::new(),
            pre_keys: BTreeMap::new(),
            next_pre_key_id: 1,
            bundle_published: false,
            contacts: BTreeMap::new(),
        };
        state.maintain(now_ms());
        state
    }

    /// Tops up one-time pre keys and replaces an old signed pre key.
    fn maintain(&mut self, now: i64) {
        let stale = self
            .signed_pre_keys
            .last()
            .is_none_or(|k| now - k.created_ms > SIGNED_PRE_KEY_LIFETIME_MS);
        if stale {
            let id = self.signed_pre_keys.last().map_or(1, |k| k.id + 1);
            let pair = KeyPair::generate();
            let signature = self.identity.sign(&pair.public.serialize()).to_vec();
            self.signed_pre_keys.push(SignedPreKey {
                id,
                pair,
                signature,
                created_ms: now,
            });
            if self.signed_pre_keys.len() > SIGNED_PRE_KEYS_KEPT {
                self.signed_pre_keys.remove(0);
            }
            self.bundle_published = false;
        }
        while self.pre_keys.len() < PRE_KEYS {
            self.pre_keys
                .insert(self.next_pre_key_id, KeyPair::generate());
            self.next_pre_key_id += 1;
            self.bundle_published = false;
        }
    }

    fn local(&self) -> LocalKeys<'_> {
        LocalKeys {
            identity: &self.identity,
            registration_id: self.registration_id,
        }
    }
}

/// Decrypted bodies by [`cache_key`], oldest first.
#[derive(Default, Serialize, Deserialize)]
struct History {
    entries: VecDeque<(String, String)>,
    #[serde(skip)]
    index: HashMap<String, String>,
}

impl History {
    fn rebuild(&mut self) {
        self.index = self.entries.iter().cloned().collect();
    }

    fn insert(&mut self, key: String, body: String) {
        if self.index.contains_key(&key) {
            return;
        }
        self.index.insert(key.clone(), body.clone());
        self.entries.push_back((key, body));
        while self.entries.len() > HISTORY_LIMIT {
            if let Some((old, _)) = self.entries.pop_front() {
                self.index.remove(&old);
            }
        }
    }
}

struct Files {
    dir: PathBuf,
    key: [u8; 32],
}

/// One account's OMEMO state.
pub struct Omemo {
    state: State,
    history: History,
    history_dirty: bool,
    files: Option<Files>,
}

impl Omemo {
    /// Opens the state kept in `dir`, encrypted with `key`, or creates a new
    /// device there.
    pub fn open(dir: &Path, key: [u8; 32]) -> Result<Self, Error> {
        let files = Files {
            dir: dir.to_owned(),
            key,
        };
        let state = match read_sealed(&files, STATE_FILE)? {
            Some(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| Error::Storage(format!("unreadable state: {e}")))?,
            None => State::new(),
        };
        let mut history: History = match read_sealed(&files, HISTORY_FILE) {
            Ok(Some(bytes)) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                log::warn!("OMEMO history unreadable, starting over: {e}");
                History::default()
            }),
            Ok(None) => History::default(),
            Err(e) => {
                log::warn!("OMEMO history unreadable, starting over: {e}");
                History::default()
            }
        };
        history.rebuild();
        let mut omemo = Self {
            state,
            history,
            history_dirty: false,
            files: Some(files),
        };
        omemo.state.maintain(now_ms());
        omemo.save()?;
        Ok(omemo)
    }

    /// A new device whose state is never written; for tests.
    pub fn in_memory() -> Self {
        Self {
            state: State::new(),
            history: History::default(),
            history_dirty: false,
            files: None,
        }
    }

    pub fn device_id(&self) -> u32 {
        self.state.device_id
    }

    /// This device's fingerprint.
    pub fn fingerprint(&self) -> String {
        self.state.identity.public.fingerprint()
    }

    /// Writes the keys and sessions. Call after every change that must
    /// survive a crash; [`Omemo::encrypt`] and [`Omemo::decrypt`] call it
    /// themselves.
    pub fn save(&mut self) -> Result<(), Error> {
        let Some(files) = &self.files else {
            return Ok(());
        };
        let json = serde_json::to_vec(&self.state).map_err(|e| Error::Storage(e.to_string()))?;
        write_sealed(files, STATE_FILE, &json)
    }

    /// Writes the cache of decrypted bodies if it changed.
    pub fn save_history(&mut self) -> Result<(), Error> {
        if !self.history_dirty {
            return Ok(());
        }
        if let Some(files) = &self.files {
            let json =
                serde_json::to_vec(&self.history).map_err(|e| Error::Storage(e.to_string()))?;
            write_sealed(files, HISTORY_FILE, &json)?;
        }
        self.history_dirty = false;
        Ok(())
    }

    /// This device's bundle, after topping up pre keys and replacing an old
    /// signed pre key.
    pub fn bundle(&mut self) -> Bundle {
        self.state.maintain(now_ms());
        let signed = self
            .state
            .signed_pre_keys
            .last()
            .expect("maintain() creates a signed pre key");
        Bundle {
            signed_pre_key_id: signed.id,
            signed_pre_key: signed.pair.public,
            signature: signed.signature.clone(),
            identity: self.state.identity.public,
            pre_keys: self
                .state
                .pre_keys
                .iter()
                .map(|(id, k)| (*id, k.public))
                .collect(),
        }
    }

    /// Whether the published bundle is out of date.
    pub fn bundle_needs_publishing(&mut self) -> bool {
        self.state.maintain(now_ms());
        !self.state.bundle_published
    }

    /// The bundle from [`Omemo::bundle`] was published.
    pub fn bundle_published(&mut self) -> Result<(), Error> {
        self.state.bundle_published = true;
        self.save()
    }

    /// Records someone's published device list.
    pub fn set_device_list(&mut self, jid: &str, devices: Vec<u32>) -> Result<(), Error> {
        let contact = self.state.contacts.entry(jid.to_owned()).or_default();
        if contact.device_list.as_ref() == Some(&devices) {
            return Ok(());
        }
        contact.device_list = Some(devices);
        self.save()
    }

    /// Someone's published device list, once fetched.
    pub fn device_list(&self, jid: &str) -> Option<&[u32]> {
        self.state
            .contacts
            .get(jid)
            .and_then(|c| c.device_list.as_deref())
    }

    /// The listed devices of `jid` that messages would be encrypted for
    /// but that have no session yet, so their bundles are needed. Our own
    /// device is left out.
    pub fn devices_without_session(&self, jid: &str) -> Vec<u32> {
        let Some(contact) = self.state.contacts.get(jid) else {
            return Vec::new();
        };
        contact
            .device_list
            .iter()
            .flatten()
            .copied()
            .filter(|&id| id != self.state.device_id)
            .filter(|id| {
                contact
                    .devices
                    .get(id)
                    .is_none_or(|d| d.session.current().is_none() && d.trust != Trust::Untrusted)
            })
            .collect()
    }

    /// Starts a session with a device from its bundle.
    pub fn build_session(&mut self, jid: &str, device: u32, bundle: &Bundle) -> Result<(), Error> {
        if !bundle
            .identity
            .verify(&bundle.signed_pre_key.serialize(), &bundle.signature)
        {
            return Err(Error::BadSignature);
        }
        if bundle.pre_keys.is_empty() {
            return Err(Error::NoPreKeys);
        }
        let mut pick = [0u8; 4];
        keys::random(&mut pick);
        let pre_key = bundle.pre_keys[u32::from_be_bytes(pick) as usize % bundle.pre_keys.len()];
        let session = SessionState::initiate(
            &self.state.local(),
            &RemoteBundle {
                identity: bundle.identity,
                signed_pre_key_id: bundle.signed_pre_key_id,
                signed_pre_key: bundle.signed_pre_key,
                pre_key: Some(pre_key),
            },
        )?;
        let contact = self.state.contacts.entry(jid.to_owned()).or_default();
        contact.learn_identity(device, bundle.identity);
        contact
            .devices
            .get_mut(&device)
            .expect("learn_identity adds the device")
            .session
            .promote(session);
        self.save()
    }

    /// The devices of `jids` messages are encrypted for: trusted, with a
    /// session, and (for others than us) in the current device list. Our own
    /// device is left out.
    pub fn recipients(&self, jids: &[&str]) -> Vec<(String, u32)> {
        let mut out = Vec::new();
        for jid in jids {
            let Some(contact) = self.state.contacts.get(*jid) else {
                continue;
            };
            for (id, device) in &contact.devices {
                if *id != self.state.device_id
                    && contact.is_active(*id)
                    && device.trust.is_trusted()
                    && device.session.current().is_some()
                {
                    out.push((jid.to_string(), *id));
                }
            }
        }
        out
    }

    /// Encrypts `body` (or nothing, for a key transport message) for the
    /// given devices, each of which needs a session.
    pub fn encrypt(
        &mut self,
        recipients: &[(String, u32)],
        body: Option<&str>,
    ) -> Result<Encrypted, Error> {
        let (key_material, iv, payload) = match body {
            Some(body) => {
                let sealed = payload::seal(body.as_bytes());
                (
                    sealed.key_material,
                    sealed.iv.to_vec(),
                    Some(sealed.payload),
                )
            }
            None => {
                let key: [u8; 32] = keys::random_array();
                (
                    zeroize::Zeroizing::new(key.to_vec()),
                    keys::random_array::<12>().to_vec(),
                    None,
                )
            }
        };
        let mut keys = Vec::with_capacity(recipients.len());
        for (jid, id) in recipients {
            let session = self
                .state
                .contacts
                .get_mut(jid)
                .and_then(|c| c.devices.get_mut(id))
                .and_then(|d| d.session.current_mut())
                .ok_or(Error::NoSession)?;
            let (data, prekey) = session.encrypt(&key_material);
            keys.push(KeyElement {
                rid: *id,
                prekey,
                data,
            });
        }
        self.save()?;
        Ok(Encrypted {
            sid: self.state.device_id,
            keys,
            iv,
            payload,
        })
    }

    /// Decrypts a message from `sender` (a bare JID).
    pub fn decrypt(&mut self, sender: &str, encrypted: &Encrypted) -> Result<Decrypted, Error> {
        let key = encrypted
            .keys
            .iter()
            .find(|k| k.rid == self.state.device_id)
            .ok_or(Error::NotForThisDevice)?;
        let device_id = encrypted.sid;
        let mut record = self
            .state
            .contacts
            .get_mut(sender)
            .and_then(|c| c.devices.get_mut(&device_id))
            .map(|d| std::mem::take(&mut d.session))
            .unwrap_or_default();

        let result = if key.prekey {
            record
                .decrypt_pre_key(&self.state.local(), &self.state, &key.data)
                .map(|out| (out.plaintext, out.remote_identity, out.used_pre_key))
        } else {
            record
                .decrypt(&key.data)
                .map(|(plaintext, identity)| (plaintext, identity, None))
        };
        // The record changes only on success, so it goes back either way.
        let contact = self.state.contacts.entry(sender.to_owned()).or_default();
        let (key_material, identity, used_pre_key) = match result {
            Ok(out) => out,
            Err(e) => {
                if let Some(device) = contact.devices.get_mut(&device_id) {
                    device.session = record;
                }
                return Err(e);
            }
        };
        let key_material = zeroize::Zeroizing::new(key_material);
        let trust = contact.learn_identity(device_id, identity);
        contact
            .devices
            .get_mut(&device_id)
            .expect("learn_identity adds the device")
            .session = record;

        let republish = match used_pre_key {
            Some(id) => {
                self.state.pre_keys.remove(&id);
                self.state.maintain(now_ms());
                true
            }
            None => false,
        };
        self.save()?;

        let body = match &encrypted.payload {
            Some(payload) => {
                let plaintext = payload::open(&key_material, &encrypted.iv, payload)?;
                Some(String::from_utf8(plaintext).map_err(|_| Error::Payload)?)
            }
            None => None,
        };
        Ok(Decrypted {
            body,
            device: device_id,
            trust,
            republish,
        })
    }

    /// The known devices of `jid`, listed ones first.
    pub fn devices(&self, jid: &str) -> Vec<DeviceInfo> {
        let Some(contact) = self.state.contacts.get(jid) else {
            return Vec::new();
        };
        let mut ids: Vec<u32> = contact.device_list.clone().unwrap_or_default();
        let unlisted: Vec<u32> = contact
            .devices
            .keys()
            .copied()
            .filter(|id| !ids.contains(id))
            .collect();
        ids.extend(unlisted);
        ids.retain(|&id| id != self.state.device_id);
        let mut out: Vec<DeviceInfo> = ids
            .into_iter()
            .map(|id| {
                let device = contact.devices.get(&id);
                DeviceInfo {
                    id,
                    fingerprint: device.and_then(|d| d.identity).map(|k| k.fingerprint()),
                    trust: device.map_or_else(|| contact.new_device_trust(), |d| d.trust),
                    active: contact.is_active(id),
                }
            })
            .collect();
        out.sort_by_key(|d| !d.active);
        out
    }

    /// Sets the trust of a device whose identity key is known. Verifying a
    /// device ends blind trust for the owner's other devices.
    pub fn set_trust(&mut self, jid: &str, device: u32, trust: Trust) -> Result<(), Error> {
        let contact = self.state.contacts.get_mut(jid).ok_or(Error::NoSession)?;
        let entry = contact
            .devices
            .get_mut(&device)
            .filter(|d| d.identity.is_some())
            .ok_or(Error::NoSession)?;
        entry.trust = trust;
        if trust == Trust::Verified {
            for d in contact.devices.values_mut() {
                if d.trust == Trust::Blind {
                    d.trust = Trust::Undecided;
                }
            }
        }
        self.save()
    }

    /// Whether the user chose to encrypt messages to `jid`.
    pub fn encryption(&self, jid: &str) -> Option<bool> {
        self.state.contacts.get(jid).and_then(|c| c.encryption)
    }

    pub fn set_encryption(&mut self, jid: &str, enabled: bool) -> Result<(), Error> {
        self.state
            .contacts
            .entry(jid.to_owned())
            .or_default()
            .encryption = Some(enabled);
        self.save()
    }

    /// A body decrypted earlier, by [`cache_key`].
    pub fn cached(&self, key: &str) -> Option<&str> {
        self.history.index.get(key).map(String::as_str)
    }

    /// Remembers a decrypted (or own) body for archive reloads.
    pub fn remember(&mut self, key: String, body: String) {
        self.history.insert(key, body);
        self.history_dirty = true;
    }
}

/// Names an encrypted message by its sender device and ciphertext, the same
/// however the message arrives (live, as a carbon, or from the archive).
/// `None` for a key transport message.
pub fn cache_key(encrypted: &Encrypted) -> Option<String> {
    let payload = encrypted.payload.as_ref()?;
    let digest = Sha256::new()
        .chain_update(encrypted.sid.to_be_bytes())
        .chain_update(&encrypted.iv)
        .chain_update(payload)
        .finalize();
    Some(digest[..16].iter().map(|b| format!("{b:02x}")).collect())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

fn read_sealed(files: &Files, name: &str) -> Result<Option<Vec<u8>>, Error> {
    match std::fs::read(files.dir.join(name)) {
        Ok(data) => payload::open_store(&files.key, &data).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::Storage(e.to_string())),
    }
}

/// Writes a file through a temporary one, so a crash leaves the old one.
fn write_sealed(files: &Files, name: &str, plaintext: &[u8]) -> Result<(), Error> {
    let io = |e: std::io::Error| Error::Storage(e.to_string());
    std::fs::create_dir_all(&files.dir).map_err(io)?;
    let path = files.dir.join(name);
    let tmp = files.dir.join(format!("{name}.tmp"));
    let data = payload::seal_store(&files.key, plaintext);
    {
        use std::io::Write as _;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp).map_err(io)?;
        file.write_all(&data).map_err(io)?;
        file.sync_all().map_err(io)?;
    }
    std::fs::rename(&tmp, &path).map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALICE: &str = "alice@example.org";
    const BOB: &str = "bob@example.org";

    /// Alice's device learns Bob's device list and bundle.
    fn introduce(alice: &mut Omemo, bob: &mut Omemo) {
        alice.set_device_list(BOB, vec![bob.device_id()]).unwrap();
        assert_eq!(alice.devices_without_session(BOB), vec![bob.device_id()]);
        let bundle = bob.bundle();
        alice.build_session(BOB, bob.device_id(), &bundle).unwrap();
        assert!(alice.devices_without_session(BOB).is_empty());
    }

    #[test]
    fn two_devices_talk() {
        let (mut alice, mut bob) = (Omemo::in_memory(), Omemo::in_memory());
        introduce(&mut alice, &mut bob);
        let to_bob = alice.recipients(&[BOB]);
        assert_eq!(to_bob, vec![(BOB.to_owned(), bob.device_id())]);
        let message = alice.encrypt(&to_bob, Some("hi Bob")).unwrap();
        assert!(message.keys[0].prekey);
        let out = bob.decrypt(ALICE, &message).unwrap();
        assert_eq!(out.body.as_deref(), Some("hi Bob"));
        assert_eq!(out.trust, Trust::Blind);
        assert!(out.republish);
        // The message key is gone; decrypting again fails.
        assert!(bob.decrypt(ALICE, &message).is_err());

        bob.set_device_list(ALICE, vec![alice.device_id()]).unwrap();
        let to_alice = bob.recipients(&[ALICE]);
        let reply = bob.encrypt(&to_alice, Some("hi Alice")).unwrap();
        assert!(!reply.keys[0].prekey);
        assert_eq!(
            alice.decrypt(BOB, &reply).unwrap().body.as_deref(),
            Some("hi Alice")
        );
        // Answered, so Alice's messages are no longer pre-key messages.
        let next = alice.encrypt(&to_bob, Some("and again")).unwrap();
        assert!(!next.keys[0].prekey);
        assert_eq!(
            bob.decrypt(ALICE, &next).unwrap().body.as_deref(),
            Some("and again")
        );
    }

    #[test]
    fn key_transport_messages_carry_no_body() {
        let (mut alice, mut bob) = (Omemo::in_memory(), Omemo::in_memory());
        introduce(&mut alice, &mut bob);
        let to_bob = alice.recipients(&[BOB]);
        let message = alice.encrypt(&to_bob, None).unwrap();
        assert!(message.payload.is_none());
        assert!(cache_key(&message).is_none());
        assert!(bob.decrypt(ALICE, &message).unwrap().body.is_none());
    }

    #[test]
    fn bundles_with_bad_signatures_are_refused() {
        let (mut alice, mut bob) = (Omemo::in_memory(), Omemo::in_memory());
        let mut bundle = bob.bundle();
        bundle.signature[0] ^= 1;
        assert!(matches!(
            alice.build_session(BOB, bob.device_id(), &bundle),
            Err(Error::BadSignature)
        ));
    }

    #[test]
    fn verifying_a_device_ends_blind_trust() {
        let (mut alice, mut bob, mut bob2) =
            (Omemo::in_memory(), Omemo::in_memory(), Omemo::in_memory());
        alice
            .set_device_list(BOB, vec![bob.device_id(), bob2.device_id()])
            .unwrap();
        alice
            .build_session(BOB, bob.device_id(), &bob.bundle())
            .unwrap();
        alice
            .build_session(BOB, bob2.device_id(), &bob2.bundle())
            .unwrap();
        assert_eq!(alice.recipients(&[BOB]).len(), 2);

        alice
            .set_trust(BOB, bob.device_id(), Trust::Verified)
            .unwrap();
        assert_eq!(
            alice.recipients(&[BOB]),
            vec![(BOB.to_owned(), bob.device_id())]
        );
        let devices = alice.devices(BOB);
        assert_eq!(devices.len(), 2);
        assert!(devices.iter().any(|d| d.trust == Trust::Undecided));

        // A device that is no longer listed is not encrypted for.
        alice.set_device_list(BOB, vec![bob2.device_id()]).unwrap();
        assert!(alice.recipients(&[BOB]).is_empty());
        let _ = &mut bob2;
    }

    #[test]
    fn state_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let key = [42u8; 32];
        let mut bob = Omemo::in_memory();
        let (device_id, fingerprint) = {
            let mut alice = Omemo::open(dir.path(), key).unwrap();
            introduce(&mut alice, &mut bob);
            let message = alice
                .encrypt(&alice.recipients(&[BOB]), Some("before"))
                .unwrap();
            bob.decrypt(ALICE, &message).unwrap();
            alice.remember("k".into(), "cached body".into());
            alice.save_history().unwrap();
            (alice.device_id(), alice.fingerprint())
        };
        let mut alice = Omemo::open(dir.path(), key).unwrap();
        assert_eq!(alice.device_id(), device_id);
        assert_eq!(alice.fingerprint(), fingerprint);
        assert_eq!(alice.cached("k"), Some("cached body"));
        let message = alice
            .encrypt(&alice.recipients(&[BOB]), Some("after"))
            .unwrap();
        assert_eq!(
            bob.decrypt(ALICE, &message).unwrap().body.as_deref(),
            Some("after")
        );
        assert!(Omemo::open(dir.path(), [0u8; 32]).is_err());
    }

    #[test]
    fn used_pre_keys_are_replaced() {
        let (mut alice, mut bob) = (Omemo::in_memory(), Omemo::in_memory());
        assert!(bob.bundle_needs_publishing());
        bob.bundle_published().unwrap();
        assert!(!bob.bundle_needs_publishing());
        introduce(&mut alice, &mut bob);
        let message = alice.encrypt(&alice.recipients(&[BOB]), Some("x")).unwrap();
        bob.decrypt(ALICE, &message).unwrap();
        assert!(bob.bundle_needs_publishing());
        assert_eq!(bob.bundle().pre_keys.len(), PRE_KEYS);
    }
}
