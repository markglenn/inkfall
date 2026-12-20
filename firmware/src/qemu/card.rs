//! The card, compiled in: books and fonts are read-only slices of the image
//! (in flash, mapped into the address space); Inkfall's own folder and files
//! the app writes (converted typefaces) live in RAM and start empty on every
//! boot.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use inkfall_core::storage::Storage;

mod baked {
    include!(concat!(env!("OUT_DIR"), "/card.rs"));
}

/// A file of the baked-in card, by its path on the card.
pub fn file(path: &str) -> Option<&'static [u8]> {
    baked::FILES.iter().find(|(p, _)| *p == path).map(|(_, data)| *data)
}

pub struct Card {
    /// `.inkfall/` contents: caches and reading positions.
    cache: BTreeMap<String, Vec<u8>>,
    /// Files written, over the baked ones. Leaked: a file is handed out as
    /// `&'static [u8]` like the baked ones, and only typefaces are written,
    /// once each per boot.
    written: BTreeMap<String, &'static [u8]>,
}

impl Card {
    pub fn new() -> Self {
        let books = baked::FILES.iter().filter(|(p, _)| is_book(p)).count();
        log::info!("qemu: card has {} files, {books} books", baked::FILES.len());
        Self { cache: BTreeMap::new(), written: BTreeMap::new() }
    }

    fn file(&self, path: &str) -> Option<&'static [u8]> {
        self.written.get(path).copied().or_else(|| file(path))
    }
}

/// FNV-1a, 64-bit: to compare a file made here with the PC's.
pub fn fnv(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

fn is_book(path: &str) -> bool {
    !path.contains('/') && (path.ends_with(".epub") || path.ends_with(".txt"))
}

impl Storage for Card {
    type File = &'static [u8];

    fn list_books(&mut self) -> Vec<String> {
        // Already sorted by the build script.
        baked::FILES.iter().filter(|(p, _)| is_book(p)).map(|(p, _)| p.to_string()).collect()
    }

    fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        self.file(name).map(<[u8]>::to_vec)
    }

    fn open(&mut self, name: &str) -> Option<Self::File> {
        self.file(name)
    }

    fn list_dir(&mut self, dir: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let written = self.written.keys().map(String::as_str);
        let mut paths: Vec<&str> = baked::FILES.iter().map(|(p, _)| *p).chain(written).collect();
        paths.sort_unstable();
        for p in paths {
            let Some(rest) = p.strip_prefix(dir).and_then(|r| r.strip_prefix('/')) else { continue };
            let entry = match rest.split_once('/') {
                Some((d, _)) => alloc::format!("{d}/"),
                None => rest.to_string(),
            };
            // Sorted, so a folder's files are together.
            if out.last() != Some(&entry) {
                out.push(entry);
            }
        }
        out
    }

    fn stamp(&mut self, name: &str) -> Option<u64> {
        // Fixed for the life of the image.
        self.file(name).map(|d| d.len() as u64)
    }

    fn read_cache(&mut self, key: &str) -> Option<Vec<u8>> {
        self.cache.get(key).cloned()
    }

    fn write_cache(&mut self, key: &str, data: &[u8]) {
        self.cache.insert(key.to_string(), data.to_vec());
    }

    fn write(&mut self, name: &str, data: &[u8]) -> bool {
        log::info!("qemu: wrote {name}: {} bytes, FNV-1a {:016x}", data.len(), fnv(data));
        self.written.insert(name.to_string(), alloc::vec::Vec::leak(data.to_vec()));
        true
    }
}
