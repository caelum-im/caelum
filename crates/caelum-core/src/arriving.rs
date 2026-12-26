// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Files whose start can be used while the rest still downloads, and
//! telling the UI how far a download has come.

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use web_time::{Duration, Instant};

use crate::{ConversationId, EventSink, MediaEvent};

/// How often the UI hears how far a download has come.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// A file on its way, which a [`Sender`] adds to.
pub struct Arriving {
    /// Its size, where the server told it.
    total: Option<u64>,
    content: Mutex<Content>,
    changed: Condvar,
}

enum Content {
    Part(Vec<u8>),
    Whole(Arc<Vec<u8>>),
    /// All of it is on the disk.
    Kept(File),
    /// The rest will not come.
    Failed,
}

impl Content {
    /// How much of it is here, or `None` where nothing is any more.
    fn len(&self) -> Option<u64> {
        match self {
            Self::Part(bytes) => Some(bytes.len() as u64),
            Self::Whole(bytes) => Some(bytes.len() as u64),
            Self::Kept(file) => file.metadata().ok().map(|m| m.len()),
            Self::Failed => None,
        }
    }
}

impl fmt::Debug for Arriving {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Arriving")
            .field("total", &self.total)
            .finish_non_exhaustive()
    }
}

/// Where a file on its way stands, for one waiting for part of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Here,
    OnItsWay,
    /// The file ends before it, or the download failed.
    Never,
}

impl Arriving {
    /// A file of which nothing is here yet.
    pub fn new(total: Option<u64>) -> (Arc<Self>, Sender) {
        let file = Arc::new(Self {
            total,
            content: Mutex::new(Content::Part(Vec::new())),
            changed: Condvar::new(),
        });
        (file.clone(), Sender(file))
    }

    fn lock(&self) -> MutexGuard<'_, Content> {
        self.content.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The size of the whole file, where it is known by now.
    pub fn size(&self) -> Option<u64> {
        match &*self.lock() {
            Content::Part(_) | Content::Failed => self.total,
            whole => whole.len(),
        }
    }

    /// Whether the file is here up to `end`.
    pub fn part(&self, end: u64) -> Part {
        Self::part_of(&self.lock(), end)
    }

    fn part_of(content: &Content, end: u64) -> Part {
        match (content, content.len()) {
            (_, Some(here)) if end <= here => Part::Here,
            (Content::Part(_), _) => Part::OnItsWay,
            _ => Part::Never,
        }
    }

    /// Waits for the file up to `end`, but no longer than `timeout`.
    pub fn wait(&self, end: u64, timeout: Duration) -> Part {
        let (content, _) = self
            .changed
            .wait_timeout_while(self.lock(), timeout, |content| {
                Self::part_of(content, end) == Part::OnItsWay
            })
            .unwrap_or_else(|e| e.into_inner());
        Self::part_of(&content, end)
    }

    /// Reads what is at `at` and is here, which is nothing at the end of
    /// the file.
    pub fn read_at(&self, at: u64, into: &mut [u8]) -> io::Result<usize> {
        let mut content = self.lock();
        let bytes: &[u8] = match &mut *content {
            Content::Part(bytes) => bytes,
            Content::Whole(bytes) => bytes,
            Content::Kept(file) => {
                file.seek(SeekFrom::Start(at))?;
                return file.read(into);
            }
            Content::Failed => return Err(failed()),
        };
        let from = usize::try_from(at).unwrap_or(usize::MAX).min(bytes.len());
        let len = into.len().min(bytes.len() - from);
        into[..len].copy_from_slice(&bytes[from..from + len]);
        Ok(len)
    }

    /// The whole file is now at `path`: it need not stay in memory.
    pub fn kept(&self, path: &Path) {
        match File::open(path) {
            Ok(file) => {
                let mut content = self.lock();
                if matches!(*content, Content::Whole(_)) {
                    *content = Content::Kept(file);
                }
            }
            Err(e) => log::debug!("a downloaded file stays in memory: {e}"),
        }
    }

    /// Reads the file from its start, waiting for what is not here yet.
    pub fn reader(self: &Arc<Self>) -> Reader {
        Reader {
            file: self.clone(),
            at: 0,
        }
    }
}

