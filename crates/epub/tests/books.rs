//! End-to-end tests on synthetic EPUBs built in memory, plus a smoke test on
//! the real `.epub`s in `sdcard/` (or `INKFALL_BOOKS`, a folder), which runs
//! only when asked: `cargo test -p inkfall-epub -- --ignored`.

use inkfall_epub::{Book, Error, Zip};

/// Minimal zip writer: `(name, data, deflate?)` entries.
fn zip(files: &[(&str, &[u8], bool)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data, deflate) in files {
        let body = if *deflate { miniz_oxide::deflate::compress_to_vec(data, 6) } else { data.to_vec() };
        let method: u16 = if *deflate { 8 } else { 0 };
        let offset = out.len() as u32;
        let header = |sig: u32, central: bool| {
            let mut h = Vec::new();
            h.extend(sig.to_le_bytes());
            if central {
                h.extend(20u16.to_le_bytes()); // version made by
            }
            h.extend(20u16.to_le_bytes()); // version needed
            h.extend(0u16.to_le_bytes()); // flags
            h.extend(method.to_le_bytes());
            h.extend([0u8; 4]); // time, date
            h.extend(0u32.to_le_bytes()); // crc (we don't check it)
            h.extend((body.len() as u32).to_le_bytes());
            h.extend((data.len() as u32).to_le_bytes());
            h.extend((name.len() as u16).to_le_bytes());
            h.extend(0u16.to_le_bytes()); // extra
            if central {
                h.extend([0u8; 6]); // comment len, disk, internal attrs
                h.extend(0u32.to_le_bytes()); // external attrs
                h.extend(offset.to_le_bytes());
            }
            h.extend(name.as_bytes());
            h
        };
        out.extend(header(0x0403_4b50, false));
        out.extend(&body);
        central.extend(header(0x0201_4b50, true));
    }
    let cd_offset = out.len() as u32;
    out.extend(&central);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend((files.len() as u16).to_le_bytes());
    out.extend((files.len() as u16).to_le_bytes());
    out.extend((central.len() as u32).to_le_bytes());
    out.extend(cd_offset.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

const CONTAINER: &[u8] = br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;

fn epub2() -> Vec<u8> {
    let opf = br#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="id">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>  The Last
      Horizon </dc:title>
    <dc:creator opf:role="aut">E. M. Carter</dc:creator>
    <dc:language>en</dc:language>
    <dc:description>A lone surveyor &amp; a lost city.</dc:description>
    <meta name="cover" content="cov"/>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="cov" href="images/cover%201.jpg" media-type="image/jpeg"/>
    <item id="c1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="c2" href="text/ch2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx"><itemref idref="c1"/><itemref idref="c2"/></spine>
</package>"#;
    let ncx = br#"<?xml version="1.0"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/"><navMap>
  <navPoint id="n1"><navLabel><text>Part One</text></navLabel><content src="text/ch1.xhtml"/>
    <navPoint id="n2"><navLabel><text>Chapter 1 &#8212; Arrival</text></navLabel><content src="text/ch1.xhtml#c1"/></navPoint>
  </navPoint>
  <navPoint id="n3"><navLabel><text>Chapter 2</text></navLabel><content src="text/ch2.xhtml"/></navPoint>
</navMap></ncx>"#;
    zip(&[
        ("mimetype", b"application/epub+zip", false),
        ("META-INF/container.xml", CONTAINER, true),
        ("OEBPS/content.opf", opf, true),
        ("OEBPS/toc.ncx", ncx, true),
        ("OEBPS/images/cover 1.jpg", b"\xFF\xD8fakejpeg", false),
        ("OEBPS/text/ch1.xhtml", b"<html><body><p>One</p></body></html>", true),
        ("OEBPS/text/ch2.xhtml", b"<html><body><p>Two</p></body></html>", true),
    ])
}

#[test]
fn reads_epub2_metadata_spine_cover_and_ncx() {
    let mut book = Book::open(epub2()).unwrap();
    let p = &book.package;
    assert_eq!(p.title.as_deref(), Some("The Last Horizon"));
    assert_eq!(p.authors, ["E. M. Carter"]);
    assert_eq!(p.language.as_deref(), Some("en"));
    assert_eq!(p.description.as_deref(), Some("A lone surveyor & a lost city."));
    assert_eq!(p.spine, ["OEBPS/text/ch1.xhtml", "OEBPS/text/ch2.xhtml"]);

    let titles: Vec<_> = book.toc.iter().map(|t| (t.title.as_str(), t.depth, t.fragment.as_deref())).collect();
    assert_eq!(titles, [("Part One", 0, None), ("Chapter 1 — Arrival", 1, Some("c1")), ("Chapter 2", 0, None)]);
    assert_eq!(book.toc[2].path, "OEBPS/text/ch2.xhtml");

    let (bytes, media) = book.cover().unwrap().unwrap();
    assert_eq!(media, "image/jpeg");
    assert!(bytes.starts_with(b"\xFF\xD8"));
    assert_eq!(book.read("OEBPS/text/ch2.xhtml").unwrap(), b"<html><body><p>Two</p></body></html>");
}

#[test]
fn prefers_epub3_nav_and_cover_image_property() {
    let opf = br#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Nav Book</dc:title></metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" properties="nav" media-type="application/xhtml+xml"/>
    <item id="img" href="c.png" properties="cover-image" media-type="image/png"/>
    <item id="a" href="a.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine><itemref idref="a"/></spine>
</package>"#;
    let nav = br#"<html xmlns:epub="http://www.idpf.org/2007/ops"><body>
  <nav epub:type="landmarks"><ol><li><a href="a.xhtml">Not this</a></li></ol></nav>
  <nav epub:type="toc"><ol>
    <li><a href="a.xhtml#s1"><span>First</span> part</a>
      <ol><li><a href="a.xhtml#s2">Nested</a></li></ol></li>
  </ol></nav></body></html>"#;
    let data = zip(&[
        ("META-INF/container.xml", CONTAINER, false),
        ("OEBPS/content.opf", opf, false),
        ("OEBPS/nav.xhtml", nav, true),
        ("OEBPS/c.png", b"png", false),
        ("OEBPS/a.xhtml", b"<html/>", false),
    ]);
    let book = Book::open(data).unwrap();
    let toc: Vec<_> = book.toc.iter().map(|t| (t.title.as_str(), t.depth)).collect();
    assert_eq!(toc, [("First part", 0), ("Nested", 1)]);
    assert_eq!(book.package.cover.as_ref().unwrap().path, "OEBPS/c.png");
}

#[test]
fn rejects_non_zip_and_reports_missing_files() {
    assert!(matches!(Book::open(b"not a zip at all, just text".to_vec()), Err(Error::NotZip)));
    let mut z = Zip::open(zip(&[("a", b"x", false)])).unwrap();
    assert_eq!(z.read("b"), Err(Error::Missing("b".into())));
    assert!(matches!(Book::open(zip(&[("a", b"x", false)])), Err(Error::Missing(_))));
}

#[test]
#[ignore]
fn opens_real_books_in_sdcard() {
    let dir = std::env::var("INKFALL_BOOKS").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../sdcard").into());
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let path = e.path();
        if path.extension().is_none_or(|x| x != "epub") {
            continue;
        }
        let mut book = Book::open(std::fs::read(&path).unwrap()).unwrap_or_else(|e| panic!("{}: {e:?}", path.display()));
        let p = book.package.clone();
        assert!(p.title.is_some(), "{}: no title", path.display());
        assert!(!p.spine.is_empty(), "{}: empty spine", path.display());
        let (mut blocks, mut words, mut found) = (0, 0, 0);
        for i in 0..book.spine_len() {
            let ch = book.chapter(i).unwrap_or_else(|e| panic!("{}: spine {i}: {e:?}", path.display()));
            blocks += ch.blocks.len();
            words += ch.blocks.iter().map(|b| b.text.split_whitespace().count()).sum::<usize>();
            found += book.toc.iter().filter(|t| book.spine_index(&t.path) == Some(i) && t.fragment.as_deref().is_none_or(|f| ch.anchor(f).is_some())).count();
        }
        assert!(words > 0, "{}: no text", path.display());
        assert_eq!(found, book.toc.len(), "{}: every TOC entry should land on a block", path.display());
        eprintln!("  {blocks} blocks, {words} words");
        eprintln!(
            "{}: {:?} by {:?}, {} spine docs, {} toc entries, cover {:?}",
            path.file_name().unwrap().to_string_lossy(),
            p.title.unwrap(),
            p.authors,
            p.spine.len(),
            book.toc.len(),
            p.cover.map(|c| c.media_type)
        );
    }
}
