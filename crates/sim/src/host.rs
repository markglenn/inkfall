//! The host side of the simulator, shared with `bookcheck`: a directory
//! standing in for the SD card, and the fonts on it.

use std::{fs, path::PathBuf};

use inkfall_core::{
    app::Fonts,
    storage::{Source, Storage},
};

/// A directory of `.txt` and `.epub` files plays the SD card.
pub struct DirStorage(pub PathBuf);

/// A host file with random access, standing in for a FAT file on the card.
pub struct HostFile(pub fs::File);

impl Source for HostFile {
    fn size(&mut self) -> Result<u64, inkfall_epub::Error> {
        self.0.metadata().map(|m| m.len()).map_err(|_| inkfall_epub::Error::Io)
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), inkfall_epub::Error> {
        use std::os::unix::fs::FileExt;
        self.0.read_exact_at(buf, offset).map_err(|_| inkfall_epub::Error::Io)
    }
}

impl Storage for DirStorage {
    type File = HostFile;

    fn list_books(&mut self) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(&self.0)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| {
                let n = n.to_ascii_lowercase();
                n.ends_with(".txt") || n.ends_with(".epub")
            })
            .collect();
        v.sort();
        v
    }

    fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        fs::read(self.0.join(name)).ok()
    }

    fn open(&mut self, name: &str) -> Option<HostFile> {
        fs::File::open(self.0.join(name)).ok().map(HostFile)
    }

    fn list_dir(&mut self, dir: &str) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(self.0.join(dir))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok().filter(|n| !n.starts_with('.'))?;
                Some(if e.file_type().ok()?.is_dir() { format!("{name}/") } else { name })
            })
            .collect();
        v.sort();
        v
    }

    fn write(&mut self, name: &str, data: &[u8]) -> bool {
        // Write beside it, then rename: never a half-written file.
        let path = self.0.join(name);
        let tmp = path.with_extension("tmp");
        let ok = fs::write(&tmp, data).and_then(|_| fs::rename(&tmp, &path));
        if let Err(e) = &ok {
            eprintln!("writing {name}: {e}");
        }
        ok.is_ok()
    }

    fn write_at(&mut self, name: &str, offset: u64, data: &[u8]) -> bool {
        use std::os::unix::fs::FileExt;
        let path = self.0.join(name);
        let file = if offset == 0 {
            path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|_| fs::File::create(&path))
        } else {
            fs::OpenOptions::new().write(true).open(&path)
        };
        let ok = file.and_then(|f| f.write_all_at(data, offset));
        if let Err(e) = &ok {
            eprintln!("writing {name}: {e}");
        }
        ok.is_ok()
    }

    fn rename(&mut self, from: &str, to: &str) -> bool {
        fs::rename(self.0.join(from), self.0.join(to)).is_ok()
    }

    fn delete(&mut self, name: &str) -> bool {
        fs::remove_file(self.0.join(name)).is_ok()
    }

    fn free_space(&mut self) -> Option<u64> {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(self.0.as_os_str().as_bytes()).ok()?;
        let mut s = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: `path` is a C string, and `s` is read only once filled in.
        let s = unsafe {
            if libc::statvfs(path.as_ptr(), s.as_mut_ptr()) != 0 {
                return None;
            }
            s.assume_init()
        };
        Some(s.f_bavail as u64 * s.f_frsize as u64)
    }

    fn stamp(&mut self, name: &str) -> Option<u64> {
        let m = fs::metadata(self.0.join(name)).ok()?;
        let mtime = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        Some(m.len() ^ mtime.rotate_left(32))
    }

    fn read_cache(&mut self, key: &str) -> Option<Vec<u8>> {
        fs::read(self.0.join(".inkfall").join(key)).ok()
    }

    fn write_cache(&mut self, key: &str, data: &[u8]) {
        // Write to a temporary file, then rename: never a half-written cache.
        let dir = self.0.join(".inkfall");
        let tmp = dir.join(format!("{key}.tmp"));
        let ok = fs::create_dir_all(&dir).and_then(|_| fs::write(&tmp, data)).and_then(|_| fs::rename(&tmp, dir.join(key)));
        if let Err(e) = ok {
            eprintln!("cache {key}: {e}");
        }
    }
}

/// Fonts live on the card like on the device (see [`Fonts::load`]): the
/// interface's in `fonts/`, each book typeface in a folder of its own, each
/// face a hinted bitmap font (`.ifnt`, from `inkfall-fontgen`) or, failing
/// that, a `.ttf`/`.otf` outline font.
pub fn load_fonts(sd: &std::path::Path) -> Result<Fonts, String> {
    Fonts::load(&mut DirStorage(sd.to_path_buf()))
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_in_pieces_renamed_and_deleted() {
        let dir = std::env::temp_dir().join(format!("inkfall-host-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.txt"), "old").unwrap();
        let mut card = DirStorage(dir.clone());
        let part = ".inkfall/upload.part";
        assert!(card.write_at(part, 0, b"left over from before"));
        assert!(card.write_at(part, 0, b"one "), "emptied first");
        assert!(card.write_at(part, 4, b"two"));
        assert_eq!(card.list_books(), ["a.txt"]);
        assert!(card.rename(part, "a.txt"), "replaces it");
        assert_eq!(card.read("a.txt").as_deref(), Some(&b"one two"[..]));
        assert!(!card.write_at("none.txt", 4, b"x"), "no first piece");
        assert!(card.free_space().is_some_and(|n| n > 0));
        assert!(card.delete("a.txt") && !card.delete("a.txt"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
