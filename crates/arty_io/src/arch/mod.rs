// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Platform-private I/O backend implementations.
//!
//! Public types in [`crate`] wrap these backends in small closed enums so the
//! public API is completely uniform across Windows, Linux, and macOS/BSD.

pub(crate) mod mio_readiness;

#[cfg(windows)]
pub(crate) mod windows;

#[cfg(target_os = "linux")]
pub(crate) mod linux;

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
    // SAFETY: Every byte in `ptr..ptr + len` was just initialized above.
    unsafe { std::slice::from_raw_parts_mut(ptr, len) }
}
