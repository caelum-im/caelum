//! On-disk account list and secret storage.
//!
//! Non-secret account metadata lives in `accounts.json` under the data
//! directory. Secrets (Matrix session tokens, store passphrases, XMPP
//! passwords) go to the OS credential store on desktop. On Android they go to
//! `secrets.sealed`, encrypted by a [`SecretSealer`] whose key the Android
//! Keystore holds. On desktop when no credential store is reachable, they go
//! to `secrets.json` in the data directory with owner-only permissions. In
//! the browser, files are those of [`crate::fs`], kept in the page's
//! storage, and secrets go to `secrets.json` there, as other web clients keep
//! their tokens.

use crate::fs;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::model::{AccountId, Protocol};

const SERVICE: &str = "rocks.conflux.Conflux";
/// The credential store service before Conflux took its own domain. A
/// secret still there moves to [`SERVICE`] when it is first read.
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
const OLD_SERVICE: &str = "im.conflux.Conflux";
const PLAIN_SECRETS: &str = "secrets.json";
const SEALED_SECRETS: &str = "secrets.sealed";

/// Encrypts the secrets file with a key the platform keeps out of reach of
/// the app's files, such as a key in the Android Keystore.
pub trait SecretSealer: Send + Sync {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>>;
    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>>;
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct StoredAccount {
    pub id: AccountId,
    pub protocol: Protocol,
    /// MXID or bare JID, known after the first successful login.
    pub user_id: String,
    /// Homeserver (Matrix) or host override (XMPP); may be empty.
    #[serde(default)]
    pub server: String,
}

#[derive(Clone)]
pub struct Storage {
    inner: Arc<Inner>,
}

struct Inner {
    root: PathBuf,
    use_keyring: bool,
    sealer: Option<Arc<dyn SecretSealer>>,
    lock: std::sync::Mutex<()>,
}

impl Storage {
    /// Storage rooted at `root`. `use_keyring` selects the OS credential
    /// store for secrets where one exists.
    pub fn new(root: impl Into<PathBuf>, use_keyring: bool) -> Result<Self> {
        let root = root.into();
        fs::set_persistent_root(&root);
        fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
        Ok(Self {
            inner: Arc::new(Inner {
                root,
                use_keyring,
                sealer: None,
                lock: std::sync::Mutex::new(()),
            }),
        })
    }

    /// Storage rooted at `root` whose secrets file `sealer` encrypts. A
    /// plaintext `secrets.json` left by an earlier version is moved into the
    /// sealed file.
    pub fn sealed(root: impl Into<PathBuf>, sealer: Arc<dyn SecretSealer>) -> Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
        let storage = Self {
            inner: Arc::new(Inner {
                root,
                use_keyring: false,
                sealer: Some(sealer),
                lock: std::sync::Mutex::new(()),
            }),
        };
        if fs::exists(storage.inner.root.join(PLAIN_SECRETS)) {
            let _guard = storage.inner.lock.lock().unwrap_or_else(|e| e.into_inner());
            let secrets = storage.load_file_secrets();
            match storage.store_file_secrets(&secrets) {
                Ok(()) => log::info!("moved secrets into {SEALED_SECRETS}"),
                Err(e) => log::error!("could not seal {PLAIN_SECRETS}, keeping it: {e:#}"),
            }
        }
        Ok(storage)
    }

    /// The per-user data directory on desktop (`$XDG_DATA_HOME/conflux`,
    /// `%APPDATA%\conflux`).
    #[cfg(not(any(target_os = "android", target_family = "wasm")))]
    pub fn default_root() -> Option<PathBuf> {
        if let Some(dir) = std::env::var_os("CONFLUX_DATA_DIR") {
            return Some(PathBuf::from(dir));
        }
        dirs::data_dir().map(|d| d.join("conflux"))
    }

    /// The data directory in the browser, whose files persist in the page's
    /// storage.
    #[cfg(target_family = "wasm")]
    pub fn default_root() -> Option<PathBuf> {
        Some(PathBuf::from("/conflux"))
    }

    pub fn root(&self) -> &Path {
        &self.inner.root
    }

