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
}
