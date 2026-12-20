//! The host side of the simulator, shared with `bookcheck`: a directory
//! standing in for the SD card, and the fonts on it.

use std::{fs, path::PathBuf};

use inkfall_core::{
    app::Fonts,
    font::Font,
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

/// Fonts live on the card like on the device: `fonts/ui-regular`, `fonts/ui-bold`
/// and `fonts/reader`, each as a hinted bitmap font (`.ifnt`, from
/// `inkfall-fontgen`) or, failing that, a `.ttf`/`.otf` outline font.
pub fn load_fonts(sd: &std::path::Path) -> Result<Fonts, String> {
    let dir = sd.join("fonts");
    Fonts::load(|name| {
        let Some(path) = ["ifnt", "ttf", "otf"].iter().map(|ext| dir.join(format!("{name}.{ext}"))).find(|p| p.exists()) else {
            return Ok(None);
        };
        // Bitmap fonts keep the file open and read each size on first use.
        let file = fs::File::open(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        Font::open(HostFile(file)).map(Some).map_err(|e| format!("parsing {}: {e}", path.display()))
    })
}

