//! Book storage. On device this is the SD card (SDMMC + FAT); in the simulator
//! it is a directory on disk.

use alloc::{string::String, vec::Vec};

pub use inkfall_epub::Source;

pub trait Storage {
    /// An open file with random access (EPUBs are read piecewise).
    type File: Source;

    /// Book file names (`.txt`, `.epub`), sorted.
    fn list_books(&mut self) -> Vec<String>;
    /// Whole file contents (plain-text books).
    fn read(&mut self, name: &str) -> Option<Vec<u8>>;
    /// Open a file for random access.
    fn open(&mut self, name: &str) -> Option<Self::File>;

    /// Something that changes whenever the book file does (size and
    /// modification time), so caches built from it can be checked.
    fn stamp(&mut self, _name: &str) -> Option<u64> {
        None
    }
    /// A file from Inkfall's own cache folder (`.inkfall/` on the card).
    fn read_cache(&mut self, _key: &str) -> Option<Vec<u8>> {
        None
    }
    /// Replace a cache file. Should be atomic (write, then rename) so a power
    /// cut never leaves half a file; failures are ignored (it's only a cache).
    fn write_cache(&mut self, _key: &str, _data: &[u8]) {}
}
