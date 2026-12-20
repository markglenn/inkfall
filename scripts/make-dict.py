#!/usr/bin/env python3
"""Make a StarDict dictionary (.ifo, .idx, .dict.dz) from a tab-separated
word list: one entry a line, `headword<TAB>definition`, with `\\n` for a
line break in the definition. Lines starting with `#` are skipped.

    scripts/make-dict.py words.tsv sdcard/dictionaries/mine/mine --name "My words"

`--html` marks definitions as HTML (StarDict type `h`); otherwise they are
plain text (`m`). `--plain` writes `.dict` instead of dictzip's `.dict.dz`.
Inkfall reads both, from `dictionaries/` on the card (directly, or a folder
per dictionary).
"""
import argparse
import os
import struct
import zlib

# dictzip's default: each chunk inflates on its own to this many bytes.
CHUNK = 58315


def stardict_key(word: bytes):
    """StarDict's order: ASCII case folded, then the bytes."""
    return (word.lower(), word)


def dictzip(data: bytes, chunk: int = CHUNK) -> bytes:
    chunks = []
    c = zlib.compressobj(9, zlib.DEFLATED, -15)
    for i in range(0, len(data), chunk):
        part = c.compress(data[i:i + chunk]) + c.flush(zlib.Z_FULL_FLUSH)
        assert len(part) < 65536
        chunks.append(part)
    if not chunks:
        chunks.append(c.flush(zlib.Z_FULL_FLUSH))
    ra = struct.pack("<HHH", 1, chunk, len(chunks)) + b"".join(struct.pack("<H", len(p)) for p in chunks)
    extra = b"RA" + struct.pack("<H", len(ra)) + ra
    header = bytes([0x1F, 0x8B, 8, 4]) + b"\0\0\0\0" + bytes([2, 3]) + struct.pack("<H", len(extra)) + extra
    return header + b"".join(chunks)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("tsv")
    ap.add_argument("base", help="output path without extension")
    ap.add_argument("--name", help="the dictionary's name (default: the base name)")
    ap.add_argument("--html", action="store_true", help="definitions are HTML")
    ap.add_argument("--plain", action="store_true", help="write .dict, not .dict.dz")
    a = ap.parse_args()

    entries = []
    with open(a.tsv, encoding="utf-8") as f:
        for n, line in enumerate(f, 1):
            line = line.rstrip("\n")
            if not line.strip() or line.startswith("#"):
                continue
            word, sep, definition = line.partition("\t")
            if not sep or not word.strip():
                raise SystemExit(f"{a.tsv}:{n}: expected headword<TAB>definition")
            w = word.strip().encode()
            if len(w) >= 256:
                raise SystemExit(f"{a.tsv}:{n}: headword over 255 bytes")
            entries.append((w, definition.replace("\\n", "\n").encode()))
    entries.sort(key=lambda e: stardict_key(e[0]))

    idx, dict_ = bytearray(), bytearray()
    for w, d in entries:
        idx += w + b"\0" + struct.pack(">II", len(dict_), len(d))
        dict_ += d

    os.makedirs(os.path.dirname(a.base) or ".", exist_ok=True)
    name = a.name or os.path.basename(a.base)
    with open(a.base + ".ifo", "w", encoding="utf-8") as f:
        f.write("StarDict's dict ifo file\nversion=2.4.2\n")
        f.write(f"wordcount={len(entries)}\nidxfilesize={len(idx)}\nbookname={name}\n")
        f.write(f"sametypesequence={'h' if a.html else 'm'}\n")
    with open(a.base + ".idx", "wb") as f:
        f.write(idx)
    for stale in (".dict", ".dict.dz"):
        if os.path.exists(a.base + stale):
            os.remove(a.base + stale)
    if a.plain:
        with open(a.base + ".dict", "wb") as f:
            f.write(dict_)
    else:
        with open(a.base + ".dict.dz", "wb") as f:
            f.write(dictzip(bytes(dict_)))
    print(f"{name}: {len(entries)} entries, {len(idx)} bytes of index, {len(dict_)} of text")


if __name__ == "__main__":
    main()
