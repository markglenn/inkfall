//! Inkfall's web server: the library in a browser on the same network, to
//! see, send and delete books. HTTP is [`picoserve`]'s, on whatever sockets
//! it's given: the PC's in the simulator, the Wi-Fi stack's on the device.
//! The app isn't touched from there: requests reach it as messages
//! ([`Link`], [`Ask`]), answered where it runs ([`answer`]).
//!
//! | Request | Does |
//! |---|---|
//! | `GET /` | the page (Svelte: `ui/`, built into `dist/`) |
//! | `POST /api/session` | signs in with the reader's code ([`SignIn`]) |
//! | `GET /api/books` | the books, and the space free ([`Library`]) |
//! | `GET /api/books/FILE/cover` | its cover, a PNG |
//! | `PUT /api/books/FILE` | receives a book: the body is the file |
//! | `DELETE /api/books/FILE` | deletes a book |
//!
//! `FILE` is the book's file name, percent-encoded. Errors come back as
//! `{"error": "reading"}` ([`ApiError`]). All but the page and signing in
//! need the cookie that signing in gives ([`Access`]).
//!
//! Only the reader's own page may use it: a request with another site's
//! `Origin` is refused, as is one for a `Host` that is a domain name (a
//! site can point its own name at the reader's address to pass for it).

#![cfg_attr(not(test), no_std)]
extern crate alloc;

mod access;
mod api;
mod png_out;
mod server;

pub use access::Access;
pub use api::{Answer, ApiError, Ask, Book, ErrorCode, Library, Reply, SignIn, answer};
pub use server::{CONNECTIONS, HTTP_BUFFER, Link, config, router};
