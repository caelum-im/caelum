//! Facts about a local file the user picked to send.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

use crate::model::AttachmentKind;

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
        let size = std::fs::metadata(path)
            .with_context(|| format!("cannot read {}", path.display()))?
            .len();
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
            .then(|| imagesize::size(path).ok())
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

/// The MIME type a file name suggests, if any.
pub fn guess_mime(name: &str) -> Option<String> {
    mime_guess::from_path(name).first_raw().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::format_size;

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
    fn sizes_read_naturally() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1_500), "1.5 KB");
        assert_eq!(format_size(2_400_000), "2.4 MB");
        assert_eq!(format_size(73_000_000), "73 MB");
    }
}
