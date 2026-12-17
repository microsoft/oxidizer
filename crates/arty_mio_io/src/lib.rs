// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Readiness-based TCP, UDP, and File I/O on Arty (`arty_mio`) built cleanly on
//! native Rust 1.100 `Allocator` [`bytesbuf`] and [`bytesbuf_io`].
//!
//! Uses `mio`'s own `Read`/`Write`/`recv_from`/`send_to` methods so Windows
//! `AFD_POLL` readiness always re-arms on `WouldBlock`. Supports both
//! caller-owned `BytesBuf<A>` buffers and zero-allocation [`RecvPool`](arty_io_slab::RecvPool) slots.

#![deny(missing_docs)]
#![allow(clippy::missing_errors_doc, reason = "I/O methods return standard std::io::Result")]

mod file;
mod tcp;
mod udp;

pub use file::MioFile;
pub use tcp::{MioTcpListener, MioTcpReadHalf, MioTcpStream, MioTcpWriteHalf};
pub use udp::MioUdpSocket;

use std::io;

use arty::io::ContextHandle;
use arty::task::Context;
use arty_mio::{MioContext, MioOptions};

/// Default read buffer size used by `Read::read_any` when no [`RecvPool`](arty_io_slab::RecvPool) is attached.
pub const DEFAULT_READ_CHUNK_SIZE: usize = 64 * 1024;

pub(crate) fn mio_context(cx: &Context) -> io::Result<ContextHandle<MioContext>> {
    cx.io()
        .context::<MioContext>(|| Ok(MioOptions::default()))
        .map_err(io::Error::other)
}

/// Zero-initializes a `&mut [MaybeUninit<u8>]` slice for safe handoff to
/// `std::io::Read` / `mio` APIs that take `&mut [u8]`.
#[inline]
pub(crate) fn zero_uninit_slice(slice: &mut [std::mem::MaybeUninit<u8>]) -> &mut [u8] {
    let ptr = slice.as_mut_ptr().cast::<u8>();
    let len = slice.len();
    // SAFETY: `ptr` is valid for `len` writable bytes.
    unsafe {
        std::ptr::write_bytes(ptr, 0, len);
    }
    // SAFETY: Every byte in `ptr..ptr + len` was just initialized to zero above.
    unsafe { std::slice::from_raw_parts_mut(ptr, len) }
}
