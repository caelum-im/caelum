// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Files, as `std::fs` gives them on native platforms.
//!
//! The browser has no file system. There, files live in memory, and those
//! under a persistent root (see [`set_persistent_root`]) are also kept in
//! the page's IndexedDB, so that accounts, secrets, drafts and XMPP state
//! outlive the tab: `load` reads them back before anything else runs.
//! Downloads, recordings and other caches, in the folders
//! [`TRANSIENT_DIRS`] names, stay in memory only. Matrix keeps its own
//! stores in IndexedDB through matrix-sdk.

use std::io;
use std::path::{Path, PathBuf};

/// Folders under the persistent root whose files are caches, kept in
/// memory only in the browser.
pub const TRANSIENT_DIRS: [&str; 6] = [
    "media",
    "saving",
    "recordings",
    "avatars",
    "stickers",
    "matrix",
];

#[cfg(not(target_family = "wasm"))]
pub use std::fs::{create_dir_all, read, read_to_string, remove_dir_all, remove_file, rename};

/// Where files persist across visits in the browser, once [`load`] has
/// read them. Does nothing on native platforms, where every file does.
pub fn set_persistent_root(root: &Path) {
    #[cfg(target_family = "wasm")]
    web::set_persistent_root(root);
    #[cfg(not(target_family = "wasm"))]
    let _ = root;
}

/// Writes a whole file, replacing it.
pub fn write(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> io::Result<()> {
    #[cfg(not(target_family = "wasm"))]
    {
        std::fs::write(path, contents)
    }
    #[cfg(target_family = "wasm")]
    {
        web::write(path.as_ref(), contents.as_ref().to_vec())
    }
}

/// Whether a file or folder is at `path`.
pub fn exists(path: impl AsRef<Path>) -> bool {
    #[cfg(not(target_family = "wasm"))]
    {
        path.as_ref().exists()
    }
    #[cfg(target_family = "wasm")]
    {
        web::exists(path.as_ref())
    }
}

/// Whether a file, not a folder, is at `path`.
pub fn is_file(path: impl AsRef<Path>) -> bool {
    #[cfg(not(target_family = "wasm"))]
    {
        path.as_ref().is_file()
    }
    #[cfg(target_family = "wasm")]
    {
        web::len(path.as_ref()).is_ok()
    }
}

/// The size of the file at `path`, in bytes.
pub fn len(path: impl AsRef<Path>) -> io::Result<u64> {
    #[cfg(not(target_family = "wasm"))]
    {
        Ok(std::fs::metadata(path)?.len())
    }
    #[cfg(target_family = "wasm")]
    {
        web::len(path.as_ref())
    }
}

/// A file in a folder, as [`read_dir`] lists it.
pub struct DirEntry {
    pub path: PathBuf,
    /// When it was last written.
    pub modified: Option<web_time::SystemTime>,
}

/// The files directly in the folder at `path`.
pub fn read_dir(path: impl AsRef<Path>) -> io::Result<Vec<DirEntry>> {
    #[cfg(not(target_family = "wasm"))]
    {
        std::fs::read_dir(path)?
            .map(|entry| {
                let entry = entry?;
                let modified = entry.metadata().ok().and_then(|m| m.modified().ok());
                Ok(DirEntry {
                    path: entry.path(),
                    modified,
                })
            })
            .collect()
    }
    #[cfg(target_family = "wasm")]
    {
        Ok(web::read_dir(path.as_ref()))
    }
}

/// Opens a file to read from its start.
pub fn open(path: impl AsRef<Path>) -> io::Result<Box<dyn io::Read + Send>> {
    #[cfg(not(target_family = "wasm"))]
    {
        Ok(Box::new(std::fs::File::open(path)?))
    }
    #[cfg(target_family = "wasm")]
    {
        Ok(Box::new(io::Cursor::new(read(path)?)))
    }
}

/// Writes `contents` to `path` through a sibling file, so that the file is
/// either all old or all new.
pub fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    write(&partial, contents)?;
    rename(partial, path)
}

