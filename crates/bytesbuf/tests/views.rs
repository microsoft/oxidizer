// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for `BytesView` creation, zero-copy slicing, `from_static`,
//! `from_owner` (including inline arrays under Miri Tree Borrows), and `std::io::Read`/`BufRead`.

#![cfg(feature = "std")]

use std::io::{BufRead, Read};

use bytesbuf::{BytesBuf, BytesView};
use static_assertions::assert_impl_all;

assert_impl_all!(BytesView: Clone, Default, Eq, PartialEq, std::hash::Hash, Send, Sync);

#[test]
fn from_static_zero_alloc_and_slice_ops() {
    let view = BytesView::from_static(b"hello static world");
    let clone = view.clone();
    assert_eq!(view, clone);
    assert_eq!(view.range(6..12), b"static");
    assert_eq!(view.range(6..), b"static world");
    assert_eq!(view.range(..5), b"hello");
    assert!(BytesView::from_static(b"").is_empty());
}

#[test]
fn from_owner_with_inline_array_is_tree_borrows_sound() {
    // Inline `[u8; 32]` would dangle if pointer were extracted before heap-boxing!
    let inline = [0x5Au8; 32];
    let view = BytesView::from_owner(inline);
    assert_eq!(view.len(), 32);
    assert_eq!(view, &[0x5Au8; 32]);
    let sub = view.range(4..20);
    drop(view);
    assert_eq!(sub, &[0x5Au8; 16]);
}

#[test]
fn io_read_and_buf_read_across_multiple_spans() {
    let mut view = BytesView::from_views([
        BytesView::from_static(b"line1\nli"),
        BytesBuf::from_slice(b"ne2\nline3").into_view(),
    ]);

    let mut line = String::new();
    view.read_line(&mut line).unwrap();
    assert_eq!(line, "line1\n");

    line.clear();
    view.read_line(&mut line).unwrap();
    assert_eq!(line, "line2\n");

    let mut rest = Vec::new();
    view.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, b"line3");
    assert!(view.is_empty());
}

#[test]
fn numeric_getters_across_span_boundaries() {
    let mut single = BytesView::from_static(&[0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]);
    assert_eq!(single.get_u64_be(), 0x0102_0304_0506_0708);
    assert!(single.is_empty());

    let mut view = BytesView::from_views([
        BytesView::from_static(&[0x01, 0x02]),
        BytesView::from_static(&[0x03, 0x04, 0x05]),
        BytesView::from_static(&[0x06, 0x07, 0x08]),
    ]);
    assert_eq!(view.get_u64_be(), 0x0102_0304_0506_0708);
    assert!(view.is_empty());
}

#[test]
fn concat_and_partial_consume() {
    let a = BytesBuf::from_slice(b"abc").into_view();
    let b = BytesBuf::from_slice(b"def").into_view();
    let combined = a.concat(b);
    assert_eq!(a, b"abc");
    assert_eq!(combined, b"abcdef");
    assert_eq!(combined.slices().len(), 2);
}

#[test]
fn debug_formats_static_and_backed_views() {
    let static_view = BytesView::from_static(b"hello");
    assert!(format!("{static_view:?}").contains("Static"));
    assert!(format!("{:?}", static_view.extend_lifetime()).contains("Static"));

    let inline_view = BytesBuf::from_slice(b"hello").into_view();
    assert!(format!("{inline_view:?}").contains("GlobalInline"));

    let mut ool_buf = bytesbuf::BytesBuf::with_capacity_aligned(64, 64);
    ool_buf.put_slice(b"hello");
    let ool_view = ool_buf.into_view();
    assert!(format!("{ool_view:?}").contains("GlobalOutOfLine"));

    let owner_view = BytesView::from_owner(b"hello".to_vec());
    assert!(format!("{owner_view:?}").contains("RawHeader"));
}

