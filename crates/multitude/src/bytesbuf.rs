// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! [`BytesBuf`] allocation backed by [`Arena`] chunks.
//!
//! # Usage
//!
//! ```
//! # #[cfg(feature = "bytesbuf")] {
//! use multitude::Arena;
//!
//! let arena = Arena::new();
//!
//! let mut buf = arena.reserve(64);
//! buf.put_slice(b"hello, arena!");
//! let view = buf.into_view();
//! assert_eq!(view.len(), 13);
//! # }
//! ```

use core::mem::MaybeUninit;
use core::ptr::NonNull;

use allocator_api2::alloc::Allocator;
use bytesbuf::BytesBuf;

use crate::{Arc, Arena};

impl<A: Allocator + Clone + Send + Sync + 'static> Arena<A> {
    /// Reserves `min_bytes` of arena-backed buffer space as a [`BytesBuf`].
    ///
    /// # Panics
    ///
    /// Panics if `min_bytes > u32::MAX` or if the arena's underlying allocator fails.
    #[must_use]
    pub fn reserve(&self, min_bytes: usize) -> BytesBuf {
        if min_bytes == 0 {
            return BytesBuf::new();
        }

        assert!(
            u32::try_from(min_bytes).is_ok(),
            "multitude::Arena::reserve: min_bytes exceeds u32::MAX, which is the bytesbuf block size limit"
        );

        let arc: Arc<[MaybeUninit<u8>], A> = self.alloc_uninit_slice_arc::<u8>(min_bytes);

        // Obtain the raw pointer via `Arc::as_ptr` rather than `&*arc` to avoid creating a
        // `SharedReadOnly` retag on the slice — `BytesBuf` writes into the returned buffer.
        let slice_ptr: *const [MaybeUninit<u8>] = Arc::as_ptr(&arc);
        // SAFETY: `Arc::as_ptr` returns a non-null pointer into the arena-resident slice.
        let ptr = unsafe { NonNull::new_unchecked(slice_ptr.cast::<u8>().cast_mut()) };

        // SAFETY: `arc` keeps the arena chunk resident and exclusively writable until dropped,
        // and moving `arc` into a heap `Box` does not move the chunk backing `ptr`.
        unsafe { BytesBuf::from_raw_owner_mut(arc, ptr, min_bytes) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_allocates_exact_requested_slice_length_in_bump_chunk() {
        let arena = Arena::builder().with_capacity(64 * 1024).build();
        let mut b64_a = arena.reserve(64);
        let mut b64_b = arena.reserve(64);
        let mut b65_a = arena.reserve(65);
        let mut b65_b = arena.reserve(65);
        let p64_a = b64_a.first_unfilled_slice().as_ptr().addr();
        let p64_b = b64_b.first_unfilled_slice().as_ptr().addr();
        let p65_a = b65_a.first_unfilled_slice().as_ptr().addr();
        let p65_b = b65_b.first_unfilled_slice().as_ptr().addr();
        let stride_64 = p64_b.abs_diff(p64_a);
        let stride_65 = p65_b.abs_diff(p65_a);
        assert!(
            stride_65 > stride_64,
            "65-byte arena reserve stride ({stride_65}) must exceed 64-byte stride ({stride_64})"
        );
    }
}
