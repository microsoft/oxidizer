// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::alloc::{Layout, alloc, dealloc};
use std::mem::MaybeUninit;
use std::num::NonZero;
use std::ptr::NonNull;
use std::sync::atomic::{self, AtomicUsize};

use crate::mem::{Block, BlockRef, BlockRefDynamic, BlockRefVTable, BlockSize};
use crate::sync_fence::fence as final_owner_fence;

include!("std_alloc_block_impl.rs");

#[cfg(test)]
mod allocation_layout_tests {
    use super::*;

    #[test]
    fn std_block_layout_and_balanced_references() {
        for length in [1, 16, 127, 4096] {
            let length = NonZero::new(length).unwrap();
            assert_eq!(byte_array_layout(length).size(), length.get() as usize);
            assert_eq!(byte_array_layout(length).align(), 1);
            let state = new_block(length);
            // SAFETY: new_block initializes this state and creates one owned reference.
            assert_eq!(unsafe { state.as_ref() }.ref_count.load(atomic::Ordering::Relaxed), 1);
            let first = <StdAllocBlock as BlockRefDynamic>::clone(state);
            let second = <StdAllocBlock as BlockRefDynamic>::clone(first);
            assert_eq!(state, first);
            assert_eq!(state, second);
            // SAFETY: Three owned references retain the state.
            assert_eq!(unsafe { state.as_ref() }.ref_count.load(atomic::Ordering::Relaxed), 3);
            <StdAllocBlock as BlockRefDynamic>::drop(second);
            // SAFETY: Two owned references retain the state.
            assert_eq!(unsafe { state.as_ref() }.ref_count.load(atomic::Ordering::Relaxed), 2);
            <StdAllocBlock as BlockRefDynamic>::drop(first);
            // SAFETY: The original reference still owns live state.
            assert_eq!(unsafe { state.as_ref() }.ref_count.load(atomic::Ordering::Relaxed), 1);
            <StdAllocBlock as BlockRefDynamic>::drop(state);
        }
    }
}