#[test]
fn empty_constructors_raw_owners_custom_alloc_and_from_static_slice() {
    use std::alloc::{AllocError, Allocator, Global, Layout};
    use std::ptr::NonNull;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use bytesbuf::raw::RawBlockHeader;

    #[derive(Clone)]
    struct CountingAlloc {
        allocs: Arc<AtomicUsize>,
        deallocs: Arc<AtomicUsize>,
    }

    // SAFETY: Delegates directly to `Global` while counting allocations and deallocations.
    unsafe impl Allocator for CountingAlloc {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            self.allocs.fetch_add(1, Ordering::Relaxed);
            Global.allocate(layout)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            self.deallocs.fetch_add(1, Ordering::Relaxed);
            // SAFETY: Forwarding caller contract to `Global`.
            unsafe { Global.deallocate(ptr, layout) };
        }
    }

    #[repr(C)]
    struct HeaderSlot {
        raw: RawBlockHeader,
        released: Arc<AtomicUsize>,
    }

    unsafe fn release_header(raw: NonNull<RawBlockHeader>) {
        // SAFETY: `raw` is the first `#[repr(C)]` field of `HeaderSlot`.
        let slot = unsafe { &*raw.cast::<HeaderSlot>().as_ptr() };
        slot.released.fetch_add(1, Ordering::Release);
    }

    assert!(BytesView::default().is_empty());
    assert!(BytesBuf::from_slice(b"").into_view().is_empty());
    assert!(BytesView::from_owner(Vec::<u8>::new()).is_empty());

    let from_ref: BytesView = b"static-ref".as_slice().into();
    assert_eq!(from_ref, b"static-ref");

    let alloc = CountingAlloc {
        allocs: Arc::new(AtomicUsize::new(0)),
        deallocs: Arc::new(AtomicUsize::new(0)),
    };
    assert!(BytesBuf::from_slice_in(b"", alloc.clone()).into_view().is_empty());
    assert_eq!(alloc.allocs.load(Ordering::Relaxed), 0);
    let copied = BytesBuf::from_slice_in(b"custom-copy", alloc.clone()).into_view();
    assert_eq!(copied, b"custom-copy");
    assert_eq!(alloc.allocs.load(Ordering::Relaxed), 1);
    drop(copied);
    assert_eq!(alloc.deallocs.load(Ordering::Relaxed), 1);

    // `from_raw_header` with zero length invokes `release` immediately.
    let released = Arc::new(AtomicUsize::new(0));
    let slot = Box::new(HeaderSlot {
        raw: RawBlockHeader::new(release_header),
        released: Arc::clone(&released),
    });
    let hdr_ptr = NonNull::from(&*slot).cast::<RawBlockHeader>();
    // SAFETY: `slot` outlives this call, refcount starts at 1, and `len == 0` invokes `release` immediately.
    let zero_hdr_view = unsafe { BytesView::from_raw_header(hdr_ptr, NonNull::dangling(), 0) };
    assert!(zero_hdr_view.is_empty());
    assert_eq!(released.load(Ordering::Acquire), 1);
}

#[test]
fn global_out_of_line_clone_and_multi_ref_drop() {
    let mut buf = bytesbuf::BytesBuf::with_capacity_aligned(128, 64);
    buf.put_slice(b"out-of-line-payload");
    let view1 = buf.into_view();
    let view2 = view1.clone();
    assert_eq!(view1, b"out-of-line-payload");
    assert_eq!(view2, b"out-of-line-payload");

    // First drop decrements refcount 2 -> 1 via shared-drop path; second drop frees via sole-owner fast path.
    drop(view1);
    assert_eq!(view2, b"out-of-line-payload");
    drop(view2);
}

