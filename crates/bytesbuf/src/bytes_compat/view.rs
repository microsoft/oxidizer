// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(any(test, feature = "std"))]
use std::io::IoSlice;

use bytes::Buf;

use crate::BytesView;

impl Buf for BytesView {
    fn remaining(&self) -> usize {
        self.len()
    }

    // #[gamma::skip(fn_value.empty_collection, tag = "timeout", reason = "Returning an empty chunk stalls Buf::copy_to_slice loops indefinitely.")]
    fn chunk(&self) -> &[u8] {
        self.first_slice()
    }

    #[cfg(any(test, feature = "std"))]
    fn chunks_vectored<'a>(&'a self, dst: &mut [IoSlice<'a>]) -> usize {
        // #[gamma::skip(cond.always_false, reason = "An empty output already makes slice_count zero, performs no loop iterations, and returns zero")]
        if dst.is_empty() {
            return 0;
        }

        let slice_count = self.spans_reversed.len().min(dst.len());

        for (i, span) in self.spans_reversed.iter().rev().take(slice_count).enumerate() {
            *dst.get_mut(i).expect("guarded by min()") = IoSlice::new(span);
        }

        slice_count
    }

    fn advance(&mut self, cnt: usize) {
        self.advance(cnt);
    }
}