    /// Directory for one account's protocol stores (created on demand).
    pub fn account_dir(&self, id: &AccountId) -> Result<PathBuf> {
        let dir = self.inner.root.join("accounts").join(&id.0);
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    pub fn load_accounts(&self) -> Vec<StoredAccount> {
        let path = self.inner.root.join("accounts.json");
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                log::error!("ignoring unreadable {}: {e}", path.display());
                Vec::new()
            }),
            Err(_) => Vec::new(),
        }
    }

    /// Inserts or replaces an account by id.
    pub fn save_account(&self, account: StoredAccount) -> Result<()> {
        let _guard = self.inner.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut accounts = self.load_accounts();
        match accounts.iter_mut().find(|a| a.id == account.id) {
            Some(existing) => *existing = account,
            None => accounts.push(account),
        }
        self.write_json("accounts.json", &accounts, false)
    }

    /// Removes the account, its secrets and its protocol stores.
    pub fn remove_account(&self, id: &AccountId) -> Result<()> {
        {
            let _guard = self.inner.lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut accounts = self.load_accounts();
            accounts.retain(|a| &a.id != id);
            self.write_json("accounts.json", &accounts, false)?;
        }
        for key in SECRET_KEYS {
            self.delete_secret(id, key);
        }
        let dir = self.inner.root.join("accounts").join(&id.0);
        if fs::exists(&dir) {
            fs::remove_dir_all(&dir)?;
        }
        Ok(())
    }

    pub fn set_secret(&self, id: &AccountId, key: &str, value: &str) -> Result<()> {
        if self.inner.use_keyring {
            match keyring_set(id, key, value) {
                Ok(()) => return Ok(()),
                Err(e) => log::warn!("credential store unavailable, using secrets.json: {e}"),
            }
        }
        let _guard = self.inner.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut secrets = self.load_file_secrets();
        secrets.insert(secret_name(id, key), value.to_owned());
        self.store_file_secrets(&secrets)
    }

    pub fn secret(&self, id: &AccountId, key: &str) -> Option<String> {
        if self.inner.use_keyring
            && let Some(value) = keyring_get(id, key)
        {
            return Some(value);
        }
        self.load_file_secrets().remove(&secret_name(id, key))
    }

    pub fn delete_secret(&self, id: &AccountId, key: &str) {
        if self.inner.use_keyring {
            keyring_delete(id, key);
        }
        let _guard = self.inner.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut secrets = self.load_file_secrets();
        if secrets.remove(&secret_name(id, key)).is_some()
            && let Err(e) = self.store_file_secrets(&secrets)
        {
            log::error!("could not update the secrets file: {e:#}");
        }
    }

    /// The secrets in the secrets file. With a sealer, a plaintext file not
    /// yet moved into the sealed one is read as well.
    fn load_file_secrets(&self) -> BTreeMap<String, String> {
        let plain = fs::read(self.inner.root.join(PLAIN_SECRETS))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        let Some(sealer) = &self.inner.sealer else {
            return plain.unwrap_or_default();
        };
        let mut secrets = plain.unwrap_or_default();
        let path = self.inner.root.join(SEALED_SECRETS);
        match fs::read(&path) {
            Ok(sealed) => match sealer
                .open(&sealed)
                .and_then(|b| Ok(serde_json::from_slice::<BTreeMap<String, String>>(&b)?))
            {
                Ok(opened) => secrets.extend(opened),
                // The key is gone, say after a restore to another device.
                // The accounts sign in again; the next write replaces the file.
                Err(e) => log::error!("cannot open {}: {e:#}", path.display()),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::error!("cannot read {}: {e}", path.display()),
        }
        secrets
    }

    fn store_file_secrets(&self, secrets: &BTreeMap<String, String>) -> Result<()> {
        let Some(sealer) = &self.inner.sealer else {
            return self.write_json(PLAIN_SECRETS, secrets, true);
        };
        let sealed = sealer.seal(&serde_json::to_vec(secrets)?)?;
        let path = self.inner.root.join(SEALED_SECRETS);
        let tmp = path.with_extension("sealed.tmp");
        write_file(&tmp, &sealed, true)?;
        fs::rename(&tmp, &path)?;
        let plain = self.inner.root.join(PLAIN_SECRETS);
        if fs::exists(&plain) {
            fs::remove_file(&plain).with_context(|| format!("removing {}", plain.display()))?;
        }
        Ok(())
    }

    fn write_json<T: Serialize>(&self, name: &str, value: &T, private: bool) -> Result<()> {
        let path = self.inner.root.join(name);
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(value)?;
        write_file(&tmp, &bytes, private)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }
}

/// Secret keys backends use. Listed so account removal can delete them all.
pub mod secret_keys {
    pub const MATRIX_SESSION: &str = "matrix-session";
    pub const MATRIX_STORE_PASSPHRASE: &str = "matrix-store-passphrase";
    pub const XMPP_PASSWORD: &str = "xmpp-password";
    /// The key that encrypts the OMEMO state files.
    pub const XMPP_OMEMO_KEY: &str = "xmpp-omemo-key";
}