#[test]
fn consume_all_slices_get_byte_and_copy_to_uninit_slice() {
    use std::mem::MaybeUninit;

    let mut view = BytesView::from_views([
        BytesView::from_static(b"A"),
        BytesView::from_static(b"BC"),
        BytesView::from_static(b"DEFG"),
    ]);

    // `get_byte` pops the 1-byte front span, then advances inside the 2-byte span.
    assert_eq!(view.get_byte(), b'A');
    assert_eq!(view.get_byte(), b'B');
    assert_eq!(view.get_byte(), b'C');
    assert_eq!(view, b"DEFG");

    // `consume_all_slices` visits each remaining slice in order and drains the view.
    let mut multi = BytesView::from_views([BytesView::from_static(b"ab"), BytesView::from_static(b"cde")]);
    let mut visited = Vec::new();
    multi.consume_all_slices(|slice| visited.push(slice.to_vec()));
    assert_eq!(visited, [b"ab".to_vec(), b"cde".to_vec()]);
    assert!(multi.is_empty());

    // `copy_to_uninit_slice` across multiple spans plus empty destination.
    let mut src = BytesView::from_views([BytesView::from_static(b"hel"), BytesView::from_static(b"lo!")]);
    src.copy_to_uninit_slice(&mut []);
    assert_eq!(src.len(), 6);

    let mut dst = [MaybeUninit::<u8>::uninit(); 5];
    src.copy_to_uninit_slice(&mut dst);
    // SAFETY: All 5 elements were initialized by `copy_to_uninit_slice`.
    let copied: [u8; 5] = unsafe { std::mem::transmute(dst) };
    assert_eq!(&copied, b"hello");
    assert_eq!(src, b"!");
}

#[test]
fn get_bytes_detaches_whole_and_partial_spans_and_checks_bounds() {
    let mut view = BytesView::from_views([
        BytesBuf::from_slice(b"AAA").into_view(),
        BytesBuf::from_slice(b"BBBB").into_view(),
        BytesBuf::from_slice(b"CCCCC").into_view(),
    ]);

    // Out-of-bounds returns None without mutating the view.
    assert_eq!(view.get_bytes_checked(13), None);
    assert_eq!(view.len(), 12);

    // Zero-length detaches an empty view without mutating.
    assert!(view.get_bytes(0).is_empty());
    assert_eq!(view.len(), 12);

    // 1-byte detach works cleanly (distinguishes `len == 0` from `len == 1`).
    let mut two = BytesView::from_static(b"xy");
    assert_eq!(two.get_bytes(1), b"x");
    assert_eq!(two, b"y");

    // Multi-span `advance` advances past the first span and partially into the second.
    let mut adv = BytesView::from_views([BytesView::from_static(b"aaa"), BytesView::from_static(b"bbbb")]);
    adv.advance(5);
    assert_eq!(adv, b"bb");

    // Detach spanning whole first span + partial second span.
    let head = view.get_bytes(5);
    assert_eq!(head, b"AAABB");
    assert_eq!(head.slices().len(), 2);
    assert_eq!(view, b"BBCCCCC");

    // Detach whole remaining front span cleanly.
    let mid = view.get_bytes(2);
    assert_eq!(mid, b"BB");
    assert_eq!(view, b"CCCCC");

    // Detach exact remaining length moves the whole view cleanly.
    let tail = view.get_bytes(5);
    assert_eq!(tail, b"CCCCC");
    assert!(view.is_empty());
}

#[test]
#[should_panic(expected = "requested byte count exceeds remaining view length")]
fn get_bytes_panics_when_out_of_bounds() {
    let mut view = BytesView::from_static(b"hi");
    let _ = view.get_bytes(3);
}

#[test]
fn partial_eq_variants_and_mismatches() {
    let view = BytesView::from_views([BytesView::from_static(b"he"), BytesView::from_static(b"llo")]);

    // Different lengths between BytesViews.
    assert_ne!(view, BytesView::from_static(b"hell"));

    // BytesView vs `[u8]` / `&[u8]` / `[u8; N]` / `&[u8; N]` in both directions.
    let slice: &[u8] = b"hello";
    let short: &[u8] = b"hell";
    let wrong: &[u8] = b"hellx";
    assert_eq!(view, slice);
    assert_ne!(view, short);
    assert_ne!(view, wrong);
    assert_eq!(slice, view);
    assert!(<[u8] as PartialEq<BytesView>>::eq(slice, &view));
    assert!(!<[u8] as PartialEq<BytesView>>::eq(wrong, &view));

    let array: [u8; 5] = *b"hello";
    let wrong_array: [u8; 5] = *b"hellx";
    assert_eq!(view, array);
    assert_ne!(view, wrong_array);
    assert_eq!(array, view);
    assert_ne!(wrong_array, view);
    assert_eq!(b"hello", view);
    assert_ne!(b"hellx", view);
    assert_eq!(view, b"hello");
    assert_ne!(view, b"hellx");
    assert_ne!(wrong, view);

    // ExactSizeIterator::size_hint reports exact span count as slices are consumed.
    let mut slices = view.slices();
    assert_eq!(slices.size_hint(), (2, Some(2)));
    assert_eq!(slices.next(), Some(&b"he"[..]));
    assert_eq!(slices.size_hint(), (1, Some(1)));
    assert_eq!(slices.next_back(), Some(&b"llo"[..]));
    assert_eq!(slices.size_hint(), (0, Some(0)));
}

