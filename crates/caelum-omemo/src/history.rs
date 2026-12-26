// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The bodies of decrypted messages, by [`cache_key`](crate::cache_key),
//! for when they are loaded again from the archive.
//!
//! They are kept in blocks, each in a file of its own, so that a new body
//! rewrites only the last block. The files are a ring: a new block takes
//! the place of the oldest one once there are [`FILES`].

use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::{Error, Files, read_sealed, remove_file, write_sealed};

/// Bodies in a block.
const BLOCK: usize = 500;
/// Blocks kept: at least 20,000 bodies.
const FILES: u64 = 41;
/// The one file that held them all before there were blocks.
const OLD_FILE: &str = "omemo-history";

fn file(number: u64) -> String {
    format!("omemo-history-{}", number % FILES)
}

#[derive(Default)]
struct Block {
    /// Blocks are numbered in the order they were begun.
    number: u64,
    keys: Vec<String>,
    unsaved: bool,
}

/// A block as it is written.
#[derive(Serialize, Deserialize)]
struct BlockFile<S> {
    number: u64,
    /// Keys and bodies, oldest first.
    entries: Vec<(S, S)>,
}

/// What [`OLD_FILE`] holds.
#[derive(Serialize, Deserialize)]
struct OldFile {
    entries: Vec<(String, String)>,
}

#[derive(Default)]
pub(crate) struct History {
    bodies: HashMap<String, String>,
    /// Oldest first.
    blocks: VecDeque<Block>,
    /// [`OLD_FILE`] is there, to go once the blocks are written.
    old_file: bool,
}

fn read<T: for<'de> Deserialize<'de>>(files: &Files, name: &str) -> Option<T> {
    let read = read_sealed(files, name).and_then(|bytes| {
        bytes
            .map(|bytes| serde_json::from_slice(&bytes))
            .transpose()
            .map_err(|e| Error::Storage(e.to_string()))
    });
    read.unwrap_or_else(|e| {
        log::warn!("leaving out unreadable OMEMO history: {e}");
        None
    })
}

impl History {
    pub fn open(files: &Files) -> Self {
        let mut blocks: Vec<BlockFile<String>> = (0..FILES)
            .filter_map(|number| read(files, &file(number)))
            .collect();
        blocks.sort_by_key(|block| block.number);
        let mut history = Self::default();
        if let Some(old) = read::<OldFile>(files, OLD_FILE) {
            // Blocks beside it are of an earlier attempt to replace it, and
            // what came after: in the same order they fill the same blocks.
            history.old_file = true;
            let entries = blocks.into_iter().flat_map(|block| block.entries);
            for (key, body) in old.entries.into_iter().chain(entries) {
                history.insert(key, body);
            }
            if let Err(e) = history.save(files) {
                log::warn!("saving OMEMO history in blocks: {e}");
            }
            return history;
        }
        for block in blocks {
            let mut keys = Vec::with_capacity(block.entries.len());
            for (key, body) in block.entries {
                history.bodies.insert(key.clone(), body);
                keys.push(key);
            }
            history.blocks.push_back(Block {
                number: block.number,
                keys,
                unsaved: false,
            });
        }
        history
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.bodies.get(key).map(String::as_str)
    }

    pub fn insert(&mut self, key: String, body: String) {
        if self.bodies.contains_key(&key) {
            return;
        }
        if self.blocks.back().is_none_or(|b| b.keys.len() >= BLOCK) {
            let number = self.blocks.back().map_or(0, |b| b.number + 1);
            // The one whose file this takes, and any before it.
            while let Some(oldest) = self.blocks.front()
                && oldest.number + FILES <= number
            {
                for key in &oldest.keys {
                    self.bodies.remove(key);
                }
                self.blocks.pop_front();
            }
            self.blocks.push_back(Block {
                number,
                ..Block::default()
            });
        }
        let block = self.blocks.back_mut().expect("just made sure of one");
        block.keys.push(key.clone());
        block.unsaved = true;
        self.bodies.insert(key, body);
    }