const SECRET_KEYS: [&str; 4] = [
    secret_keys::MATRIX_SESSION,
    secret_keys::MATRIX_STORE_PASSPHRASE,
    secret_keys::XMPP_PASSWORD,
    secret_keys::XMPP_OMEMO_KEY,
];

fn secret_name(id: &AccountId, key: &str) -> String {
    format!("{}/{key}", id.0)
}

#[cfg(all(unix, not(target_family = "wasm")))]
fn write_file(path: &Path, bytes: &[u8], private: bool) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    if private {
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(any(not(unix), target_family = "wasm"))]
fn write_file(path: &Path, bytes: &[u8], _private: bool) -> Result<()> {
    // %APPDATA% is already per-user on Windows, and the browser's storage
    // per site.
    fs::write(path, bytes)?;
    Ok(())
}

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
fn keyring_entry(id: &AccountId, key: &str) -> keyring::Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, &secret_name(id, key))
}

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
fn old_keyring_entry(id: &AccountId, key: &str) -> keyring::Result<keyring::Entry> {
    keyring::Entry::new(OLD_SERVICE, &secret_name(id, key))
}

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
fn keyring_set(id: &AccountId, key: &str, value: &str) -> Result<()> {
    keyring_entry(id, key)?.set_password(value)?;
    Ok(())
}

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
fn keyring_get(id: &AccountId, key: &str) -> Option<String> {
    if let Some(value) = keyring_entry(id, key)
        .ok()
        .and_then(|e| e.get_password().ok())
    {
        return Some(value);
    }
    let old = old_keyring_entry(id, key).ok()?;
    let value = old.get_password().ok()?;
    // Keep the old copy unless the new one was written.
    match keyring_set(id, key, &value) {
        Ok(()) => {
            let _ = old.delete_credential();
        }
        Err(e) => log::warn!("could not move a secret to {SERVICE}: {e:#}"),
    }
    Some(value)
}

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
fn keyring_delete(id: &AccountId, key: &str) {
    for entry in [keyring_entry(id, key), old_keyring_entry(id, key)]
        .into_iter()
        .flatten()
    {
        let _ = entry.delete_credential();
    }
}

#[cfg(any(target_os = "android", target_family = "wasm"))]
fn keyring_set(_: &AccountId, _: &str, _: &str) -> Result<()> {
    let _ = SERVICE;
    anyhow::bail!("no credential store on this platform")
}

#[cfg(any(target_os = "android", target_family = "wasm"))]
fn keyring_get(_: &AccountId, _: &str) -> Option<String> {
    None
}