#[test]
fn range_checked_handles_all_bound_kinds_and_multi_span_hash() {
    use std::hash::{DefaultHasher, Hash, Hasher};
    use std::ops::Bound::{Excluded, Included, Unbounded};

    let view = BytesView::from_views([BytesView::from_static(b"abc"), BytesView::from_static(b"def")]);
    assert_eq!(view.range_checked((Included(1), Included(4))).unwrap(), b"bcde");
    // Range starting and ending strictly inside a non-first span.
    let mid_span_view = BytesView::from_views([BytesView::from_static(b"abc"), BytesView::from_static(b"defgh")]);
    assert_eq!(mid_span_view.range_checked(4..6).unwrap(), b"ef");

    // Multi-span `copy_to_uninit_slice` where `dst.len() > first_slice.len()` and bytes after the
    // first slice differ from the second span (so over-reading the first slice is caught).
    let mut copy_view = BytesView::from_views([BytesView::from_static(b"abZZZ").range(0..2), BytesView::from_static(b"cde")]);
    let mut dst = [std::mem::MaybeUninit::uninit(); 5];
    copy_view.copy_to_uninit_slice(&mut dst);
    // SAFETY: `copy_to_uninit_slice` initialized all 5 bytes.
    let copied: [u8; 5] = unsafe { std::mem::transmute(dst) };
    assert_eq!(&copied, b"abcde");
    assert!(copy_view.is_empty());
    assert_eq!(view.range_checked((Included(1), Excluded(4))).unwrap(), b"bcd");
    assert_eq!(view.range_checked((Included(4), Unbounded)).unwrap(), b"ef");
    assert_eq!(view.range_checked((Excluded(0), Included(4))).unwrap(), b"bcde");
    assert_eq!(view.range_checked((Excluded(0), Excluded(4))).unwrap(), b"bcd");
    assert_eq!(view.range_checked((Excluded(2), Unbounded)).unwrap(), b"def");
    assert_eq!(view.range_checked((Unbounded, Included(2))).unwrap(), b"abc");
    assert_eq!(view.range_checked((Unbounded, Excluded(2))).unwrap(), b"ab");
    assert_eq!(view.range_checked((Unbounded::<usize>, Unbounded::<usize>)).unwrap(), b"abcdef");
    assert!(view.range_checked((Included(2), Excluded(2))).unwrap().is_empty());
    assert!(view.range_checked((Included(4), Included(1))).is_none());
    assert!(view.range_checked((Included(4), Excluded(1))).is_none());
    assert!(view.range_checked((Included(10), Unbounded)).is_none());
    assert!(view.range_checked((Included(0), Excluded(10))).is_none());
    assert!(view.range_checked((Excluded(usize::MAX), Unbounded)).is_none());
    assert!(view.range_checked((Unbounded, Included(usize::MAX))).is_none());

    // Hash across 64-byte block boundary with small spans matches contiguous view.
    let payload: Vec<u8> = (0..200u8).collect();
    let single = BytesView::from(payload.clone());
    let segmented = BytesView::from_views(payload.chunks(7).map(|chunk| BytesView::from(chunk.to_vec())));

    let mut h1 = DefaultHasher::new();
    let mut h2 = DefaultHasher::new();
    single.hash(&mut h1);
    segmented.hash(&mut h2);
    assert_eq!(h1.finish(), h2.finish());
}