    /// Writes the blocks that changed.
    pub fn save(&mut self, files: &Files) -> Result<(), Error> {
        for block in self.blocks.iter_mut().filter(|block| block.unsaved) {
            let entries = block
                .keys
                .iter()
                .filter_map(|key| Some((key, self.bodies.get(key)?)))
                .collect();
            let json = serde_json::to_vec(&BlockFile {
                number: block.number,
                entries,
            })
            .map_err(|e| Error::Storage(e.to_string()))?;
            write_sealed(files, &file(block.number), &json)?;
            block.unsaved = false;
        }
        if self.old_file {
            remove_file(files, OLD_FILE)?;
            self.old_file = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(dir: &tempfile::TempDir) -> Files {
        Files {
            dir: dir.path().to_owned(),
            key: [7; 32],
        }
    }

    fn fill(history: &mut History, numbers: std::ops::Range<usize>) {
        for n in numbers {
            history.insert(format!("k{n}"), format!("body {n}"));
        }
    }

    fn kept(history: &History, numbers: std::ops::Range<usize>) -> bool {
        numbers
            .into_iter()
            .all(|n| history.get(&format!("k{n}")) == Some(&format!("body {n}")))
    }

    fn contents(files: &Files, number: u64) -> Option<Vec<u8>> {
        std::fs::read(files.dir.join(file(number))).ok()
    }

    #[test]
    fn a_new_body_rewrites_only_the_last_block() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(&dir);
        let mut history = History::open(&files);
        fill(&mut history, 0..BLOCK + 1);
        history.save(&files).unwrap();
        let (first, second) = (contents(&files, 0), contents(&files, 1));

        // Also in the next session, which goes on in the same block.
        let mut history = History::open(&files);
        fill(&mut history, BLOCK + 1..BLOCK + 3);
        history.save(&files).unwrap();
        assert_eq!(contents(&files, 0), first);
        assert_ne!(contents(&files, 1), second);
        assert_eq!(contents(&files, 2), None);
        assert!(kept(&History::open(&files), 0..BLOCK + 3));

        // With nothing new, nothing is written.
        let second = contents(&files, 1);
        fill(&mut history, 0..3);
        history.save(&files).unwrap();
        assert_eq!(contents(&files, 0), first);
        assert_eq!(contents(&files, 1), second);
    }

    #[test]
    fn the_oldest_block_makes_room() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(&dir);
        let full = BLOCK * FILES as usize;
        let mut history = History::open(&files);
        fill(&mut history, 0..full);
        history.save(&files).unwrap();
        assert!(kept(&History::open(&files), 0..full));

        fill(&mut history, full..full + 1);
        history.save(&files).unwrap();
        for history in [&history, &History::open(&files)] {
            assert!(kept(history, BLOCK..full + 1));
            assert_eq!(history.get("k0"), None);
            assert_eq!(history.bodies.len(), full + 1 - BLOCK);
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 41);
    }

    #[test]
    fn a_damaged_block_loses_only_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(&dir);
        let mut history = History::open(&files);
        fill(&mut history, 0..3 * BLOCK);
        history.save(&files).unwrap();
        std::fs::write(dir.path().join(file(1)), b"damaged").unwrap();
        let mut history = History::open(&files);
        assert!(kept(&history, 0..BLOCK));
        assert_eq!(history.get(&format!("k{BLOCK}")), None);
        assert!(kept(&history, 2 * BLOCK..3 * BLOCK));
        fill(&mut history, 3 * BLOCK..3 * BLOCK + 1);
        history.save(&files).unwrap();
        assert!(kept(&History::open(&files), 2 * BLOCK..3 * BLOCK + 1));
    }

    #[test]
    fn the_old_file_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(&dir);
        let old = OldFile {
            entries: (0..BLOCK + 5)
                .map(|n| (format!("k{n}"), format!("body {n}")))
                .collect(),
        };
        let old = serde_json::to_vec(&old).unwrap();
        write_sealed(&files, OLD_FILE, &old).unwrap();
        let mut history = History::open(&files);
        assert!(kept(&history, 0..BLOCK + 5));
        assert!(!dir.path().join(OLD_FILE).exists());
        fill(&mut history, BLOCK + 5..BLOCK + 9);
        history.save(&files).unwrap();
        assert!(kept(&History::open(&files), 0..BLOCK + 9));

        // Were it still there, as after a crash or a full disk, what came
        // since stays.
        write_sealed(&files, OLD_FILE, &old).unwrap();
        std::fs::remove_file(dir.path().join(file(0))).unwrap();
        assert!(kept(&History::open(&files), 0..BLOCK + 9));
        assert!(!dir.path().join(OLD_FILE).exists());
        assert!(kept(&History::open(&files), 0..BLOCK + 9));
    }
}
