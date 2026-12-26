// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The pictures of notifications as files, for systems that take no others.

use std::path::{Path, PathBuf};

use caelum_core::app;

/// A folder of pictures, each there for as long as its notification needs it.
pub struct Pictures {
    folder: PathBuf,
    written: u64,
}

impl Pictures {
    /// Starts without the pictures an earlier run left.
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        expect(
            dead_code,
            reason = "only tests are built here, with a folder of their own"
        )
    )]
    pub fn start() -> Self {
        Self::within(&std::env::temp_dir().join(format!("{}.notifications", app().id)))
    }

    fn within(folder: &Path) -> Self {
        if let Err(e) = std::fs::remove_dir_all(folder)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            log::debug!("removing old pictures of notifications: {e}");
        }
        Self {
            folder: folder.to_owned(),
            written: 0,
        }
    }

    /// Writes a PNG to a file of its own: systems may keep showing what a
    /// file had before.
    pub fn write(&mut self, png: &[u8]) -> Option<PathBuf> {
        self.written += 1;
        let path = self.folder.join(format!("{}.png", self.written));
        std::fs::create_dir_all(&self.folder)
            .and_then(|()| std::fs::write(&path, png))
            .inspect_err(|e| log::warn!("a notification's picture: {e}"))
            .ok()?;
        Some(path)
    }
}

/// Removes a picture whose notification is gone.
pub fn remove(picture: &Path) {
    if let Err(e) = std::fs::remove_file(picture)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        log::debug!("removing a notification's picture: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_last_until_removed_or_the_next_start() {
        let folder = std::env::temp_dir().join(format!("caelum-pictures-{}", std::process::id()));
        let mut pictures = Pictures::within(&folder);
        let first = pictures.write(b"one").unwrap();
        let second = pictures.write(b"two").unwrap();
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        assert_eq!(std::fs::read(&second).unwrap(), b"two");
        remove(&first);
        assert!(!first.exists() && second.exists());
        Pictures::within(&folder);
        assert!(!folder.exists());
    }
}
