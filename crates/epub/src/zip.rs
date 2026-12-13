//! Read-only zip archive access: just what EPUBs use (stored and deflate entries).

use alloc::{string::String, vec, vec::Vec};

use crate::{Error, Source};

const EOCD_SIG: u32 = 0x0605_4b50;
const CDIR_SIG: u32 = 0x0201_4b50;
const LOCAL_SIG: u32 = 0x0403_4b50;
/// Refuse to inflate anything bigger than this: protects the heap from a
/// malformed or hostile archive claiming a huge size.
const MAX_ENTRY: u64 = 64 << 20;

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    method: u16,
    compressed: u64,
    pub size: u64,
    local_offset: u64,
}

pub struct Zip<S> {
    src: S,
    entries: Vec<Entry>,
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

impl<S: Source> Zip<S> {
    pub fn open(mut src: S) -> Result<Self, Error> {
        let len = src.size()?;
        // The end record is 22 bytes plus a comment of up to 64 KiB.
        let tail_len = len.min(22 + 0xFFFF) as usize;
        if tail_len < 22 {
            return Err(Error::NotZip);
        }
        let mut tail = vec![0; tail_len];
        src.read_at(len - tail_len as u64, &mut tail)?;
        let eocd = (0..=tail_len - 22).rev().find(|&i| u32_at(&tail, i) == EOCD_SIG).ok_or(Error::NotZip)?;
        let count = u16_at(&tail, eocd + 10) as usize;
        let cd_size = u32_at(&tail, eocd + 12);
        let cd_offset = u32_at(&tail, eocd + 16);
        if count == 0xFFFF || cd_size == u32::MAX || cd_offset == u32::MAX {
            return Err(Error::Unsupported("zip64"));
        }

        let mut cd = vec![0; cd_size as usize];
        src.read_at(cd_offset as u64, &mut cd)?;
        let mut entries = Vec::with_capacity(count);
        let mut p = 0;
        while entries.len() < count {
            if p + 46 > cd.len() || u32_at(&cd, p) != CDIR_SIG {
                return Err(Error::Corrupt("central directory"));
            }
            let flags = u16_at(&cd, p + 8);
            let name_len = u16_at(&cd, p + 28) as usize;
            let extra_len = u16_at(&cd, p + 30) as usize;
            let comment_len = u16_at(&cd, p + 32) as usize;
            let name_bytes = cd.get(p + 46..p + 46 + name_len).ok_or(Error::Corrupt("central directory"))?;
            if flags & 1 != 0 {
                // Encrypted entries (DRM'd books) can't be read; skip them so the rest still opens.
                p += 46 + name_len + extra_len + comment_len;
                continue;
            }
            entries.push(Entry {
                name: String::from_utf8_lossy(name_bytes).into_owned(),
                method: u16_at(&cd, p + 10),
                compressed: u32_at(&cd, p + 20) as u64,
                size: u32_at(&cd, p + 24) as u64,
                local_offset: u32_at(&cd, p + 42) as u64,
            });
            p += 46 + name_len + extra_len + comment_len;
            if p > cd.len() {
                return Err(Error::Corrupt("central directory"));
            }
        }
        Ok(Self { src, entries })
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn contains(&self, name: &str) -> bool {
        self.find(name).is_some()
    }

    fn find(&self, name: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|e| e.name == name)
            // Some packagers differ in case from the manifest's hrefs.
            .or_else(|| self.entries.iter().find(|e| e.name.eq_ignore_ascii_case(name)))
    }

    /// Decompressed contents of the entry named `name`.
    pub fn read(&mut self, name: &str) -> Result<Vec<u8>, Error> {
        let e = self.find(name).ok_or_else(|| Error::Missing(String::from(name)))?.clone();
        if e.size > MAX_ENTRY || e.compressed > MAX_ENTRY {
            return Err(Error::Unsupported("entry too large"));
        }
        let mut local = [0u8; 30];
        self.src.read_at(e.local_offset, &mut local)?;
        if u32_at(&local, 0) != LOCAL_SIG {
            return Err(Error::Corrupt("local header"));
        }
        let data_at = e.local_offset + 30 + u16_at(&local, 26) as u64 + u16_at(&local, 28) as u64;
        let mut data = vec![0; e.compressed as usize];
        self.src.read_at(data_at, &mut data)?;
        match e.method {
            0 => Ok(data),
            8 => {
                let out = miniz_oxide::inflate::decompress_to_vec_with_limit(&data, e.size as usize)
                    .map_err(|_| Error::Corrupt("deflate stream"))?;
                if out.len() as u64 != e.size {
                    return Err(Error::Corrupt("deflate size mismatch"));
                }
                Ok(out)
            }
            _ => Err(Error::Unsupported("compression method")),
        }
    }
}
