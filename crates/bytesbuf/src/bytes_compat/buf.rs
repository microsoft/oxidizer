// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std_alloc::alloc::Allocator;

use bytes::BufMut;
use bytes::buf::UninitSlice;

use crate::BytesBuf;

// SAFETY: `remaining_mut`, `advance_mut`, and `chunk_mut` uphold `BufMut` semantics.
unsafe impl<A: Allocator + Clone + Send + 'static> BufMut for BytesBuf<A> {
    #[inline]
    fn remaining_mut(&self) -> usize {
        self.remaining_capacity()
    }

    #[inline]
    unsafe fn advance_mut(&mut self, cnt: usize) {
        // SAFETY: Forwarding safety requirements to the caller.
        unsafe {
            self.advance(cnt);
        }
    }

    #[inline]
    fn chunk_mut(&mut self) -> &mut UninitSlice {
        UninitSlice::uninit(self.first_unfilled_slice())
    }
}
