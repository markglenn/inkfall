#![no_std]

extern crate alloc;

pub mod board;
mod libc;
#[cfg(feature = "qemu")]
pub mod qemu;
