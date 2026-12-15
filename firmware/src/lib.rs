#![no_std]

extern crate alloc;

pub mod board;
#[cfg(feature = "qemu")]
pub mod glyph_ram;
mod libc;
#[cfg(feature = "qemu")]
pub mod qemu;
