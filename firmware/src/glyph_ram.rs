//! Internal SRAM for the glyph images of book text, the pixels drawn most.
//!
//! Everything else on the heap lands in internal SRAM first and PSRAM after
//! (see `main.rs`), whatever it is, so small allocations fill the internal
//! heap. The glyphs get a heap of their own instead: a block of internal RAM
//! that only `inkfall_core::bitfont` allocates from, for the faces that ask
//! for it (`LazyFont::prefer_fast_memory`). A size that doesn't fit goes to
//! the main heap; sizes not drawn lately are freed by `bitfont::trim`.
//!
//! 128 KB holds the four book faces at the reading size (24 px: 88 KB) and a
//! heading size or two.

use core::alloc::{GlobalAlloc, Layout};
use core::mem::MaybeUninit;

use esp_alloc::{EspHeap, HeapRegion, HeapStats, MemoryCapability};
use inkfall_core::bitfont::{self, FastMemory};

const SIZE: usize = 128 * 1024;

static HEAP: EspHeap = EspHeap::empty();

/// Give the glyph heap its RAM and hand it to the fonts. Call once, before
/// any font is drawn.
pub fn init() {
    static mut RAM: MaybeUninit<[u8; SIZE]> = MaybeUninit::uninit();
    static FAST: FastMemory = FastMemory { alloc, free };
    // SAFETY: called once at startup; `RAM` is used by nothing else.
    unsafe { HEAP.add_region(HeapRegion::new((&raw mut RAM).cast(), SIZE, MemoryCapability::Internal.into())) };
    bitfont::set_fast_memory(&FAST);
}

unsafe fn alloc(layout: Layout) -> *mut u8 {
    // SAFETY: `bitfont` never asks for zero bytes.
    unsafe { HEAP.alloc_caps(MemoryCapability::Internal.into(), layout) }
}

unsafe fn free(ptr: *mut u8, layout: Layout) {
    // SAFETY: `ptr` came from `alloc` with this layout.
    unsafe { HEAP.dealloc(ptr, layout) }
}

pub fn stats() -> HeapStats {
    HEAP.stats()
}
