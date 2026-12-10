//! On-disk account list and secret storage.
//!
//! Non-secret account metadata lives in `accounts.json` under the data
//! directory. Secrets (Matrix session tokens, store passphrases, XMPP
//! passwords) go to the OS credential store on desktop. On Android, and on
//! desktop when no credential store is reachable, they go to `secrets.json`
//! in the app-private data directory with owner-only permissions.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::model::{AccountId, Protocol};

const SERVICE: &str = "im.conflux.Conflux";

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
    lock: std::sync::Mutex<()>,
}

impl Storage {
    /// Storage rooted at `root`. `use_keyring` selects the OS credential
    /// store for secrets where one exists.
    pub fn new(root: impl Into<PathBuf>, use_keyring: bool) -> Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
        Ok(Self {
            inner: Arc::new(Inner {
                root,
                use_keyring,
                lock: std::sync::Mutex::new(()),
            }),
        })
    }

    /// The per-user data directory on desktop (`$XDG_DATA_HOME/conflux`,
    /// `%APPDATA%\conflux`).
    #[cfg(not(target_os = "android"))]
    pub fn default_root() -> Option<PathBuf> {
        if let Some(dir) = std::env::var_os("CONFLUX_DATA_DIR") {
            return Some(PathBuf::from(dir));
        }
        dirs::data_dir().map(|d| d.join("conflux"))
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
        if dir.exists() {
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
        self.write_json("secrets.json", &secrets, true)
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
            && let Err(e) = self.write_json("secrets.json", &secrets, true)
        {
            log::error!("could not update secrets.json: {e}");
        }
    }

    fn load_file_secrets(&self) -> BTreeMap<String, String> {
        fs::read(self.inner.root.join("secrets.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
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
}

const SECRET_KEYS: [&str; 3] = [
    secret_keys::MATRIX_SESSION,
    secret_keys::MATRIX_STORE_PASSPHRASE,
    secret_keys::XMPP_PASSWORD,
];

fn secret_name(id: &AccountId, key: &str) -> String {
    format!("{}/{key}", id.0)
}

#[cfg(unix)]
fn write_file(path: &Path, bytes: &[u8], private: bool) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    if private {
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
fn write_file(path: &Path, bytes: &[u8], _private: bool) -> Result<()> {
    // %APPDATA% is already per-user on Windows.
    fs::write(path, bytes)?;
    Ok(())
}

#[cfg(not(target_os = "android"))]
fn keyring_entry(id: &AccountId, key: &str) -> keyring::Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, &secret_name(id, key))
}

#[cfg(not(target_os = "android"))]
fn keyring_set(id: &AccountId, key: &str, value: &str) -> Result<()> {
    keyring_entry(id, key)?.set_password(value)?;
    Ok(())
}

#[cfg(not(target_os = "android"))]
fn keyring_get(id: &AccountId, key: &str) -> Option<String> {
    keyring_entry(id, key).ok()?.get_password().ok()
}

#[cfg(not(target_os = "android"))]
fn keyring_delete(id: &AccountId, key: &str) {
    if let Ok(entry) = keyring_entry(id, key) {
        let _ = entry.delete_credential();
    }
}

#[cfg(target_os = "android")]
fn keyring_set(_: &AccountId, _: &str, _: &str) -> Result<()> {
    let _ = SERVICE;
    anyhow::bail!("no credential store on Android")
}

#[cfg(target_os = "android")]
fn keyring_get(_: &AccountId, _: &str) -> Option<String> {
    None
}

#[cfg(target_os = "android")]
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
        let mode = fs::metadata(dir.path().join("secrets.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