fn failed() -> io::Error {
    io::Error::other("the download failed")
}

/// Adds to an [`Arriving`] file. The file fails if this goes before
/// [`Self::finish`].
pub struct Sender(Arc<Arriving>);

impl Sender {
    pub fn push(&mut self, chunk: &[u8]) {
        if let Content::Part(bytes) = &mut *self.0.lock() {
            bytes.extend_from_slice(chunk);
        }
        self.0.changed.notify_all();
    }

    /// That was all. Gives the whole file.
    pub fn finish(self) -> Arc<Vec<u8>> {
        let mut content = self.0.lock();
        let bytes = match &mut *content {
            Content::Part(bytes) => Arc::new(std::mem::take(bytes)),
            _ => Arc::default(),
        };
        *content = Content::Whole(bytes.clone());
        bytes
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        let mut content = self.0.lock();
        if let Content::Part(_) = *content {
            *content = Content::Failed;
        }
        drop(content);
        self.0.changed.notify_all();
    }
}

/// See [`Arriving::reader`].
pub struct Reader {
    file: Arc<Arriving>,
    at: u64,
}

impl Read for Reader {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        if into.is_empty() {
            return Ok(0);
        }
        while self.file.wait(self.at + 1, Duration::from_secs(60)) == Part::OnItsWay {}
        let read = self.file.read_at(self.at, into)?;
        self.at += read as u64;
        Ok(read)
    }
}

impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
            SeekFrom::End(by) => {
                if self.file.size().is_none() {
                    // Only its end tells.
                    while self.file.wait(u64::MAX, Duration::from_secs(60)) == Part::OnItsWay {}
                }
                self.file.size().ok_or_else(failed)?.checked_add_signed(by)
            }
        };
        self.at = at.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

/// Whose attachment a download is, to tell the UI how far it has come.
pub struct Download {
    pub events: EventSink,
    pub conversation: ConversationId,
    pub message_id: String,
    reported: Option<Instant>,
}

impl Download {
    pub fn new(events: EventSink, conversation: ConversationId, message_id: String) -> Self {
        Self {
            events,
            conversation,
            message_id,
            reported: None,
        }
    }

    /// `received` bytes are here, of `total` where that is known. The UI
    /// only hears so often.
    pub fn report(&mut self, received: u64, total: Option<u64>) {
        if self
            .reported
            .is_some_and(|at| at.elapsed() < PROGRESS_INTERVAL)
        {
            return;
        }
        self.reported = Some(Instant::now());
        self.events.send(MediaEvent::DownloadProgress {
            conversation: self.conversation.clone(),
            message_id: self.message_id.clone(),
            received,
            total,
        });
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[test]
    fn a_file_reads_while_it_arrives() {
        let (file, mut sender) = Arriving::new(Some(6));
        let reading = std::thread::spawn({
            let mut reader = file.reader();
            move || {
                assert_eq!(reader.seek(SeekFrom::End(-4)).unwrap(), 2);
                let mut rest = String::new();
                reader.read_to_string(&mut rest).unwrap();
                rest
            }
        });
        sender.push(b"abc");
        assert_eq!(file.part(3), Part::Here);
        assert_eq!(file.wait(4, Duration::from_millis(5)), Part::OnItsWay);
        sender.push(b"def");
        let bytes = sender.finish();
        assert_eq!(reading.join().unwrap(), "cdef");
        assert_eq!(file.part(7), Part::Never);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        std::fs::write(&path, &*bytes).unwrap();
        file.kept(&path);
        let mut end = [0; 9];
        assert_eq!(file.read_at(4, &mut end).unwrap(), 2);
        assert_eq!((&end[..2], file.size()), (&b"ef"[..], Some(6)));
    }

    #[test]
    fn a_download_given_up_fails() {
        let (file, mut sender) = Arriving::new(None);
        sender.push(b"abc");
        drop(sender);
        assert_eq!(file.part(1), Part::Never);
        assert!(file.reader().read(&mut [0; 2]).is_err());
        assert!(file.reader().seek(SeekFrom::End(0)).is_err());
    }
}
