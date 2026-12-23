//! Device-independent core of Inkfall: framebuffer, input model, text layout and
//! the app state machine. `no_std` + `alloc`, so the exact same code runs in the
//! desktop simulator and in the ESP32-S3 firmware.
#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod app;
pub mod bitfont;
pub mod cache;
pub mod controls;
pub mod count;
pub mod convert;
pub mod dict;
pub mod display;
pub mod font;
pub mod hyphen;
pub mod icons;
pub mod image;
pub mod input;
pub mod keyboard;
pub mod library;
pub mod link;
pub mod reader;
pub mod runner;
pub mod settings;
pub mod storage;
pub mod svg;
pub mod text;
#[cfg(test)]
pub(crate) mod testbooks;
pub mod typeset;
pub mod ui;

/// The Lua bindings the UI scripts run on (for `set_output` and the like).
pub use lua_nostd as lua;
