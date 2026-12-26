// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Shared media limits and facts about a local file the user picked to send.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

use crate::model::AttachmentKind;

/// Prefer thumbnails for larger files during automatic preview loading.
pub const PREVIEW_LIMIT: u64 = 15_000_000;

/// Commit a download only after the entire file has been written. A sibling
/// temporary file also makes saving a local upload over its source safe.
pub async fn save_attachment(
    path: &Path,
    write: impl FnOnce(&mut dyn std::io::Write) -> std::io::Result<()> + crate::rt::MaybeSend + 'static,
) -> Result<()> {
    let path = path.to_owned();
    crate::rt::spawn_blocking(move || {
        #[cfg(not(target_family = "wasm"))]
        {
            let dir = path.parent().unwrap_or_else(|| Path::new("."));
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            write(file.as_file_mut())?;
            file.persist(path)?;
        }
        #[cfg(target_family = "wasm")]
        {
            let mut bytes = Vec::new();
            write(&mut bytes)?;
            crate::fs::write_atomic(&path, &bytes)?;
        }
        anyhow::Ok(())
    })
    .await
}

/// A file about to be uploaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalFile {
    pub path: PathBuf,
    pub name: String,
    /// Guessed from the file name; `application/octet-stream` if unknown.
    pub mime: String,
    pub size: u64,
    pub kind: AttachmentKind,
    /// Width and height in pixels, read from an image's header.
    pub dimensions: Option<(u32, u32)>,
}

impl LocalFile {
    pub fn read(path: &Path) -> Result<Self> {
        let size =
            crate::fs::len(path).with_context(|| format!("cannot read {}", path.display()))?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_owned());
        let mime = mime_guess::from_path(path)
            .first_raw()
            .unwrap_or("application/octet-stream")
            .to_owned();
        let kind = AttachmentKind::from_mime(&mime);
        let dimensions = (kind == AttachmentKind::Image)
            .then(|| image_size(path))
            .flatten()
            .and_then(|s| Some((u32::try_from(s.width).ok()?, u32::try_from(s.height).ok()?)));
        Ok(Self {
            path: path.to_owned(),
            name,
            mime,
            size,
            kind,
            dimensions,
        })
    }
}

/// An image's size from its header.
fn image_size(path: &Path) -> Option<imagesize::ImageSize> {
    #[cfg(not(target_family = "wasm"))]
    {
        imagesize::size(path).ok()
    }
    #[cfg(target_family = "wasm")]
    {
        imagesize::blob_size(&crate::fs::read(path).ok()?).ok()
    }
}

/// The MIME type a file name suggests, if any.
pub fn guess_mime(name: &str) -> Option<String> {
    mime_guess::from_path(name).first_raw().map(str::to_owned)
}

/// The usual file extension for a MIME type, parameters aside, if any.
pub fn extension_for(mime: &str) -> Option<&'static str> {
    let essence = mime.split(';').next().unwrap_or(mime).trim();
    // mime_guess lists `oga` first, which few players know.
    match essence {
        "audio/ogg" => return Some("ogg"),
        "audio/mp4" => return Some("m4a"),
        "audio/mpeg" => return Some("mp3"),
        "video/mp4" => return Some("mp4"),
        "image/jpeg" => return Some("jpg"),
        _ => {}
    }
    mime_guess::get_mime_extensions_str(essence)?
        .first()
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::format_size;

    #[tokio::test]
    async fn failed_save_preserves_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("download");
        std::fs::write(&path, b"original").unwrap();
        let result = save_attachment(&path, |f| {
            f.write_all(b"partial")?;
            Err(std::io::Error::other("write failed"))
        })
        .await;
        assert!(result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn reads_an_image_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dot.png");
        // A 1×1 PNG.
        let png: &[u8] = &[
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99,
            0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ];
        std::fs::write(&path, png).unwrap();
        let file = LocalFile::read(&path).unwrap();
        assert_eq!(file.name, "dot.png");
        assert_eq!(file.mime, "image/png");
        assert_eq!(file.kind, AttachmentKind::Image);
        assert_eq!(file.dimensions, Some((1, 1)));
        assert_eq!(file.size, png.len() as u64);
    }

    #[test]
    fn waveforms_keep_the_loudest_of_each_stretch() {
        use crate::model::{WAVEFORM_MAX, waveform};
        let levels = [0.1, 0.5, 0.2, 1.0, 0.0, 0.25];
        assert_eq!(waveform(&levels, 3), vec![512, 1024, 256]);
        // Fewer levels than bars stretch over them.
        assert_eq!(
            waveform(&[0.5, 2.0], 4),
            vec![512, 512, WAVEFORM_MAX, WAVEFORM_MAX]
        );
        assert_eq!(waveform(&[0.5, 0.25, 1.0], 64).len(), 64);
        assert!(waveform(&[], 10).is_empty());
    }

    #[test]
    fn extensions_come_from_the_type() {
        assert_eq!(extension_for("audio/ogg; codecs=opus"), Some("ogg"));
        assert_eq!(extension_for("video/webm"), Some("webm"));
        assert_eq!(extension_for("image/png"), Some("png"));
        assert_eq!(extension_for("application/x-unknown-thing"), None);
    }

    #[test]
    fn durations_read_as_clock_times() {
        use crate::model::format_duration;
        assert_eq!(format_duration(7_400), "0:07");
        assert_eq!(format_duration(205_000), "3:25");
        assert_eq!(format_duration(3_723_000), "1:02:03");
    }

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1_500), "1.5 KB");
        assert_eq!(format_size(2_400_000), "2.4 MB");
        assert_eq!(format_size(73_000_000), "73 MB");
    }
}
