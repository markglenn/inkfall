//! EPUBs made in memory for the tests, each with exactly the structure a
//! test needs, so no test depends on what's on the card.

/// The container file every book here has.
pub const CONTAINER: &[u8] = br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;

/// A stored (uncompressed) zip of `files`.
pub fn stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let (mut out, mut central) = (Vec::new(), Vec::new());
    for (name, data) in files {
        let offset = out.len() as u32;
        let header = |sig: u32, central: bool| {
            let mut h = Vec::new();
            h.extend(sig.to_le_bytes());
            if central {
                h.extend(20u16.to_le_bytes());
            }
            h.extend([20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // version, flags, stored, time, date, crc
            h.extend((data.len() as u32).to_le_bytes());
            h.extend((data.len() as u32).to_le_bytes());
            h.extend((name.len() as u16).to_le_bytes());
            h.extend(0u16.to_le_bytes());
            if central {
                h.extend([0u8; 10]);
                h.extend(offset.to_le_bytes());
            }
            h.extend(name.as_bytes());
            h
        };
        out.extend(header(0x0403_4b50, false));
        out.extend(*data);
        central.extend(header(0x0201_4b50, true));
    }
    let cd = out.len() as u32;
    out.extend(&central);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend((files.len() as u16).to_le_bytes());
    out.extend((files.len() as u16).to_le_bytes());
    out.extend((central.len() as u32).to_le_bytes());
    out.extend(cd.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

/// A gray PNG, `w` x `h`, darker to the right.
pub fn gray_png(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Grayscale);
    enc.set_depth(png::BitDepth::Eight);
    let data: Vec<u8> = (0..h).flat_map(|_| (0..w).map(move |x| (255 - x * 255 / w) as u8)).collect();
    enc.write_header().unwrap().write_image_data(&data).unwrap();
    out
}

/// One chapter: a line of text, a wide image, a tall one.
pub fn epub_with_images() -> Vec<u8> {
    let container = CONTAINER;
    let opf = br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Figures</dc:title></metadata><manifest><item id="c" href="c.xhtml" media-type="application/xhtml+xml"/><item id="w" href="wide.png" media-type="image/png"/><item id="t" href="tall.png" media-type="image/png"/></manifest><spine><itemref idref="c"/></spine></package>"#;
    let chapter = br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><p>A figure follows.</p><p><img src="wide.png"/></p><p><img src="tall.png"/></p></body></html>"#;
    let (wide, tall) = (gray_png(600, 150), gray_png(100, 160));
    stored_zip(&[("mimetype", b"application/epub+zip"), ("META-INF/container.xml", container), ("content.opf", opf), ("c.xhtml", chapter), ("wide.png", &wide), ("tall.png", &tall)])
}

/// Three chapters of a dozen paragraphs; the first has two sections
/// (nested contents entries).
pub fn epub_with_chapters() -> Vec<u8> {
    epub_with_chapters_of(12)
}

/// The same with `paragraphs` paragraphs a chapter.
pub fn epub_with_chapters_of(paragraphs: usize) -> Vec<u8> {
    let container = CONTAINER;
    let opf = br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Chapters</dc:title></metadata><manifest><item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/><item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/><item id="c2" href="c2.xhtml" media-type="application/xhtml+xml"/><item id="c3" href="c3.xhtml" media-type="application/xhtml+xml"/></manifest><spine toc="ncx"><itemref idref="c1"/><itemref idref="c2"/><itemref idref="c3"/></spine></package>"#;
    let ncx = br#"<?xml version="1.0"?><ncx xmlns="http://www.daisy.org/z3986/2005/ncx/"><navMap>
<navPoint id="a"><navLabel><text>One</text></navLabel><content src="c1.xhtml"/>
  <navPoint id="a1"><navLabel><text>One, first part</text></navLabel><content src="c1.xhtml#s1"/></navPoint>
  <navPoint id="a2"><navLabel><text>One, second part</text></navLabel><content src="c1.xhtml#s2"/></navPoint>
</navPoint>
<navPoint id="b"><navLabel><text>Two</text></navLabel><content src="c2.xhtml"/></navPoint>
<navPoint id="c"><navLabel><text>Three</text></navLabel><content src="c3.xhtml"/></navPoint>
</navMap></ncx>"#;
    let para = "<p>".to_owned() + &"Words enough to fill a few lines of the page, over and over again. ".repeat(6) + "</p>";
    let chapter = |name: &str, sections: bool| {
        let mut body = format!("<h1>{name}</h1>");
        for i in 0..paragraphs {
            if sections && (i == 2 || i == 8) {
                body += &format!("<h2 id=\"s{}\">Part</h2>", if i == 2 { 1 } else { 2 });
            }
            body += &para;
        }
        format!("<html xmlns=\"http://www.w3.org/1999/xhtml\"><body>{body}</body></html>").into_bytes()
    };
    let (c1, c2, c3) = (chapter("One", true), chapter("Two", false), chapter("Three", false));
    stored_zip(&[("mimetype", b"application/epub+zip"), ("META-INF/container.xml", container), ("content.opf", opf), ("toc.ncx", ncx), ("c1.xhtml", &c1), ("c2.xhtml", &c2), ("c3.xhtml", &c3)])
}

/// A chapter with a footnote (EPUB 3), a note in a notes file (a
/// numbered link, as many books do it) and a link to a section of the
/// next chapter.
pub fn epub_with_links() -> Vec<u8> {
    let container = CONTAINER;
    let opf = br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Links</dc:title></metadata><manifest><item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/><item id="c2" href="c2.xhtml" media-type="application/xhtml+xml"/><item id="n" href="notes.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/><itemref idref="c2"/><itemref idref="n"/></spine></package>"#;
    let filler = "<p>".to_owned() + &"The whale moved slowly across the grey water, and the men watched. ".repeat(4) + "</p>";
    let c1 = format!(
        r##"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><h1>One</h1>
<p>Sailed at dawn.<a epub:type="noteref" href="#fn1">1</a> Crew from every port,<a href="notes.xhtml#n2">[2]</a> few had seen a whale. See <a href="c2.xhtml#harpoon">the chapter on harpoons</a> for more.</p>
{filler}<aside epub:type="footnote" id="fn1"><p>In some editions, at noon.</p></aside></body></html>"##
    );
    let c2 = format!(r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Two</h1>{filler}{filler}{filler}{filler}<h2 id="harpoon">Harpoons</h2>{filler}</body></html>"#);
    let notes = br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h2>Notes</h2><table><tr><td><a id="n2" href="c1.xhtml">[2]</a></td><td><p>Nantucket, mostly.</p></td></tr></table></body></html>"#;
    stored_zip(&[("mimetype", b"application/epub+zip"), ("META-INF/container.xml", container), ("content.opf", opf), ("c1.xhtml", c1.as_bytes()), ("c2.xhtml", c2.as_bytes()), ("notes.xhtml", notes)])
}

/// A book with a gray gradient cover (so grayscale dithering uses the
/// in-between levels).
pub fn epub_with_cover() -> Vec<u8> {
    let container = CONTAINER;
    let opf = br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Covered</dc:title><meta name="cover" content="cv"/></metadata><manifest><item id="c" href="c.xhtml" media-type="application/xhtml+xml"/><item id="cv" href="cover.png" media-type="image/png"/></manifest><spine><itemref idref="c"/></spine></package>"#;
    let chapter = br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><p>Text.</p></body></html>"#;
    stored_zip(&[("mimetype", b"application/epub+zip"), ("META-INF/container.xml", container), ("content.opf", opf), ("c.xhtml", chapter), ("cover.png", &gray_png(400, 600))])
}

/// A book shaped like a real one, for the reader's harder cases (about 150
/// pages at the tests' 24 px):
///
/// - contents with two sections nested in chapter One;
/// - chapter Two running on through a second document with no entry of
///   its own;
/// - chapter Three one long document of many pages, holding a paragraph
///   several pages long (pages that start inside a block);
/// - long English words in a narrow measure, for hyphenation;
/// - an inline image in a line of chapter Four's text (not on the first
///   page, which the book menu would then offer).
pub fn long_book() -> Vec<u8> {
    let docs: [(&str, Option<&str>, usize); 8] = [
        ("c1", Some("One"), 20),
        ("c2", Some("Two"), 20),
        ("c3", None, 20),
        ("c4", Some("Three"), 180),
        ("c5", Some("Four"), 20),
        ("c6", Some("Five"), 20),
        ("c7", Some("Six"), 20),
        ("c8", Some("Seven"), 20),
    ];
    let mut manifest = String::from(r#"<item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/><item id="mark" href="mark.png" media-type="image/png"/>"#);
    let mut spine = String::new();
    for (id, _, _) in &docs {
        manifest += &format!(r#"<item id="{id}" href="{id}.xhtml" media-type="application/xhtml+xml"/>"#);
        spine += &format!(r#"<itemref idref="{id}"/>"#);
    }
    let opf = format!(
        r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>The Long Book</dc:title><dc:language>en</dc:language></metadata><manifest>{manifest}</manifest><spine toc="ncx">{spine}</spine></package>"#
    );
    let mut nav = String::new();
    for (id, title, _) in &docs {
        let Some(title) = title else { continue };
        nav += &format!(r#"<navPoint id="n{id}"><navLabel><text>{title}</text></navLabel><content src="{id}.xhtml"/>"#);
        if *id == "c1" {
            nav += r#"<navPoint id="s1"><navLabel><text>One, first part</text></navLabel><content src="c1.xhtml#s1"/></navPoint>"#;
            nav += r#"<navPoint id="s2"><navLabel><text>One, second part</text></navLabel><content src="c1.xhtml#s2"/></navPoint>"#;
        }
        nav += "</navPoint>";
    }
    let ncx = format!(r#"<?xml version="1.0"?><ncx xmlns="http://www.daisy.org/z3986/2005/ncx/"><navMap>{nav}</navMap></ncx>"#);
    let sentences = [
        "The circumnavigation of extraordinary oceans demonstrated unquestionable determination. ",
        "Words enough to fill a few lines of the page, over and over again. ",
        "Notwithstanding considerable uncertainty, the navigators characteristically persevered. ",
    ];
    let para = |i: usize| format!("<p>{}</p>", (0..5).map(|k| sentences[(i + k) % 3]).collect::<String>());
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for (id, title, paragraphs) in &docs {
        let mut body = title.map_or(String::new(), |t| format!("<h1>{t}</h1>"));
        for i in 0..*paragraphs {
            match (*id, i) {
                ("c1", 6) => body += r#"<h2 id="s1">First part</h2>"#,
                ("c1", 14) => body += r#"<h2 id="s2">Second part</h2>"#,
                ("c4", 10) => body += &format!("<p>{}</p>", sentences.concat().repeat(30)),
                ("c5", 3) => body += r#"<p>A small mark <img src="mark.png" alt="*"/> sits in this line, and the text goes on around it as text should.</p>"#,
                _ => {}
            }
            body += &para(i);
        }
        let html = format!(r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>{body}</body></html>"#);
        files.push((format!("{id}.xhtml"), html.into_bytes()));
    }
    let mark = gray_png(20, 20);
    let mut all: Vec<(&str, &[u8])> = vec![
        ("mimetype", b"application/epub+zip"),
        ("META-INF/container.xml", CONTAINER),
        ("content.opf", opf.as_bytes()),
        ("toc.ncx", ncx.as_bytes()),
        ("mark.png", &mark),
    ];
    all.extend(files.iter().map(|(n, d)| (n.as_str(), d.as_slice())));
    stored_zip(&all)
}
