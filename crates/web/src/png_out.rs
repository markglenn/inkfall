//! Covers as PNGs: the panel's four grays, two bits a pixel. Not compressed
//! (stored deflate blocks): dithered covers hardly shrink, and they're small.

use alloc::vec::Vec;

use inkfall_core::image::Bitmap;

pub fn png(b: &Bitmap) -> Vec<u8> {
    let stride = b.width.div_ceil(4) as usize;
    // Each row: its filter (none), then the pixels, white 3 to black 0.
    let mut rows = Vec::with_capacity((stride + 1) * b.height as usize);
    for y in 0..b.height {
        rows.push(0);
        let at = rows.len();
        rows.resize(at + stride, 0);
        for x in 0..b.width {
            rows[at + x as usize / 4] |= (3 - b.level(x, y)) << (6 - 2 * (x % 4));
        }
    }
    let mut z = Vec::with_capacity(rows.len() + 64);
    z.extend([0x78, 0x01]);
    let mut blocks = rows.chunks(0xFFFF).peekable();
    while let Some(c) = blocks.next() {
        z.push(blocks.peek().is_none() as u8);
        z.extend((c.len() as u16).to_le_bytes());
        z.extend((!(c.len() as u16)).to_le_bytes());
        z.extend(c);
    }
    z.extend(adler32(&rows).to_be_bytes());

    let mut head = Vec::new();
    head.extend(b.width.to_be_bytes());
    head.extend(b.height.to_be_bytes());
    head.extend([2, 0, 0, 0, 0]); // 2 bits, gray
    let mut out = Vec::with_capacity(z.len() + 64);
    out.extend(b"\x89PNG\r\n\x1a\n");
    chunk(&mut out, b"IHDR", &head);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend((data.len() as u32).to_be_bytes());
    let from = out.len();
    out.extend(kind);
    out.extend(data);
    let crc = crc32(&out[from..]);
    out.extend(crc.to_be_bytes());
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |mut c, &b| {
        c ^= b as u32;
        for _ in 0..8 {
            c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg());
        }
        c
    })
}

fn adler32(data: &[u8]) -> u32 {
    let (a, b) = data.iter().fold((1u32, 0u32), |(a, b), &d| {
        let a = (a + d as u32) % 65521;
        (a, (b + a) % 65521)
    });
    b << 16 | a
}

#[cfg(test)]
mod tests {
    use super::*;
    use inkfall_core::image::{Depth, Gray};

    #[test]
    fn a_cover_survives_as_png() {
        // Black on the left, white on the right, an odd width.
        let mut g = Gray::new(13, 6, 255);
        for y in 0..6 {
            for x in 0..5 {
                g.pixels[y * 13 + x] = 0;
            }
        }
        let b = g.dither(Depth::Gray);
        let bytes = png(&b);
        let mut r = png::Decoder::new(std::io::Cursor::new(&bytes)).read_info().unwrap();
        let mut buf = alloc::vec![0; r.output_buffer_size().unwrap()];
        let info = r.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (13, 6));
        for y in 0..6u32 {
            for x in 0..13u32 {
                let v = buf[y as usize * info.line_size + x as usize / 4] >> (6 - 2 * (x % 4)) & 3;
                assert_eq!(v, 3 - b.level(x, y), "{x},{y}");
            }
        }
    }
    extern crate std;
}
