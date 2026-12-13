//! EPUB container parsing for Inkfall: zip directory, `container.xml`, the OPF
//! package (metadata, manifest, spine, cover) and the table of contents
//! (EPUB 3 nav or EPUB 2 NCX). `no_std` + `alloc`; all reads go through
//! [`Source`], so the same code runs on the SD card and in the simulator.
#![no_std]

extern crate alloc;

pub mod content;
mod opf;
mod path;
mod toc;
pub mod xml;
mod zip;

use alloc::{string::String, vec::Vec};

pub use content::Chapter;
pub use opf::Package;
pub use toc::TocEntry;
pub use zip::Zip;

/// Random-access byte source: a file on the SD card, a host file, or memory.
pub trait Source {
    fn size(&mut self) -> Result<u64, Error>;
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), Error>;
}

impl Source for &[u8] {
    fn size(&mut self) -> Result<u64, Error> {
        Ok((**self).len() as u64)
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        let start = usize::try_from(offset).map_err(|_| Error::Io)?;
        let src = self.get(start..start + buf.len()).ok_or(Error::Io)?;
        buf.copy_from_slice(src);
        Ok(())
    }
}

impl Source for Vec<u8> {
    fn size(&mut self) -> Result<u64, Error> {
        Ok((**self).len() as u64)
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.as_slice().read_at(offset, buf)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The underlying source failed or was too short.
    Io,
    /// Not a zip file (no end-of-central-directory record).
    NotZip,
    /// A zip feature we don't read (Zip64, encryption, unusual compression).
    Unsupported(&'static str),
    /// Structurally broken data.
    Corrupt(&'static str),
    /// A file the book refers to isn't in the archive.
    Missing(String),
}

/// An opened EPUB: its archive plus the parsed package and table of contents.
pub struct Book<S> {
    zip: Zip<S>,
    pub package: Package,
    pub toc: Vec<TocEntry>,
}

impl<S: Source> Book<S> {
    pub fn open(src: S) -> Result<Self, Error> {
        let mut zip = Zip::open(src)?;
        let container = zip.read("META-INF/container.xml")?;
        let opf_path = opf::rootfile(&String::from_utf8_lossy(&container)).ok_or(Error::Corrupt("container.xml has no rootfile"))?;
        let opf_bytes = zip.read(&opf_path)?;
        let package = Package::parse(&String::from_utf8_lossy(&opf_bytes), &opf_path);
        let toc = toc::load(&mut zip, &package);
        Ok(Self { zip, package, toc })
    }

    /// Raw (decompressed) bytes of a file in the archive, by resolved path.
    pub fn read(&mut self, path: &str) -> Result<Vec<u8>, Error> {
        self.zip.read(path)
    }

    /// Number of documents in reading order.
    pub fn spine_len(&self) -> usize {
        self.package.spine.len()
    }

    /// Parse the `i`th document in reading order.
    pub fn chapter(&mut self, i: usize) -> Result<Chapter, Error> {
        let path = self.package.spine.get(i).ok_or(Error::Corrupt("spine index out of range"))?.clone();
        let bytes = self.zip.read(&path)?;
        Ok(Chapter::parse(&String::from_utf8_lossy(&bytes), path::dir_of(&path)))
    }

    /// Uncompressed size of each spine document: a cheap stand-in for how much
    /// text each holds, for "percent read" before the whole book is laid out.
    pub fn spine_sizes(&self) -> Vec<u64> {
        let entries = self.zip.entries();
        self.package.spine.iter().map(|p| entries.iter().find(|e| &e.name == p).map_or(0, |e| e.size)).collect()
    }

    /// Spine index of a document path (as table-of-contents entries give it).
    pub fn spine_index(&self, path: &str) -> Option<usize> {
        self.package.spine.iter().position(|p| p == path)
    }

    /// The cover image bytes and media type, if the book declares one.
    pub fn cover(&mut self) -> Result<Option<(Vec<u8>, String)>, Error> {
        match self.package.cover.clone() {
            Some(item) => Ok(Some((self.zip.read(&item.path)?, item.media_type))),
            None => Ok(None),
        }
    }
}