#[cfg(any(target_os = "android", target_family = "wasm"))]
fn keyring_delete(_: &AccountId, _: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(id: &str) -> StoredAccount {
        StoredAccount {
            id: AccountId(id.into()),
            protocol: Protocol::Xmpp,
            user_id: "a@example.org".into(),
            server: String::new(),
        }
    }

    #[test]
    fn accounts_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        storage.save_account(account("one")).unwrap();
        storage.save_account(account("two")).unwrap();
        let mut changed = account("one");
        changed.user_id = "b@example.org".into();
        storage.save_account(changed.clone()).unwrap();
        assert_eq!(storage.load_accounts(), vec![changed, account("two")]);
    }

    #[test]
    fn file_secrets_and_removal() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let id = AccountId("one".into());
        storage.save_account(account("one")).unwrap();
        storage
            .set_secret(&id, secret_keys::XMPP_PASSWORD, "hunter2")
            .unwrap();
        assert_eq!(
            storage.secret(&id, secret_keys::XMPP_PASSWORD).as_deref(),
            Some("hunter2")
        );
        let account_dir = storage.account_dir(&id).unwrap();
        storage.remove_account(&id).unwrap();
        assert!(storage.secret(&id, secret_keys::XMPP_PASSWORD).is_none());
        assert!(storage.load_accounts().is_empty());
        assert!(!account_dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn secrets_file_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        storage
            .set_secret(&AccountId("x".into()), "k", "v")
            .unwrap();
        let mode = std::fs::metadata(dir.path().join("secrets.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    /// Reverses the bytes and adds a marker; fails while `broken` is set.
    #[derive(Default)]
    struct FakeSealer {
        broken: std::sync::atomic::AtomicBool,
    }

    impl FakeSealer {
        fn check(&self) -> Result<()> {
            if self.broken.load(std::sync::atomic::Ordering::Relaxed) {
                anyhow::bail!("key unavailable");
            }
            Ok(())
        }
    }

    impl SecretSealer for FakeSealer {
        fn seal(&self, plain: &[u8]) -> Result<Vec<u8>> {
            self.check()?;
            let mut out = b"sealed:".to_vec();
            out.extend(plain.iter().rev());
            Ok(out)
        }

        fn open(&self, sealed: &[u8]) -> Result<Vec<u8>> {
            self.check()?;
            let body = sealed.strip_prefix(b"sealed:").context("not sealed")?;
            Ok(body.iter().rev().copied().collect())
        }
    }

    fn sealed_file(dir: &Path) -> Vec<u8> {
        std::fs::read(dir.join(SEALED_SECRETS)).unwrap()
    }

    #[test]
    fn sealed_secrets_never_reach_disk_in_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::sealed(dir.path(), Arc::new(FakeSealer::default())).unwrap();
        let id = AccountId("one".into());
        storage
            .set_secret(&id, secret_keys::XMPP_PASSWORD, "hunter2")
            .unwrap();
        assert_eq!(
            storage.secret(&id, secret_keys::XMPP_PASSWORD).as_deref(),
            Some("hunter2")
        );
        assert!(!dir.path().join(PLAIN_SECRETS).exists());
        let sealed = sealed_file(dir.path());
        assert!(sealed.starts_with(b"sealed:"));
        assert!(!String::from_utf8_lossy(&sealed).contains("hunter2"));

        storage.delete_secret(&id, secret_keys::XMPP_PASSWORD);
        assert!(storage.secret(&id, secret_keys::XMPP_PASSWORD).is_none());
    }

    #[test]
    fn plaintext_secrets_move_into_the_sealed_file() {
        let dir = tempfile::tempdir().unwrap();
        let id = AccountId("one".into());
        Storage::new(dir.path(), false)
            .unwrap()
            .set_secret(&id, secret_keys::MATRIX_SESSION, "token")
            .unwrap();
        assert!(dir.path().join(PLAIN_SECRETS).exists());

        let storage = Storage::sealed(dir.path(), Arc::new(FakeSealer::default())).unwrap();
        assert!(!dir.path().join(PLAIN_SECRETS).exists());
        assert!(sealed_file(dir.path()).starts_with(b"sealed:"));
        assert_eq!(
            storage.secret(&id, secret_keys::MATRIX_SESSION).as_deref(),
            Some("token")
        );
    }

    #[test]
    fn a_failed_move_keeps_the_plaintext_until_sealing_works() {
        let dir = tempfile::tempdir().unwrap();
        let id = AccountId("one".into());
        Storage::new(dir.path(), false)
            .unwrap()
            .set_secret(&id, secret_keys::MATRIX_SESSION, "token")
            .unwrap();

        let sealer = Arc::new(FakeSealer::default());
        sealer
            .broken
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let storage = Storage::sealed(dir.path(), sealer.clone()).unwrap();
        assert!(dir.path().join(PLAIN_SECRETS).exists());
        assert_eq!(
            storage.secret(&id, secret_keys::MATRIX_SESSION).as_deref(),
            Some("token")
        );
        assert!(
            storage
                .set_secret(&id, secret_keys::XMPP_PASSWORD, "pw")
                .is_err()
        );

        sealer
            .broken
            .store(false, std::sync::atomic::Ordering::Relaxed);
        storage
            .set_secret(&id, secret_keys::XMPP_PASSWORD, "pw")
            .unwrap();
        assert!(!dir.path().join(PLAIN_SECRETS).exists());
        assert_eq!(
            storage.secret(&id, secret_keys::MATRIX_SESSION).as_deref(),
            Some("token")
        );
        assert_eq!(
            storage.secret(&id, secret_keys::XMPP_PASSWORD).as_deref(),
            Some("pw")
        );
    }

    #[test]
    fn a_lost_key_means_signing_in_again() {
        let dir = tempfile::tempdir().unwrap();
        let id = AccountId("one".into());
        let sealer = Arc::new(FakeSealer::default());
        let storage = Storage::sealed(dir.path(), sealer.clone()).unwrap();
        storage
            .set_secret(&id, secret_keys::MATRIX_SESSION, "token")
            .unwrap();

        sealer
            .broken
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(storage.secret(&id, secret_keys::MATRIX_SESSION).is_none());

        // A new key replaces the unreadable file on the next write.
        std::fs::write(dir.path().join(SEALED_SECRETS), b"garbage").unwrap();
        sealer
            .broken
            .store(false, std::sync::atomic::Ordering::Relaxed);
        storage
            .set_secret(&id, secret_keys::MATRIX_SESSION, "new")
            .unwrap();
        assert_eq!(
            storage.secret(&id, secret_keys::MATRIX_SESSION).as_deref(),
            Some("new")
        );
    }
}
