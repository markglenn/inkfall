# Vendored crates

## zune-jpeg 0.5.16-rc3 (patched)

From crates.io, MIT OR Apache-2.0 OR Zlib (licences in `zune-jpeg/`), used
through `[patch.crates-io]` in the workspace's and the firmware's
`Cargo.toml`. `zune-jpeg.patch` is the whole change:

- Huffman tables are boxed (`Option<Box<HuffmanTable>>`). The decoder clones
  its tables by value (~30 KB) for every scan snapshot, several frames deep:
  decoding one cover took ~250 KB of the firmware's ~300 KB stack, now ~20 KB.
  Decoded pixels are unchanged.
- `unused_attributes` allowed: the crate-level `#![macro_use]` warns when built
  as a path dependency.

Drop this when a release boxes the tables (check the stack in QEMU:
`firmware/scripts/qemu.sh` logs "stack peak").
