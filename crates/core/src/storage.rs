//! Book storage. On device this is the SD card (SDMMC + FAT); in the simulator
//! it is a directory on disk.

use alloc::{string::String, vec::Vec};

pub use inkfall_epub::Source;

pub trait Storage {
    /// An open file with random access (EPUBs are read piecewise).
    type File: Source + 'static;

    /// Book file names (`.txt`, `.epub`), sorted.
    fn list_books(&mut self) -> Vec<String>;
    /// Whole file contents (plain-text books).
    fn read(&mut self, name: &str) -> Option<Vec<u8>>;
    /// Open a file for random access.
    fn open(&mut self, name: &str) -> Option<Self::File>;

    /// What's in folder `dir` of the card (a path from the card's root, no
    /// trailing slash): file names, and folder names ending in `/`. Hidden
    /// ones (a leading `.`) are left out. Empty if there's no such folder.
    fn list_dir(&mut self, _dir: &str) -> Vec<String> {
        Vec::new()
    }

    /// Write a file on the card (a path from the card's root), whole:
    /// never left half-written. Returns false if it couldn't (a read-only
    /// card).
    fn write(&mut self, _name: &str, _data: &[u8]) -> bool {
        false
    }

    /// Write `data` at `offset` of a file on the card (a path from its
    /// root), for files too big to hold whole: at 0 the file (and its
    /// folder) is made, or emptied first; after that `offset` is where the
    /// last piece ended. Returns false if it couldn't.
    fn write_at(&mut self, _name: &str, _offset: u64, _data: &[u8]) -> bool {
        false
    }

    /// Rename a file on the card, replacing `to` if there is one. Never
    /// leaves `to` half-written. Returns false if it couldn't.
    fn rename(&mut self, _from: &str, _to: &str) -> bool {
        false
    }

    /// Delete a file on the card (Inkfall's own are in `.inkfall/`).
    /// Returns false if it couldn't, or there's no such file.
    fn delete(&mut self, _name: &str) -> bool {
        false
    }

    /// Bytes free on the card, if known.
    fn free_space(&mut self) -> Option<u64> {
        None
    }

    /// Something that changes whenever the book file does (size and
    /// modification time), so caches built from it can be checked.
    fn stamp(&mut self, _name: &str) -> Option<u64> {
        None
    }
    /// A file from Inkfall's own folder (`.inkfall/` on the card): caches,
    /// and saved state such as reading positions.
    fn read_cache(&mut self, _key: &str) -> Option<Vec<u8>> {
        None
    }
    /// Replace a file in Inkfall's folder. Must be atomic (write, then rename)
    /// so a power cut never leaves half a file. Failures are ignored: the old
    /// file (or none) stays.
    fn write_cache(&mut self, _key: &str, _data: &[u8]) {}
}
