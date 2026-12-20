// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Bytes compatibility contracts for buffer lifetimes and segmented views.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytesbuf::BytesView;
use bytesbuf_testing::define_test_memory;

define_test_memory!();

#[test]
fn bytes_owner_lifetime_and_segmented_roundtrip() {
    struct TrackedOwner {
        bytes: [u8; 5],
        drops: Arc<AtomicUsize>,
    }

    impl AsRef<[u8]> for TrackedOwner {
        fn as_ref(&self) -> &[u8] {
            &self.bytes
        }
    }

    impl Drop for TrackedOwner {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    let drops = Arc::new(AtomicUsize::new(0));
    let bytes = bytes::Bytes::from_owner(TrackedOwner {
        bytes: [2, 3, 5, 7, 11],
        drops: Arc::clone(&drops),
    });
    let view = BytesView::from(bytes);
    let clone = view.clone();
    let guard = clone.extend_lifetime();
    drop(view);
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    assert_eq!(clone, [2, 3, 5, 7, 11].as_slice());
    drop(clone);
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    drop(guard);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    for width in [1, 2, 5] {
        let view = BytesView::from_views(b"abcde".chunks(width).map(|chunk| BytesView::from(chunk.to_vec())));
        let bytes: bytes::Bytes = view.into();
        assert_eq!(bytes.as_ref(), b"abcde");
    }
    let empty: bytes::Bytes = BytesView::new().into();
    assert!(empty.is_empty());

    let memory = test_memory::TestMemory::with_block_size(std::num::NonZero::new(2).expect("test block size must be nonzero"));
    let mut view = BytesView::copied_from_slice(b"abcde", &memory);
    let mut empty = [];
    bytes::Buf::copy_to_slice(&mut view, &mut empty);
    assert_eq!(bytes::Buf::remaining(&view), 5);
    let mut destination = [0; 3];
    bytes::Buf::copy_to_slice(&mut view, &mut destination);
    assert_eq!(&destination, b"abc");
    assert_eq!(view, b"de");
}
