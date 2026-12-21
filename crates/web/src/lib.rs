//! Inkfall's web server: the library in a browser on the same network, to
//! see, send and delete books. It knows nothing of the network: a
//! [`Connection`] is given the bytes that arrive and hands back the bytes to
//! send, so the simulator runs it on the PC's sockets and the device will on
//! its Wi-Fi stack. It acts on the [`App`] directly, where the app runs.
//!
//! | Request | Does |
//! |---|---|
//! | `GET /` | the page |
//! | `GET /api/books` | the books, and the space free ([`Library`]) |
//! | `GET /api/books/FILE/cover` | its cover, a PNG |
//! | `PUT /api/books/FILE` | receives a book: the body is the file |
//! | `DELETE /api/books/FILE` | deletes a book |
//!
//! `FILE` is the book's file name, percent-encoded. Errors come back as
//! `{"error": "reading"}`.
//!
//! Only the reader's own page may use it: a request with another site's
//! `Origin` is refused, as is one for a `Host` that is a domain name (a
//! site can point its own name at the reader's address to pass for it).

#![no_std]
extern crate alloc;

mod api;
mod http;
mod png_out;

pub use api::{Book, Library};
pub use http::Connection;