#[cfg(target_family = "wasm")]
pub use web::{
    close, create_dir_all, indexed_db, load, read, read_to_string, remove_dir_all, remove_file,
    rename,
};

#[cfg(target_family = "wasm")]
mod web {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::io;
    use std::path::{Component, Path, PathBuf};
    use std::sync::{Mutex, MutexGuard};

    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::prelude::*;
    use web_sys::{
        IdbDatabase, IdbFactory, IdbOpenDbRequest, IdbRequest, IdbTransaction, IdbTransactionMode,
    };
    use web_time::SystemTime;

    use super::{DirEntry, TRANSIENT_DIRS};

    /// The object store that keeps files, by path, in the IndexedDB database
    /// `anemo-files` or `vireo-files`.
    const STORE: &str = "files";

    struct File {
        contents: Vec<u8>,
        modified: SystemTime,
    }

    #[derive(Default)]
    struct Files {
        files: BTreeMap<PathBuf, File>,
        dirs: std::collections::BTreeSet<PathBuf>,
        persistent_root: Option<PathBuf>,
    }

    static FILES: Mutex<Option<Files>> = Mutex::new(None);

    /// The open database, and what reports a write that failed.
    struct Database {
        database: IdbDatabase,
        on_abort: Closure<dyn FnMut(web_sys::Event)>,
    }

    thread_local! {
        static DB: RefCell<Option<Database>> = const { RefCell::new(None) };
    }

