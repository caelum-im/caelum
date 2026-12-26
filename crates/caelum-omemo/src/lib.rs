// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! OMEMO end-to-end encryption for XMPP: the legacy form every OMEMO client
//! speaks (XEP-0384 version 0.3, `eu.siacs.conversations.axolotl`, the
//! Signal protocol version 3), and OMEMO 2 (XEP-0384 version 0.8 and
//! later, `urn:xmpp:omemo:2`). Both use the same identity key, pre keys
//! and trust; each device gets a session in the version it supports,
//! OMEMO 2 when it supports both.
//!
//! [`Omemo`] is one account's OMEMO state: its own keys, the devices of the
//! people it talks to with their trust, the sessions with them, and a cache
//! of decrypted message bodies (a message key works only once, so a message
//! loaded again from the archive is read from the cache). The state is kept
//! encrypted on disk with a key the caller keeps in the platform's secret
//! store. The XMPP side (PEP, stanzas) is the caller's: this crate provides
//! the elements in [`xml`].

mod history;
mod keys;
pub mod payload;
mod proto;
mod ratchet;
mod serde_bytes;
pub mod xml;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use caelum_core::now_ms;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use history::History;
pub use keys::{KeyPair, PublicKey, verify_ed25519};
use ratchet::{LocalKeys, PreKeyLookup, RemoteBundle, SessionRecord, SessionState};
pub use xml::{Bundle, Encrypted, KeyElement};

/// The OMEMO protocol a device list, session or message belongs to.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
pub enum Version {
    /// XEP-0384 version 0.3, `eu.siacs.conversations.axolotl`.
    #[default]
    Legacy,
    /// XEP-0384 version 0.8 and later, `urn:xmpp:omemo:2`.
    Two,
}

impl Version {
    pub const ALL: [Version; 2] = [Version::Legacy, Version::Two];
}

/// A device a message is encrypted for, and in which version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipient {
    pub jid: String,
    pub device: u32,
    pub version: Version,
}

/// One-time pre keys kept published.
const PRE_KEYS: usize = 100;
/// How long a signed pre key is used before a new one replaces it.
const SIGNED_PRE_KEY_LIFETIME_MS: i64 = 7 * 24 * 3600 * 1000;
/// Signed pre keys kept, newest last, so sessions started from a recently
/// replaced one still work.
const SIGNED_PRE_KEYS_KEPT: usize = 4;

const STATE_FILE: &str = "omemo-state";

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
    /// The body (legacy) or SCE envelope (OMEMO 2); `None` for a key
    /// transport or empty message.
    pub plaintext: Option<String>,
    pub version: Version,
    pub device: u32,
    pub trust: Trust,
    /// A one-time pre key was used up and replaced: publish the bundle.
    pub republish: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct SignedPreKey {
    id: u32,
    pair: KeyPair,
    /// XEdDSA signature of the serialized key, for legacy bundles.
    #[serde(with = "serde_bytes::vec")]
    signature: Vec<u8>,
    /// Signature of the bare key, for OMEMO 2 bundles.
    #[serde(default, with = "serde_bytes::vec")]
    signature_2: Vec<u8>,
    created_ms: i64,
}

#[derive(Default, Serialize, Deserialize)]
struct Device {
    identity: Option<PublicKey>,
    trust: Trust,
    /// The legacy session.
    session: SessionRecord,
    #[serde(default)]
    session_2: SessionRecord,
}

impl Device {
    fn session(&self, version: Version) -> &SessionRecord {
        match version {
            Version::Legacy => &self.session,
            Version::Two => &self.session_2,
        }
    }

    fn session_mut(&mut self, version: Version) -> &mut SessionRecord {
        match version {
            Version::Legacy => &mut self.session,
            Version::Two => &mut self.session_2,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Contact {
    /// The owner's published legacy device list, once fetched.
    device_list: Option<Vec<u32>>,
    /// The owner's published OMEMO 2 device list, once fetched.
    #[serde(default)]
    device_list_2: Option<Vec<u32>>,
    devices: BTreeMap<u32, Device>,
    /// Whether to encrypt messages to this contact, once the user chose.
    encryption: Option<bool>,
}

impl Contact {
    fn list(&self, version: Version) -> Option<&Vec<u32>> {
        match version {
            Version::Legacy => self.device_list.as_ref(),
            Version::Two => self.device_list_2.as_ref(),
        }
    }

    fn is_listed(&self, version: Version, id: u32) -> bool {
        self.list(version).is_some_and(|l| l.contains(&id))
    }

    /// Listed in either device list.
    fn is_active(&self, id: u32) -> bool {
        Version::ALL.iter().any(|&v| self.is_listed(v, id))
    }

    /// All listed devices, OMEMO 2 ones first, each once.
    fn listed(&self) -> Vec<u32> {
        let mut out: Vec<u32> = Vec::new();
        for version in [Version::Two, Version::Legacy] {
            for &id in self.list(version).into_iter().flatten() {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
        }
        out
    }

    /// The version a message to a listed device uses: the newest one it
    /// lists itself in and has a session for.
    fn session_version(&self, id: u32) -> Option<Version> {
        let device = self.devices.get(&id)?;
        [Version::Two, Version::Legacy]
            .into_iter()
            .find(|&v| self.is_listed(v, id) && device.session(v).current().is_some())
    }

    /// The version to start a session in with a listed device.
    fn preferred_version(&self, id: u32) -> Version {
        if self.is_listed(Version::Two, id) {
            Version::Two
        } else {
            Version::Legacy
        }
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
                device.session_2 = SessionRecord::default();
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
    /// Whether the published legacy bundle matches these keys.
    bundle_published: bool,
    /// Whether the published OMEMO 2 bundle matches these keys.
    #[serde(default)]
    bundle_published_2: bool,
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
            bundle_published_2: false,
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
                signature_2: Vec::new(),
                created_ms: now,
            });
            if self.signed_pre_keys.len() > SIGNED_PRE_KEYS_KEPT {
                self.signed_pre_keys.remove(0);
            }
            self.unpublished();
        }
        // Keys made before OMEMO 2 was supported get their second
        // signature here.
        for key in &mut self.signed_pre_keys {
            if key.signature_2.is_empty() {
                key.signature_2 = self.identity.sign(&key.pair.public.0).to_vec();
                self.bundle_published_2 = false;
            }
        }
        while self.pre_keys.len() < PRE_KEYS {
            self.pre_keys
                .insert(self.next_pre_key_id, KeyPair::generate());
            self.next_pre_key_id += 1;
            self.unpublished();
        }
    }

    /// The keys changed: both bundles need publishing.
    fn unpublished(&mut self) {
        self.bundle_published = false;
        self.bundle_published_2 = false;
    }

    fn local(&self) -> LocalKeys<'_> {
        LocalKeys {
            identity: &self.identity,
            registration_id: self.registration_id,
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
    /// The state changed since it was last written; see
    /// [`Omemo::decrypt_archived`].
    unsaved: bool,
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
        let history = History::open(&files);
        let mut omemo = Self {
            state,
            history,
            unsaved: false,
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
            unsaved: false,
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
        write_sealed(files, STATE_FILE, &json)?;
        self.unsaved = false;
        Ok(())
    }

    /// Writes the state if [`Omemo::decrypt_archived`] left changes to write.
    pub fn save_unsaved(&mut self) -> Result<(), Error> {
        if self.unsaved { self.save() } else { Ok(()) }
    }

    /// Writes what is new in the cache of decrypted bodies.
    pub fn save_history(&mut self) -> Result<(), Error> {
        match &self.files {
            Some(files) => self.history.save(files),
            None => Ok(()),
        }
    }

    /// Reads a file the app keeps with this state, encrypted like it.
    pub fn read_file(&self, name: &str) -> Result<Option<Vec<u8>>, Error> {
        match &self.files {
            Some(files) => read_sealed(files, name),
            None => Ok(None),
        }
    }

    /// Writes a file for [`Omemo::read_file`]. Does nothing for a state
    /// that is never written.
    pub fn write_file(&self, name: &str, contents: &[u8]) -> Result<(), Error> {
        match &self.files {
            Some(files) => write_sealed(files, name, contents),
            None => Ok(()),
        }
    }

    /// Deletes a file of [`Omemo::write_file`], if it is there.
    pub fn delete_file(&self, name: &str) -> Result<(), Error> {
        match &self.files {
            Some(files) => remove_file(files, name),
            None => Ok(()),
        }
    }

    /// This device's bundle, after topping up pre keys and replacing an old
    /// signed pre key.
    pub fn bundle(&mut self, version: Version) -> Bundle {
        self.state.maintain(now_ms());
        let signed = self
            .state
            .signed_pre_keys
            .last()
            .expect("maintain() creates a signed pre key");
        let identity = self.state.identity.public;
        let (signature, identity_ed25519) = match version {
            Version::Legacy => (signed.signature.clone(), None),
            Version::Two => (signed.signature_2.clone(), Some(identity.to_ed25519())),
        };
        Bundle {
            version,
            signed_pre_key_id: signed.id,
            signed_pre_key: signed.pair.public,
            signature,
            identity,
            identity_ed25519,
            pre_keys: self
                .state
                .pre_keys
                .iter()
                .map(|(id, k)| (*id, k.public))
                .collect(),
        }
    }

    /// Whether the published bundle of `version` is out of date.
    pub fn bundle_needs_publishing(&mut self, version: Version) -> bool {
        self.state.maintain(now_ms());
        match version {
            Version::Legacy => !self.state.bundle_published,
            Version::Two => !self.state.bundle_published_2,
        }
    }

    /// The bundle from [`Omemo::bundle`] for `version` was published.
    pub fn bundle_published(&mut self, version: Version) -> Result<(), Error> {
        match version {
            Version::Legacy => self.state.bundle_published = true,
            Version::Two => self.state.bundle_published_2 = true,
        }
        self.save()
    }

    /// Records someone's published device list of `version`.
    pub fn set_device_list(
        &mut self,
        version: Version,
        jid: &str,
        devices: Vec<u32>,
    ) -> Result<(), Error> {
        let contact = self.state.contacts.entry(jid.to_owned()).or_default();
        let list = match version {
            Version::Legacy => &mut contact.device_list,
            Version::Two => &mut contact.device_list_2,
        };
        if list.as_ref() == Some(&devices) {
            return Ok(());
        }
        *list = Some(devices);
        self.save()
    }

    /// Someone's published device list of `version`, once fetched.
    pub fn device_list(&self, version: Version, jid: &str) -> Option<&[u32]> {
        self.state
            .contacts
            .get(jid)
            .and_then(|c| c.list(version))
            .map(Vec::as_slice)
    }

    /// Whether `jid` lists any device in either version.
    pub fn has_devices(&self, jid: &str) -> bool {
        self.state
            .contacts
            .get(jid)
            .is_some_and(|c| !c.listed().is_empty())
    }

    /// The listed devices of `jid` that messages would be encrypted for
    /// but that have no session in the newest version they list themselves
    /// in, so a bundle is needed: of the returned version. That goes for one
    /// with a legacy session too, once it lists itself in OMEMO 2; until
    /// there is a session in that, the legacy one is used. Our own device is
    /// left out.
    pub fn devices_without_session(&self, jid: &str) -> Vec<(Version, u32)> {
        let Some(contact) = self.state.contacts.get(jid) else {
            return Vec::new();
        };
        contact
            .listed()
            .into_iter()
            .filter(|&id| id != self.state.device_id)
            .filter(|id| {
                contact
                    .devices
                    .get(id)
                    .is_none_or(|d| d.trust != Trust::Untrusted)
            })
            .map(|id| (contact.preferred_version(id), id))
            .filter(|&(version, id)| contact.session_version(id) != Some(version))
            .collect()
    }

    /// Whether messages to a listed device of `jid` can be encrypted, in
    /// either version.
    pub fn has_session(&self, jid: &str, device: u32) -> bool {
        self.state
            .contacts
            .get(jid)
            .is_some_and(|c| c.session_version(device).is_some())
    }

    /// Whether something can be encrypted for a device of `jid` in this
    /// version, listed or not.
    pub fn has_session_in(&self, version: Version, jid: &str, device: u32) -> bool {
        let contact = self.state.contacts.get(jid);
        let device = contact.and_then(|c| c.devices.get(&device));
        device.is_some_and(|d| d.session(version).current().is_some())
    }

    /// Starts a session with a device from its bundle.
    pub fn build_session(&mut self, jid: &str, device: u32, bundle: &Bundle) -> Result<(), Error> {
        let signed = match (bundle.version, &bundle.identity_ed25519) {
            (Version::Legacy, _) => bundle
                .identity
                .verify(&bundle.signed_pre_key.serialize(), &bundle.signature),
            (Version::Two, Some(identity)) => {
                verify_ed25519(identity, &bundle.signed_pre_key.0, &bundle.signature)
            }
            (Version::Two, None) => false,
        };
        if !signed {
            return Err(Error::BadSignature);
        }
        if bundle.pre_keys.is_empty() {
            return Err(Error::NoPreKeys);
        }
        let mut pick = [0u8; 4];
        keys::random(&mut pick);
        let pre_key = bundle.pre_keys[u32::from_be_bytes(pick) as usize % bundle.pre_keys.len()];
        log::debug!(
            "OMEMO {:?} session from {} to {jid}/{device} with pre key {}",
            bundle.version,
            self.state.device_id,
            pre_key.0
        );
        let session = SessionState::initiate(
            &self.state.local(),
            &RemoteBundle {
                version: bundle.version,
                identity: bundle.identity,
                identity_ed25519: bundle.identity_ed25519,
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
            .session_mut(bundle.version)
            .promote(session);
        self.save()
    }

    /// The devices of `jids` messages are encrypted for: trusted, listed in
    /// a current device list, with a session in a version they list
    /// themselves in (OMEMO 2 when both). Our own device is left out.
    pub fn recipients(&self, jids: &[&str]) -> Vec<Recipient> {
        let mut out = Vec::new();
        for jid in jids {
            let Some(contact) = self.state.contacts.get(*jid) else {
                continue;
            };
            for (id, device) in &contact.devices {
                if *id == self.state.device_id || !device.trust.is_trusted() {
                    continue;
                }
                if let Some(version) = contact.session_version(*id) {
                    out.push(Recipient {
                        jid: jid.to_string(),
                        device: *id,
                        version,
                    });
                }
            }
        }
        out
    }

    /// Encrypts `plaintext` (the body for legacy OMEMO, an SCE envelope for
    /// OMEMO 2), or nothing for a key transport or empty message, for the
    /// recipients of `version`; the others are left out. Each needs a
    /// session.
    pub fn encrypt(
        &mut self,
        version: Version,
        recipients: &[Recipient],
        plaintext: Option<&[u8]>,
    ) -> Result<Encrypted, Error> {
        let (key_material, iv, payload) = match (version, plaintext) {
            (Version::Legacy, Some(plaintext)) => {
                let sealed = payload::seal(plaintext);
                (
                    sealed.key_material,
                    sealed.iv.to_vec(),
                    Some(sealed.payload),
                )
            }
            (Version::Legacy, None) => {
                let key: [u8; 32] = keys::random_array();
                (
                    zeroize::Zeroizing::new(key.to_vec()),
                    keys::random_array::<12>().to_vec(),
                    None,
                )
            }
            (Version::Two, Some(plaintext)) => {
                let (key_material, ciphertext) = payload::seal_2(plaintext);
                (key_material, Vec::new(), Some(ciphertext))
            }
            // An empty OMEMO 2 message carries 32 zero bytes.
            (Version::Two, None) => (zeroize::Zeroizing::new(vec![0; 32]), Vec::new(), None),
        };
        let mut keys = Vec::with_capacity(recipients.len());
        for recipient in recipients.iter().filter(|r| r.version == version) {
            let session = self
                .state
                .contacts
                .get_mut(&recipient.jid)
                .and_then(|c| c.devices.get_mut(&recipient.device))
                .and_then(|d| d.session_mut(version).current_mut())
                .ok_or(Error::NoSession)?;
            let (data, prekey) = session.encrypt(&key_material);
            keys.push(KeyElement {
                jid: recipient.jid.clone(),
                rid: recipient.device,
                prekey,
                data,
            });
        }
        self.save()?;
        Ok(Encrypted {
            version,
            sid: self.state.device_id,
            keys,
            iv,
            payload,
        })
    }

    /// Decrypts a message from `sender` (a bare JID).
    pub fn decrypt(&mut self, sender: &str, encrypted: &Encrypted) -> Result<Decrypted, Error> {
        self.decrypt_with(sender, encrypted, true)
    }

    /// As [`Omemo::decrypt`], for a message the server's archive keeps:
    /// leaves writing the state to [`Omemo::save_unsaved`], which goes after
    /// the last of several, or to the next change that is written at once.
    /// Were the app to end before, the state on disk could still decrypt
    /// the messages when they are loaded again.
    pub fn decrypt_archived(
        &mut self,
        sender: &str,
        encrypted: &Encrypted,
    ) -> Result<Decrypted, Error> {
        self.decrypt_with(sender, encrypted, false)
    }

    fn decrypt_with(
        &mut self,
        sender: &str,
        encrypted: &Encrypted,
        save: bool,
    ) -> Result<Decrypted, Error> {
        let key = encrypted
            .keys
            .iter()
            .find(|k| k.rid == self.state.device_id)
            .ok_or(Error::NotForThisDevice)?;
        let device_id = encrypted.sid;
        let version = encrypted.version;
        let mut record = self
            .state
            .contacts
            .get_mut(sender)
            .and_then(|c| c.devices.get_mut(&device_id))
            .map(|d| std::mem::take(d.session_mut(version)))
            .unwrap_or_default();
        let result = if key.prekey {
            record
                .decrypt_pre_key(version, &self.state.local(), &self.state, &key.data)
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
                    *device.session_mut(version) = record;
                }
                return Err(e);
            }
        };
        let key_material = zeroize::Zeroizing::new(key_material);
        let trust = contact.learn_identity(device_id, identity);
        *contact
            .devices
            .get_mut(&device_id)
            .expect("learn_identity adds the device")
            .session_mut(version) = record;

        let republish = match used_pre_key {
            Some(id) => {
                log::debug!(
                    "OMEMO {version:?}: {} used its pre key {id} for {sender}/{device_id}",
                    self.state.device_id
                );
                self.state.pre_keys.remove(&id);
                self.state.maintain(now_ms());
                true
            }
            None => false,
        };
        self.unsaved = true;
        // New pre keys are published next, so they are kept before that.
        if save || republish {
            self.save()?;
        }

        let plaintext = match (&encrypted.payload, version) {
            (Some(payload), Version::Legacy) => {
                Some(payload::open(&key_material, &encrypted.iv, payload)?)
            }
            (Some(payload), Version::Two) => Some(payload::open_2(&key_material, payload)?),
            (None, _) => None,
        };
        let plaintext = match plaintext {
            Some(bytes) => Some(String::from_utf8(bytes).map_err(|_| Error::Payload)?),
            None => None,
        };
        Ok(Decrypted {
            plaintext,
            version,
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
        let mut ids: Vec<u32> = contact.listed();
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
        self.history.get(key)
    }

    /// Remembers a decrypted (or own) body for archive reloads.
    pub fn remember(&mut self, key: String, body: String) {
        self.history.insert(key, body);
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

fn read_sealed(files: &Files, name: &str) -> Result<Option<Vec<u8>>, Error> {
    #[cfg(target_family = "wasm")]
    use caelum_core::fs::read;
    #[cfg(not(target_family = "wasm"))]
    use std::fs::read;
    match read(files.dir.join(name)) {
        Ok(data) => payload::open_store(&files.key, &data).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::Storage(e.to_string())),
    }
}

fn remove_file(files: &Files, name: &str) -> Result<(), Error> {
    #[cfg(target_family = "wasm")]
    use caelum_core::fs::remove_file;
    #[cfg(not(target_family = "wasm"))]
    use std::fs::remove_file;
    match remove_file(files.dir.join(name)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(Error::Storage(e.to_string())),
        _ => Ok(()),
    }
}

/// Writes a file through a temporary one, so a crash leaves the old one.
#[cfg(target_family = "wasm")]
fn write_sealed(files: &Files, name: &str, plaintext: &[u8]) -> Result<(), Error> {
    let data = payload::seal_store(&files.key, plaintext);
    caelum_core::fs::write_atomic(&files.dir.join(name), &data)
        .map_err(|e| Error::Storage(e.to_string()))
}

/// Writes a file through a temporary one, so a crash leaves the old one.
#[cfg(not(target_family = "wasm"))]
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

    /// Alice's device learns Bob's device list and bundle of `version`.
    fn introduce(alice: &mut Omemo, bob: &mut Omemo, version: Version) {
        alice
            .set_device_list(version, BOB, vec![bob.device_id()])
            .unwrap();
        assert_eq!(
            alice.devices_without_session(BOB),
            vec![(version, bob.device_id())]
        );
        let bundle = bob.bundle(version);
        alice.build_session(BOB, bob.device_id(), &bundle).unwrap();
        assert!(alice.devices_without_session(BOB).is_empty());
    }

    /// A device of Alice's that had a legacy session with Bob's, and then
    /// got one in OMEMO 2.
    fn alice_with_both(bob: &mut Omemo) -> Omemo {
        let mut alice = Omemo::in_memory();
        introduce(&mut alice, bob, Version::Legacy);
        introduce(&mut alice, bob, Version::Two);
        alice
    }

    fn text(decrypted: &Decrypted) -> Option<&str> {
        decrypted.plaintext.as_deref()
    }

    #[test]
    fn two_devices_talk() {
        for version in Version::ALL {
            let (mut alice, mut bob) = (Omemo::in_memory(), Omemo::in_memory());
            introduce(&mut alice, &mut bob, version);
            let to_bob = alice.recipients(&[BOB]);
            assert_eq!(
                to_bob,
                vec![Recipient {
                    jid: BOB.to_owned(),
                    device: bob.device_id(),
                    version,
                }]
            );
            let message = alice.encrypt(version, &to_bob, Some(b"hi Bob")).unwrap();
            assert_eq!(message.version, version);
            assert!(message.keys[0].prekey);
            assert_eq!(message.keys[0].jid, BOB);
            let out = bob.decrypt(ALICE, &message).unwrap();
            assert_eq!(text(&out), Some("hi Bob"));
            assert_eq!(out.version, version);
            assert_eq!(out.trust, Trust::Blind);
            assert!(out.republish);
            // The message key is gone; decrypting again fails.
            assert!(bob.decrypt(ALICE, &message).is_err());

            bob.set_device_list(version, ALICE, vec![alice.device_id()])
                .unwrap();
            let to_alice = bob.recipients(&[ALICE]);
            assert_eq!(to_alice[0].version, version);
            let reply = bob.encrypt(version, &to_alice, Some(b"hi Alice")).unwrap();
            assert!(!reply.keys[0].prekey);
            assert_eq!(text(&alice.decrypt(BOB, &reply).unwrap()), Some("hi Alice"));
            // Answered, so Alice's messages no longer start sessions.
            let next = alice.encrypt(version, &to_bob, Some(b"and again")).unwrap();
            assert!(!next.keys[0].prekey);
            assert_eq!(text(&bob.decrypt(ALICE, &next).unwrap()), Some("and again"));
        }
    }

    #[test]
    fn key_transport_messages_carry_no_body() {
        for version in Version::ALL {
            let (mut alice, mut bob) = (Omemo::in_memory(), Omemo::in_memory());
            introduce(&mut alice, &mut bob, version);
            let to_bob = alice.recipients(&[BOB]);
            let message = alice.encrypt(version, &to_bob, None).unwrap();
            assert!(message.payload.is_none());
            assert!(cache_key(&message).is_none());
            assert!(bob.decrypt(ALICE, &message).unwrap().plaintext.is_none());
        }
    }

    #[test]
    fn bundles_with_bad_signatures_are_refused() {
        for version in Version::ALL {
            let (mut alice, mut bob) = (Omemo::in_memory(), Omemo::in_memory());
            let mut bundle = bob.bundle(version);
            bundle.signature[0] ^= 1;
            assert!(matches!(
                alice.build_session(BOB, bob.device_id(), &bundle),
                Err(Error::BadSignature)
            ));
        }
        // The two versions sign different bytes.
        let (mut alice, mut bob) = (Omemo::in_memory(), Omemo::in_memory());
        let mut bundle = bob.bundle(Version::Two);
        bundle.signature = bob.bundle(Version::Legacy).signature;
        assert!(alice.build_session(BOB, bob.device_id(), &bundle).is_err());
    }

    #[test]
    fn devices_in_both_lists_get_omemo_2_and_others_keep_their_version() {
        let (mut alice, mut bob, mut old_client) =
            (Omemo::in_memory(), Omemo::in_memory(), Omemo::in_memory());
        let both = bob.device_id();
        let legacy_only = old_client.device_id();
        alice
            .set_device_list(Version::Legacy, BOB, vec![both, legacy_only])
            .unwrap();
        alice
            .set_device_list(Version::Two, BOB, vec![both])
            .unwrap();
        let mut wanted = alice.devices_without_session(BOB);
        wanted.sort();
        assert_eq!(
            wanted,
            vec![(Version::Legacy, legacy_only), (Version::Two, both)]
        );
        alice
            .build_session(BOB, both, &bob.bundle(Version::Two))
            .unwrap();
        alice
            .build_session(BOB, legacy_only, &old_client.bundle(Version::Legacy))
            .unwrap();
        let recipients = alice.recipients(&[BOB]);
        let version_of = |id| recipients.iter().find(|r| r.device == id).unwrap().version;
        assert_eq!(version_of(both), Version::Two);
        assert_eq!(version_of(legacy_only), Version::Legacy);

        // One message becomes one element per version.
        let two = alice
            .encrypt(Version::Two, &recipients, Some(b"<envelope/>"))
            .unwrap();
        let legacy = alice
            .encrypt(Version::Legacy, &recipients, Some(b"hi"))
            .unwrap();
        assert_eq!(two.keys.len(), 1);
        assert_eq!(legacy.keys.len(), 1);
        assert_eq!(
            text(&bob.decrypt(ALICE, &two).unwrap()),
            Some("<envelope/>")
        );
        assert_eq!(
            text(&old_client.decrypt(ALICE, &legacy).unwrap()),
            Some("hi")
        );
        // The same identity in both versions keeps its trust.
        assert_eq!(alice.devices(BOB).len(), 2);
    }

    #[test]
    fn a_legacy_session_is_used_until_there_is_one_in_omemo_2() {
        let (mut alice, mut bob) = (Omemo::in_memory(), Omemo::in_memory());
        introduce(&mut alice, &mut bob, Version::Legacy);
        alice
            .set_device_list(Version::Two, BOB, vec![bob.device_id()])
            .unwrap();
        // Its bundle is needed, and meanwhile messages still go.
        assert_eq!(
            alice.devices_without_session(BOB),
            [(Version::Two, bob.device_id())]
        );
        assert!(alice.has_session(BOB, bob.device_id()));
        assert_eq!(alice.recipients(&[BOB])[0].version, Version::Legacy);
        let mut other = alice_with_both(&mut bob);
        assert!(other.devices_without_session(BOB).is_empty());
        let to_bob = other.recipients(&[BOB]);
        assert_eq!(to_bob[0].version, Version::Two);
        let message = other.encrypt(Version::Two, &to_bob, Some(b"v2")).unwrap();
        assert_eq!(text(&bob.decrypt(ALICE, &message).unwrap()), Some("v2"));

        // A session the other side starts in OMEMO 2 takes over.
        bob.set_device_list(Version::Two, ALICE, vec![alice.device_id()])
            .unwrap();
        bob.build_session(ALICE, alice.device_id(), &alice.bundle(Version::Two))
            .unwrap();
        let message = bob
            .encrypt(Version::Two, &bob.recipients(&[ALICE]), Some(b"v2"))
            .unwrap();
        alice.decrypt(BOB, &message).unwrap();
        assert_eq!(alice.recipients(&[BOB])[0].version, Version::Two);
    }

    #[test]
    fn verifying_a_device_ends_blind_trust() {
        let (mut alice, mut bob, mut bob2) =
            (Omemo::in_memory(), Omemo::in_memory(), Omemo::in_memory());
        alice
            .set_device_list(
                Version::Legacy,
                BOB,
                vec![bob.device_id(), bob2.device_id()],
            )
            .unwrap();
        alice
            .build_session(BOB, bob.device_id(), &bob.bundle(Version::Legacy))
            .unwrap();
        alice
            .build_session(BOB, bob2.device_id(), &bob2.bundle(Version::Legacy))
            .unwrap();
        assert_eq!(alice.recipients(&[BOB]).len(), 2);

        alice
            .set_trust(BOB, bob.device_id(), Trust::Verified)
            .unwrap();
        let recipients = alice.recipients(&[BOB]);
        assert_eq!(recipients.len(), 1);
        assert_eq!(recipients[0].device, bob.device_id());
        let devices = alice.devices(BOB);
        assert_eq!(devices.len(), 2);
        assert!(devices.iter().any(|d| d.trust == Trust::Undecided));

        // A device that is no longer listed is not encrypted for.
        alice
            .set_device_list(Version::Legacy, BOB, vec![bob2.device_id()])
            .unwrap();
        assert!(alice.recipients(&[BOB]).is_empty());
    }

    #[test]
    fn state_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let key = [42u8; 32];
        let mut bob = Omemo::in_memory();
        let (device_id, fingerprint) = {
            let mut alice = Omemo::open(dir.path(), key).unwrap();
            introduce(&mut alice, &mut bob, Version::Two);
            let recipients = alice.recipients(&[BOB]);
            let message = alice
                .encrypt(Version::Two, &recipients, Some(b"before"))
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
        let recipients = alice.recipients(&[BOB]);
        let message = alice
            .encrypt(Version::Two, &recipients, Some(b"after"))
            .unwrap();
        assert_eq!(text(&bob.decrypt(ALICE, &message).unwrap()), Some("after"));
        assert!(Omemo::open(dir.path(), [0u8; 32]).is_err());
    }

    #[test]
    fn archived_messages_are_saved_together() {
        let dir = tempfile::tempdir().unwrap();
        let key = [42u8; 32];
        let mut bob = Omemo::in_memory();
        let mut alice = Omemo::open(dir.path(), key).unwrap();
        introduce(&mut alice, &mut bob, Version::Two);
        let recipients = alice.recipients(&[BOB]);
        let hello = alice
            .encrypt(Version::Two, &recipients, Some(b"hello"))
            .unwrap();
        bob.decrypt(ALICE, &hello).unwrap();
        bob.set_device_list(Version::Two, ALICE, vec![alice.device_id()])
            .unwrap();
        let to_alice = bob.recipients(&[ALICE]);
        let sent: Vec<Encrypted> = [b"one", b"two"]
            .iter()
            .map(|body| {
                bob.encrypt(Version::Two, &to_alice, Some(body.as_slice()))
                    .unwrap()
            })
            .collect();
        let state = || std::fs::read(dir.path().join(STATE_FILE)).unwrap();
        let before = state();
        for message in &sent {
            alice.decrypt_archived(BOB, message).unwrap();
        }
        assert_eq!(state(), before, "not written with each message");
        // Had the app ended here, the messages could be read again.
        let mut again = Omemo::open(dir.path(), key).unwrap();
        assert_eq!(text(&again.decrypt(BOB, &sent[0]).unwrap()), Some("one"));
        alice.save_unsaved().unwrap();
        let mut later = Omemo::open(dir.path(), key).unwrap();
        assert!(later.decrypt(BOB, &sent[1]).is_err(), "already read");
    }

    #[test]
    fn used_pre_keys_are_replaced_in_both_bundles() {
        let (mut alice, mut bob) = (Omemo::in_memory(), Omemo::in_memory());
        for version in Version::ALL {
            assert!(bob.bundle_needs_publishing(version));
            bob.bundle_published(version).unwrap();
            assert!(!bob.bundle_needs_publishing(version));
        }
        introduce(&mut alice, &mut bob, Version::Two);
        let recipients = alice.recipients(&[BOB]);
        let message = alice
            .encrypt(Version::Two, &recipients, Some(b"x"))
            .unwrap();
        bob.decrypt(ALICE, &message).unwrap();
        for version in Version::ALL {
            assert!(bob.bundle_needs_publishing(version));
            assert_eq!(bob.bundle(version).pre_keys.len(), PRE_KEYS);
        }
    }

    #[test]
    fn the_omemo_2_identity_is_the_legacy_one() {
        let mut bob = Omemo::in_memory();
        let legacy = bob.bundle(Version::Legacy);
        let two = bob.bundle(Version::Two);
        let ed = two.identity_ed25519.unwrap();
        assert_eq!(PublicKey::from_ed25519(&ed).unwrap(), legacy.identity);
        // Our signature is a valid Ed25519 signature by that key.
        assert!(verify_ed25519(&ed, &two.signed_pre_key.0, &two.signature));
    }
}