    fn files() -> MutexGuard<'static, Option<Files>> {
        let mut guard = FILES.lock().unwrap_or_else(|e| e.into_inner());
        guard.get_or_insert_with(Files::default);
        guard
    }

    fn with<T>(f: impl FnOnce(&mut Files) -> T) -> T {
        f(files().as_mut().expect("initialized"))
    }

    /// `path` without `.` and `..` parts, so one file has one key.
    fn normalize(path: &Path) -> PathBuf {
        let mut out = PathBuf::from("/");
        for component in path.components() {
            match component {
                Component::Normal(part) => out.push(part),
                Component::ParentDir => {
                    out.pop();
                }
                _ => {}
            }
        }
        out
    }

    fn not_found(path: &Path) -> io::Error {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{}: no such file", path.display()),
        )
    }

    fn describe(error: &JsValue) -> String {
        error
            .dyn_ref::<js_sys::Error>()
            .map(|e| String::from(e.message()))
            .or_else(|| error.as_string())
            .unwrap_or_else(|| format!("{error:?}"))
    }

    /// The result of an IndexedDB request, once it has one.
    async fn done(request: &IdbRequest) -> Result<JsValue, String> {
        let promise = js_sys::Promise::new(&mut |resolve, reject| {
            let succeeded = request.clone();
            let success = Closure::once_into_js(move |_: web_sys::Event| {
                let _ = resolve.call1(&JsValue::NULL, &succeeded.result().unwrap_or_default());
            });
            let failed = request.clone();
            let failure = Closure::once_into_js(move |_: web_sys::Event| {
                let error = failed
                    .error()
                    .ok()
                    .flatten()
                    .map(|e| JsValue::from_str(&format!("{}: {}", e.name(), e.message())))
                    .unwrap_or_else(|| JsValue::from_str("unknown error"));
                let _ = reject.call1(&JsValue::NULL, &error);
            });
            request.set_onsuccess(Some(success.unchecked_ref()));
            request.set_onerror(Some(failure.unchecked_ref()));
        });
        wasm_bindgen_futures::JsFuture::from(promise)
            .await
            .map_err(|e| describe(&e))
    }

    async fn open() -> Result<IdbDatabase, String> {
        let factory = indexed_db().ok_or("this browser keeps no IndexedDB here")?;
        let request: IdbOpenDbRequest = factory
            .open_with_u32(&format!("{}-files", crate::app().slug), 1)
            .map_err(|e| describe(&e))?;
        let upgrade = Closure::once_into_js(move |event: web_sys::Event| {
            let Some(request) = event
                .target()
                .and_then(|t| t.dyn_into::<IdbOpenDbRequest>().ok())
            else {
                return;
            };
            let Ok(database) = request.result().and_then(|r| r.dyn_into::<IdbDatabase>()) else {
                return;
            };
            if !database.object_store_names().contains(STORE)
                && let Err(e) = database.create_object_store(STORE)
            {
                log::error!("cannot make the file store: {}", describe(&e));
            }
        });
        request.set_onupgradeneeded(Some(upgrade.unchecked_ref()));
        done(&request)
            .await?
            .dyn_into()
            .map_err(|_| "IndexedDB opened no database".to_owned())
    }

    /// The browser's databases, in a page as in a service worker.
    pub fn indexed_db() -> Option<IdbFactory> {
        js_sys::Reflect::get(&js_sys::global(), &"indexedDB".into())
            .ok()?
            .dyn_into()
            .ok()
    }

    /// Lets the database go, and forgets the files read from it: another
    /// page or worker may change them now. Until the next [`load`], nothing
    /// is kept.
    pub fn close() {
        if let Some(db) = DB.take() {
            // After the writes under way.
            db.database.close();
        }
        *files() = None;
    }

    /// Reads the files kept in IndexedDB, and keeps writes there from now
    /// on. Call it before anything reads a file, once, or again after
    /// [`close`].
    pub async fn load() -> Result<(), String> {
        let database = open()
            .await
            .map_err(|e| format!("cannot open IndexedDB: {e}"))?;
        let transaction = database
            .transaction_with_str(STORE)
            .map_err(|e| describe(&e))?;
        let store = transaction.object_store(STORE).map_err(|e| describe(&e))?;
        // Both requests go out before either is awaited, so the
        // transaction stays open for the second; both list by key.
        let keys = store.get_all_keys().map_err(|e| describe(&e))?;
        let values = store.get_all().map_err(|e| describe(&e))?;
        let keys: js_sys::Array = done(&keys).await?.unchecked_into();
        let values: js_sys::Array = done(&values).await?.unchecked_into();
        with(|files| {
            for (key, value) in keys.iter().zip(values.iter()) {
                let (Some(path), Ok(bytes)) =
                    (key.as_string(), value.dyn_into::<js_sys::Uint8Array>())
                else {
                    continue;
                };
                let path = PathBuf::from(path);
                files.add_parents(&path);
                files.files.insert(
                    path,
                    File {
                        contents: bytes.to_vec(),
                        modified: SystemTime::now(),
                    },
                );
            }
        });
        let on_abort = Closure::new(|event: web_sys::Event| {
            let error = event
                .target()
                .and_then(|t| t.dyn_into::<IdbTransaction>().ok())
                .and_then(|t| t.error())
                .map(|e| format!("{}: {}", e.name(), e.message()))
                .unwrap_or_else(|| "aborted".to_owned());
            log::error!("could not keep a file in IndexedDB: {error}");
        });
        DB.set(Some(Database { database, on_abort }));
        Ok(())
    }

    /// Writes a file's contents to IndexedDB, or deletes it there. The
    /// write finishes after this returns; one that fails is logged.
    fn keep(path: &Path, contents: Option<&[u8]>) {
        DB.with_borrow(|db| {
            let Some(db) = db else {
                return;
            };
            let result = (|| -> Result<(), JsValue> {
                let transaction = db
                    .database
                    .transaction_with_str_and_mode(STORE, IdbTransactionMode::Readwrite)?;
                transaction.set_onabort(Some(db.on_abort.as_ref().unchecked_ref()));
                let store = transaction.object_store(STORE)?;
                let key = JsValue::from_str(&path.to_string_lossy());
                match contents {
                    Some(bytes) => store.put_with_key(&js_sys::Uint8Array::from(bytes), &key)?,
                    None => store.delete(&key)?,
                };
                Ok(())
            })();
            if let Err(e) = result {
                log::error!(
                    "could not keep {} in IndexedDB: {}",
                    path.display(),
                    describe(&e)
                );
            }
        });
    }

    impl Files {
        fn persists(&self, path: &Path) -> bool {
            let Some(root) = &self.persistent_root else {
                return false;
            };
            let Ok(rest) = path.strip_prefix(root) else {
                return false;
            };
            !rest.components().any(|c| match c {
                Component::Normal(part) => TRANSIENT_DIRS.iter().any(|d| part == *d),
                _ => false,
            }) && !rest.to_string_lossy().ends_with(".partial")
        }

        fn save(&self, path: &Path) {
            if self.persists(path) {
                keep(path, self.files.get(path).map(|f| f.contents.as_slice()));
            }
        }

        fn add_parents(&mut self, path: &Path) {
            let mut dir = path.parent();
            while let Some(d) = dir {
                if !self.dirs.insert(d.to_owned()) {
                    break;
                }
                dir = d.parent();
            }
        }
    }

    pub fn set_persistent_root(root: &Path) {
        if DB.with_borrow(Option::is_none) {
            log::warn!("files were not loaded: nothing is kept after the tab closes");
        }
        let root = normalize(root);
        with(|files| {
            files.dirs.insert(root.clone());
            files.persistent_root = Some(root);
        });
    }

    pub fn write(path: &Path, contents: Vec<u8>) -> io::Result<()> {
        let path = normalize(path);
        with(|files| {
            files.add_parents(&path);
            files.files.insert(
                path.clone(),
                File {
                    contents,
                    modified: SystemTime::now(),
                },
            );
            files.save(&path);
        });
        Ok(())
    }

    pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
        let path = normalize(path.as_ref());
        with(|files| {
            files
                .files
                .get(&path)
                .map(|f| f.contents.clone())
                .ok_or_else(|| not_found(&path))
        })
    }

    pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
        String::from_utf8(read(path)?).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    pub fn len(path: &Path) -> io::Result<u64> {
        let path = normalize(path);
        with(|files| {
            files
                .files
                .get(&path)
                .map(|f| f.contents.len() as u64)
                .ok_or_else(|| not_found(&path))
        })
    }

    pub fn exists(path: &Path) -> bool {
        let path = normalize(path);
        with(|files| files.files.contains_key(&path) || files.dirs.contains(&path))
    }

    pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
        let from = normalize(from.as_ref());
        let to = normalize(to.as_ref());
        with(|files| {
            let file = files.files.remove(&from).ok_or_else(|| not_found(&from))?;
            files.save(&from);
            files.add_parents(&to);
            files.files.insert(to.clone(), file);
            files.save(&to);
            Ok(())
        })
    }

    pub fn remove_file(path: impl AsRef<Path>) -> io::Result<()> {
        let path = normalize(path.as_ref());
        with(|files| {
            files.files.remove(&path).ok_or_else(|| not_found(&path))?;
            files.save(&path);
            Ok(())
        })
    }

    pub fn create_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
        let path = normalize(path.as_ref());
        with(|files| {
            files.add_parents(&path.join("x"));
        });
        Ok(())
    }

    pub fn remove_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
        let path = normalize(path.as_ref());
        with(|files| {
            let gone: Vec<PathBuf> = files
                .files
                .keys()
                .filter(|p| p.starts_with(&path))
                .cloned()
                .collect();
            for file in gone {
                files.files.remove(&file);
                files.save(&file);
            }
            files.dirs.retain(|d| !d.starts_with(&path));
            Ok(())
        })
    }

    pub fn read_dir(path: &Path) -> Vec<DirEntry> {
        let path = normalize(path);
        with(|files| {
            files
                .files
                .iter()
                .filter(|(p, _)| p.parent() == Some(path.as_path()))
                .map(|(p, f)| DirEntry {
                    path: p.clone(),
                    modified: Some(f.modified),
                })
                .collect()
        })
    }
}
