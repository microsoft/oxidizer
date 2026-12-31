// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for `BytesBuf` construction, writing, alignment, custom allocators,
//! intrusive `RawBlockHeader`, `!Sync` raw owners, and `std::io::Write`.

#![cfg(feature = "std")]

use std::alloc::{AllocError, Allocator, Global, Layout};
use std::cell::Cell;
use std::io::Write;
use std::marker::PhantomData;
use std::num::NonZeroUsize;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytesbuf::alloc::BufferAllocator;
use bytesbuf::raw::RawBlockHeader;
use bytesbuf::{BytesBuf, BytesView};
use static_assertions::assert_impl_all;

assert_impl_all!(BytesBuf: Send, Sync);
assert_impl_all!(BytesBuf<BufferAllocator>: Send, Sync);
assert_impl_all!(BufferAllocator: Allocator, Clone, Send, Sync, Default, std::fmt::Debug);

#[derive(Clone, Debug)]
struct CountingAllocator {
    allocs: Arc<AtomicUsize>,
    deallocs: Arc<AtomicUsize>,
}

impl CountingAllocator {
    fn new() -> Self {
        Self {
            allocs: Arc::new(AtomicUsize::new(0)),
            deallocs: Arc::new(AtomicUsize::new(0)),
        }
    }
}

// SAFETY: Delegates directly to `Global` while counting allocations and deallocations.
unsafe impl Allocator for CountingAllocator {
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

#[test]
fn auto_growing_put_and_into_view_round_trip() {
    let mut buf = BytesBuf::new();
    assert_eq!(buf.len(), 0);
    assert!(buf.is_empty());
    assert_eq!(buf.capacity(), 0);

    buf.put_slice(b"hello");
    buf.put_byte(b' ');
    buf.put_u32_be(0x1234_5678);
    buf.put_u64_le(0xDEAD_BEEF_CAFE_BABEu64);
    buf.put_byte_repeated(b'z', 2048);

    assert_eq!(buf.len(), 6 + 4 + 8 + 2048);
    let mut view = buf.into_view();
    assert_eq!(view.len(), 6 + 4 + 8 + 2048);

    let mut head = [0u8; 6];
    view.copy_to_slice(&mut head);
    assert_eq!(&head, b"hello ");
    assert_eq!(view.get_u32_be(), 0x1234_5678);
    assert_eq!(view.get_u64_le(), 0xDEAD_BEEF_CAFE_BABEu64);
    assert_eq!(view.to_vec(), vec![b'z'; 2048]);
}

#[test]
fn std_io_write_auto_grows_across_large_payload() {
    let mut buf = BytesBuf::new();
    let payload: Vec<u8> = (0..100_000usize).map(|i| u8::try_from(i % 251).unwrap()).collect();
    for chunk in payload.chunks(137) {
        buf.write_all(chunk).unwrap();
    }
    buf.flush().unwrap();
    let view = buf.into_view();
    assert_eq!(view.len(), payload.len());
    assert_eq!(view.to_vec(), payload);
}

#[test]
fn reserve_contiguous_and_aligned_guarantees_first_unfilled_slice() {
    let mut buf = BytesBuf::with_capacity(64);
    let cap = buf.remaining_capacity();
    buf.put_byte_repeated(0xAA, cap - 3);
    assert_eq!(buf.first_unfilled_slice().len(), 3);

    // flate2 flush requires >= 7 contiguous bytes.
    buf.reserve_contiguous(7);
    assert!(buf.first_unfilled_slice().len() >= 7);
    buf.put_slice(b"1234567");

    // 4 KiB DMA alignment for FILE_FLAG_NO_BUFFERING.
    buf.reserve_aligned(4096, 4096);
    let slice = buf.first_unfilled_slice();
    assert!(slice.len() >= 4096);
    assert_eq!(slice.as_ptr().addr() % 4096, 0);

    let view = buf.into_view();
    assert_eq!(view.len(), (cap - 3) + 7);
}

#[test]
fn custom_allocator_inline_out_of_line_and_reserve_in() {
    let alloc = CountingAllocator::new();
    // Inline block (< 64 KiB, align <= 16).
    let mut small = BytesBuf::with_capacity_in(4096, alloc.clone());
    small.put_byte_repeated(0x33, 4096);
    let v_small = small.into_view();
    assert_eq!(alloc.allocs.load(Ordering::Relaxed), 1);

    // Out-of-line block (>= 64 KiB).
    let mut large = BytesBuf::with_capacity_in(65_536, alloc.clone());
    assert!(large.remaining_capacity() >= 65_536);
    large.put_byte_repeated(0x55, 65_536);
    let v_large = large.into_view();
    assert_eq!(alloc.allocs.load(Ordering::Relaxed), 2);

    // Growing a Global buffer with `reserve_in` from `alloc`.
    let mut global_buf = BytesBuf::new();
    global_buf.reserve_in(1024, &alloc);
    global_buf.put_slice(b"from custom");
    let v_mixed = global_buf.into_view();
    assert_eq!(alloc.allocs.load(Ordering::Relaxed), 3);

    assert_eq!(v_small.len(), 4096);
    assert_eq!(v_large.len(), 65_536);
    assert_eq!(v_mixed, b"from custom");

    drop(v_small);
    drop(v_large);
    drop(v_mixed);
    assert_eq!(alloc.deallocs.load(Ordering::Relaxed), 3);
}

#[test]
fn buffer_allocator_global_and_shared_round_trip() {
    let g = BufferAllocator::new(Global);
    assert!(g.is_global());
    assert_eq!(g.preferred_block_size(), None);
    let g2 = BufferAllocator::new(g);
    assert!(g2.is_global());

    let counting = CountingAllocator::new();
    let d = BufferAllocator::new(counting.clone());
    assert!(!d.is_global());
    assert_eq!(d.preferred_block_size(), None);
    let d2 = BufferAllocator::new(d.clone());
    assert!(!d2.is_global());

    let mut buf = BytesBuf::with_capacity_in(512, d);
    buf.put_slice(b"dyn-backed");
    let view = buf.into_view();
    assert_eq!(view, b"dyn-backed");
    assert_eq!(counting.allocs.load(Ordering::Relaxed), 1);
    drop(view);
    assert_eq!(counting.deallocs.load(Ordering::Relaxed), 1);
}

#[test]
fn buffer_allocator_preferred_block_size_splits_large_reservations_and_fits_exact_slab() {
    let counting = CountingAllocator::new();
    let hint_16k = NonZeroUsize::new(16_384).unwrap();
    let alloc = BufferAllocator::with_preferred_block_size(counting.clone(), hint_16k);
    assert!(!alloc.is_global());
    assert_eq!(alloc.preferred_block_size(), Some(hint_16k));

    // Re-wrapping via `new` or `with_preferred_block_size` with the same hint reuses without double-wrapping.
    let reused_new = BufferAllocator::new(alloc.clone());
    assert_eq!(reused_new.preferred_block_size(), Some(hint_16k));
    let reused_same = BufferAllocator::with_preferred_block_size(alloc.clone(), hint_16k);
    assert_eq!(reused_same.preferred_block_size(), Some(hint_16k));

    // Overriding with a different hint wraps cleanly and reports the new size.
    let hint_4k = NonZeroUsize::new(4096).unwrap();
    let overridden = BufferAllocator::with_preferred_block_size(alloc.clone(), hint_4k);
    assert_eq!(overridden.preferred_block_size(), Some(hint_4k));

    // Reserving 48 KiB splits cleanly into 3 x 16 KiB spans, each requesting <= 16 KiB.
    let mut buf = BytesBuf::with_capacity_in(48 * 1024, alloc);
    assert_eq!(buf.remaining_capacity(), 48 * 1024);
    assert_eq!(counting.allocs.load(Ordering::Relaxed), 3);
    buf.put_byte_repeated(0xAB, 48 * 1024);
    let view = buf.into_view();
    assert_eq!(view.slices().len(), 3);
    for slice in view.slices() {
        assert_eq!(slice.len(), 16 * 1024);
    }
    drop(view);
    assert_eq!(counting.deallocs.load(Ordering::Relaxed), 3);
}

#[test]
fn from_raw_owner_mut_accepts_non_sync_owner_and_drops_once() {
    struct NonSyncOwner {
        raw: NonNull<u8>,
        layout: Layout,
        dropped: Arc<AtomicUsize>,
        _not_sync: PhantomData<Cell<()>>,
    }

    // SAFETY: Exclusively owns `raw` and only drops it once.
    unsafe impl Send for NonSyncOwner {}

    impl Drop for NonSyncOwner {
        fn drop(&mut self) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            // SAFETY: Allocated from `Global` with `self.layout`.
            unsafe { Global.deallocate(self.raw, self.layout) };
        }
    }

    let dropped = Arc::new(AtomicUsize::new(0));
    let layout = Layout::from_size_align(128, 16).unwrap();
    let raw = Global.allocate(layout).unwrap().cast::<u8>();
    let owner = NonSyncOwner {
        raw,
        layout,
        dropped: Arc::clone(&dropped),
        _not_sync: PhantomData,
    };

    // SAFETY: `raw` owns 128 exclusive writable bytes until `owner` drops.
    let mut buf = unsafe { BytesBuf::from_raw_owner_mut(owner, raw, 128) };
    assert_eq!(buf.remaining_capacity(), 128);
    buf.put_slice(b"arena-style");
    let guard = buf.extend_lifetime();
    let view = buf.into_view();
    assert_eq!(view, b"arena-style");
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
    drop(view);
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
    drop(guard);
    assert_eq!(dropped.load(Ordering::Relaxed), 1);

    // Zero-length `from_raw_owner_mut` drops the owner immediately and returns an empty buffer.
    let raw_zero = Global.allocate(layout).unwrap().cast::<u8>();
    let owner_zero = NonSyncOwner {
        raw: raw_zero,
        layout,
        dropped: Arc::clone(&dropped),
        _not_sync: PhantomData,
    };
    // SAFETY: `len == 0` never accesses `raw_zero` and drops `owner_zero` immediately.
    let empty_buf = unsafe { BytesBuf::from_raw_owner_mut(owner_zero, raw_zero, 0) };
    assert_eq!(dropped.load(Ordering::Relaxed), 2);
    assert_eq!(empty_buf.capacity(), 0);
}

#[test]
fn intrusive_raw_block_header_recycles_slot_zero_alloc() {
    #[repr(C)]
    struct SlotHeader {
        raw: RawBlockHeader,
        recycled: Arc<AtomicUsize>,
    }

    unsafe fn release_slot(raw: NonNull<RawBlockHeader>) {
        // SAFETY: `raw` is the first `#[repr(C)]` field of `SlotHeader`.
        let slot = unsafe { &*raw.cast::<SlotHeader>().as_ptr() };
        slot.recycled.fetch_add(1, Ordering::Release);
    }

    let recycled = Arc::new(AtomicUsize::new(0));
    let mut backing = vec![0u8; 256];
    let slot = Box::new(SlotHeader {
        raw: RawBlockHeader::new(release_slot),
        recycled: Arc::clone(&recycled),
    });

    let ptr = NonNull::new(backing.as_mut_ptr()).unwrap();
    // Derive provenance from the full `SlotHeader` rather than `&slot.raw`, because `release_slot`
    // casts the pointer back to `SlotHeader` and reads `slot.recycled` past `RawBlockHeader`.
    let hdr_ptr = NonNull::from(&*slot).cast::<RawBlockHeader>();

    // SAFETY: `slot` outlives the buffer/views and `backing` is exclusively owned here.
    let mut buf = unsafe { BytesBuf::from_raw_header_mut(hdr_ptr, ptr, 256) };
    assert_eq!(buf.remaining_capacity(), 256);
    buf.put_slice(b"ring-payload");
    let view1 = buf.into_view();
    let view2 = view1.clone();
    assert_eq!(slot.raw.ref_count(), 2);
    drop(view1);
    assert_eq!(recycled.load(Ordering::Acquire), 0);
    drop(view2);
    assert_eq!(recycled.load(Ordering::Acquire), 1);

    // Reuse the same slot header without allocating.
    // SAFETY: All prior views dropped.
    unsafe { slot.raw.reset() };
    // SAFETY: `backing[..12]` contains `"ring-payload"`.
    let view3 = unsafe { BytesView::from_raw_header(hdr_ptr, ptr, 12) };
    assert_eq!(view3, b"ring-payload");
    drop(view3);
    assert_eq!(recycled.load(Ordering::Acquire), 2);
}

#[test]
fn vectored_write_and_split_off_remaining() {
    let mut buf = BytesBuf::with_capacity(64);
    assert_eq!(buf.capacity(), buf.remaining_capacity());
    let total = buf.remaining_capacity();
    let mut split = buf.split_off_remaining(total / 2);

    let mut vw = buf.begin_vectored_write(Some(8));
    let mut written = 0;
    for slice in vw.slices_mut() {
        for slot in slice.iter_mut() {
            slot.write(0x42);
            written += 1;
        }
    }
    // SAFETY: We initialized `written` sequential bytes.
    unsafe { vw.commit(written) };
    assert_eq!(buf.len(), 8);
    assert_eq!(buf.capacity(), 8 + buf.remaining_capacity());
    assert_eq!(buf.consume_all(), &[0x42; 8]);

    split.put_slice(b"tail");
    assert_eq!(split.into_view(), b"tail");
}

#[test]
fn zero_alloc_invariants_and_boundary_operations() {
    // Multi-span append & peek must preserve exact span order.
    let mut multi_buf = BytesBuf::new();
    let seg = BytesView::from_views([
        BytesView::from_static(b"one-"),
        BytesView::from_static(b"two-"),
        BytesView::from_static(b"three"),
    ]);
    multi_buf.put_bytes(seg);
    assert_eq!(multi_buf.peek(), b"one-two-three");
    assert_eq!(multi_buf.into_view(), b"one-two-three");

    // `BufferAllocator::with_preferred_block_size` wraps an unhinted BufferAllocator with the new hint
    // and avoids double-wrapping when the same hint is already present.
    let unhinted = BufferAllocator::new(CountingAllocator::new());
    let hint = std::num::NonZeroUsize::new(4096).unwrap();
    let hinted = BufferAllocator::with_preferred_block_size(unhinted, hint);
    assert_eq!(hinted.preferred_block_size(), Some(hint));
    let same_hint = BufferAllocator::with_preferred_block_size(hinted, hint);
    assert_eq!(same_hint.preferred_block_size(), Some(hint));

    // `reserve_aligned` must allocate a new aligned block when the existing slice is unaligned or too short.
    let mut abuf = BytesBuf::with_capacity_aligned(64, 64);
    abuf.put_slice(b"x"); // advance by 1 byte from a 64-byte-aligned address -> addr % 64 == 1
    abuf.reserve_aligned(16, 64);
    let aligned_slice = abuf.first_unfilled_slice();
    assert!(aligned_slice.len() >= 16);
    assert_eq!(aligned_slice.as_ptr().addr() % 64, 0);
    // Test an even unaligned offset from a 128-byte-aligned base (bits 0 and 6 both 0) so
    // higher alignment bits in `(addr & (align - 1)) == 0` are exercised deterministically.
    let mut even_unaligned = BytesBuf::with_capacity_aligned(128, 128);
    even_unaligned.put_slice(b"xy"); // addr % 128 == 2
    assert_eq!(even_unaligned.first_unfilled_slice().as_ptr().addr() % 128, 2);
    even_unaligned.reserve_aligned(16, 64);
    let even_slice = even_unaligned.first_unfilled_slice();
    assert!(even_slice.len() >= 16);
    assert_eq!(even_slice.as_ptr().addr() % 64, 0);
    // Re-calling with a strictly larger `min_bytes` forces a new block even though already 64-byte aligned.
    let big_need = aligned_slice.len() + 64;
    abuf.reserve_aligned(big_need, 64);
    assert!(abuf.first_unfilled_slice().len() >= big_need);
    assert_eq!(abuf.first_unfilled_slice().as_ptr().addr() % 64, 0);

    // `reserve_contiguous(1)` on an empty buffer allocates, and `exact_front + 1` grows front slice.
    let mut contig = BytesBuf::new();
    contig.reserve_contiguous(1);
    let c1 = contig.first_unfilled_slice().len();
    assert!(c1 >= 1);
    contig.reserve_contiguous(c1 + 1);
    assert!(contig.first_unfilled_slice().len() > c1);

    // Custom allocator with `align > 16` must honor alignment (spilling to out-of-line allocation).
    let mut custom_aligned = BytesBuf::with_capacity_aligned_in(64, 64, CountingAllocator::new());
    assert_eq!(custom_aligned.first_unfilled_slice().as_ptr().addr() % 64, 0);

    // Zero-allocation invariants for empty/no-op operations.
    let zero_alloc = CountingAllocator::new();
    let empty_from_slice = BytesBuf::from_slice_in(b"", zero_alloc.clone());
    assert_eq!(empty_from_slice.capacity(), 0);
    let empty_cap = BytesBuf::with_capacity_in(0, zero_alloc.clone());
    assert_eq!(empty_cap.capacity(), 0);
    let mut empty_aligned = BytesBuf::with_capacity_aligned_in(0, 64, zero_alloc.clone());
    assert_eq!(empty_aligned.capacity(), 0);
    empty_aligned.reserve_contiguous(0);
    empty_aligned.reserve_aligned(0, 64);
    empty_aligned.put_slice(b"");
    empty_aligned.put_byte_repeated(0xAA, 0);
    assert_eq!(zero_alloc.allocs.load(Ordering::Relaxed), 0);

    // Single-byte aligned allocation allocates exactly once.
    let one_alloc = CountingAllocator::new();
    let one_aligned = BytesBuf::with_capacity_aligned_in(1, 64, one_alloc.clone());
    assert!(one_aligned.remaining_capacity() >= 1);
    assert_eq!(one_alloc.allocs.load(Ordering::Relaxed), 1);

    // `reserve`, `reserve_contiguous`, `reserve_aligned`, and `reserve_in` perform zero
    // allocations when existing capacity already satisfies the request.
    let reuse_alloc = CountingAllocator::new();
    let mut reuse = BytesBuf::with_capacity_aligned_in(64, 64, reuse_alloc.clone());
    let allocs_before = reuse_alloc.allocs.load(Ordering::Relaxed);
    let exact_rem = reuse.remaining_capacity();
    let exact_front = reuse.first_unfilled_slice().len();
    reuse.reserve(exact_rem);
    reuse.reserve_contiguous(exact_front);
    reuse.reserve_aligned(exact_front, 64);
    let other_alloc = CountingAllocator::new();
    reuse.reserve_in(exact_rem, &other_alloc);
    assert_eq!(reuse_alloc.allocs.load(Ordering::Relaxed), allocs_before);
    assert_eq!(other_alloc.allocs.load(Ordering::Relaxed), 0);
    reuse.reserve_in(exact_rem + 1, &other_alloc);
    assert_eq!(other_alloc.allocs.load(Ordering::Relaxed), 1);
    assert!(reuse.remaining_capacity() > exact_rem);

    // `begin_vectored_write_checked` accepts exact `remaining_capacity()` and stops yielding
    // slices once `max_len` reaches zero on a multi-builder buffer.
    let first_len = reuse.first_unfilled_slice().len();
    assert!(reuse.begin_vectored_write_checked(Some(reuse.remaining_capacity())).is_some());
    {
        let mut capped = reuse.begin_vectored_write(Some(first_len));
        assert_eq!(capped.slices_mut().count(), 1);
    }
}

#[test]
fn multi_span_consume_and_split_off_boundaries() {
    // Filling the front builder completely triggers `freeze_full_first_builder` and updates
    // `frozen`, then multi-span `consume_checked` exercises exact and partial frozen boundaries.
    let mut fill_buf = BytesBuf::with_capacity(64);
    let b1_cap = fill_buf.remaining_capacity();
    fill_buf.put_byte_repeated(b'A', b1_cap);
    fill_buf.put_slice(b"BBBB");
    assert!(fill_buf.consume_checked(0).unwrap().is_empty());
    assert_eq!(fill_buf.consume_checked(1).unwrap(), b"A");
    assert_eq!(fill_buf.consume_checked(b1_cap - 1).unwrap().len(), b1_cap - 1);
    assert_eq!(fill_buf.consume_checked(2).unwrap(), b"BB");
    assert_eq!(fill_buf.consume_all(), b"BB");

    // Consuming across multiple complete frozen spans plus a partial trailing span.
    let mut multi_consume = BytesBuf::new();
    multi_consume.put_bytes(BytesView::from_views([
        BytesView::from_static(b"aaa"),
        BytesView::from_static(b"bbb"),
        BytesView::from_static(b"ccc"),
    ]));
    assert_eq!(multi_consume.consume(7), b"aaabbbc");
    assert_eq!(multi_consume.into_view(), b"cc");

    // Multi-builder `split_off_remaining_checked` covers count == 0, 1, exact spare, partial,
    // and consuming from the split buffer (verifies `frozen == 0`).
    let mut split_multi = BytesBuf::with_capacity(64);
    let rem1 = split_multi.remaining_capacity();
    split_multi.reserve(rem1 + 1024);
    let rem2 = split_multi.remaining_capacity();
    split_multi.reserve(rem2 + 4096);
    split_multi.put_slice(b"used");
    assert_eq!(split_multi.split_off_remaining_checked(0).unwrap().capacity(), 0);
    let one = split_multi.split_off_remaining_checked(1).unwrap();
    assert_eq!(one.remaining_capacity(), 1);
    let rem_before = split_multi.remaining_capacity();
    // Request strictly smaller than the 4 KiB spare at index 0 (so index 0 cannot be taken whole)
    // but larger than the 1 KiB spare at index 1.
    let mut mid = split_multi.split_off_remaining_checked(2048).unwrap();
    assert_eq!(mid.remaining_capacity(), 2048);
    assert_eq!(split_multi.remaining_capacity(), rem_before - 2048);
    mid.put_slice(b"hi");
    assert_eq!(mid.consume(1), b"h");
    assert_eq!(mid.into_view(), b"i");
}

#[test]
fn split_off_all_remaining_from_partially_filled_buffer_allows_growth() {
    let mut buf = BytesBuf::with_capacity(8);
    buf.put_slice(b"a");
    let mut split = buf.split_off_remaining(buf.remaining_capacity());
    assert_eq!(buf.remaining_capacity(), 0);
    assert!(buf.first_unfilled_slice().is_empty());

    buf.put_slice(b"b");
    split.put_slice(b"split-write");
    assert_eq!(buf.into_view(), b"ab");
    assert_eq!(split.into_view(), b"split-write");

    let mut multi = BytesBuf::with_capacity(8);
    multi.put_slice(b"first");
    let first_rem = multi.remaining_capacity();
    multi.reserve(first_rem + 32);
    let mut multi_split = multi.split_off_remaining(multi.remaining_capacity());
    assert_eq!(multi.remaining_capacity(), 0);
    assert!(multi.first_unfilled_slice().is_empty());

    multi.put_slice(b"-second");
    multi_split.put_slice(b"multi-tail");
    assert_eq!(multi.into_view(), b"first-second");
    assert_eq!(multi_split.into_view(), b"multi-tail");
}

#[test]
fn non_equivalent_clone_allocator_always_deallocates_on_same_instance() {
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// An allocator whose `Clone` creates a distinct, non-equivalent instance ID.
    /// Deallocating a pointer with a different instance ID panics, verifying that
    /// `bytesbuf` does not rely on unstable `AllocatorClone` equivalence.
    #[derive(Debug)]
    struct DistinctCloneAllocator {
        id: usize,
        next_id: Arc<AtomicUsize>,
        owners: Arc<Mutex<HashMap<usize, usize>>>,
    }

    impl DistinctCloneAllocator {
        fn new() -> Self {
            Self {
                id: 0,
                next_id: Arc::new(AtomicUsize::new(1)),
                owners: Arc::new(Mutex::new(HashMap::new())),
            }
        }
    }

    impl Clone for DistinctCloneAllocator {
        fn clone(&self) -> Self {
            Self {
                id: self.next_id.fetch_add(1, Ordering::Relaxed),
                next_id: Arc::clone(&self.next_id),
                owners: Arc::clone(&self.owners),
            }
        }
    }

    // SAFETY: Delegates directly to `Global` and records the allocating instance ID so
    // `deallocate` asserts it is invoked on the same logical allocator instance.
    unsafe impl Allocator for DistinctCloneAllocator {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            let block = Global.allocate(layout)?;
            self.owners.lock().unwrap().insert(block.as_ptr().cast::<u8>().addr(), self.id);
            Ok(block)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            let owner = self
                .owners
                .lock()
                .unwrap()
                .remove(&ptr.as_ptr().addr())
                .expect("deallocating unknown pointer");
            assert_eq!(
                owner, self.id,
                "block allocated by instance {owner} was deallocated by distinct clone {}",
                self.id
            );
            // SAFETY: Delegating to `Global` with matching layout.
            unsafe { Global.deallocate(ptr, layout) };
        }
    }

    let root = DistinctCloneAllocator::new();
    let owners = Arc::clone(&root.owners);

    // 1) Inline custom allocator block (<= 64 KiB, align <= 16)
    let mut small = BytesBuf::with_capacity_in(128, root.clone());
    small.put_slice(b"inline-custom");
    let small_view = small.into_view();

    // 2) Out-of-line custom allocator block (> 64 KiB)
    let mut large = BytesBuf::with_capacity_in(70 * 1024, root.clone());
    large.put_byte_repeated(0xAB, 70 * 1024);
    let large_view = large.into_view();

    // 3) Out-of-line aligned DMA custom allocator block (align = 4096)
    let mut aligned = BytesBuf::with_capacity_aligned_in(4096, 4096, root);
    aligned.put_slice(b"aligned-custom");
    let aligned_view = aligned.into_view();

    assert_eq!(small_view, b"inline-custom");
    assert_eq!(large_view.len(), 70 * 1024);
    assert_eq!(aligned_view, b"aligned-custom");

    drop(small_view);
    drop(large_view);
    drop(aligned_view);
    assert!(owners.lock().unwrap().is_empty());
}

#[test]
fn buffer_allocator_exercises_all_allocator_methods_debug_and_default() {
    let default_global = BufferAllocator::default();
    assert!(default_global.is_global());
    assert_eq!(default_global.preferred_block_size(), None);
    assert_eq!(format!("{default_global:?}"), "BufferAllocator::Global");

    let counting = CountingAllocator::new();
    let shared = BufferAllocator::new(counting.clone());
    assert!(!shared.is_global());
    assert!(format!("{shared:?}").starts_with("BufferAllocator::Shared"));

    for alloc in [&default_global, &shared] {
        let small = Layout::from_size_align(16, 8).unwrap();
        let medium = Layout::from_size_align(32, 8).unwrap();
        let large = Layout::from_size_align(64, 8).unwrap();

        // allocate + grow + shrink + deallocate
        let block = alloc.allocate(small).unwrap();
        assert!(block.len() >= 16);
        // SAFETY: `block` has at least 16 writable bytes.
        unsafe { block.as_ptr().cast::<u8>().write_bytes(0xA5, 16) };

        // SAFETY: `block` was allocated by `alloc` with `small` and `medium.size() >= small.size()`.
        let grown = unsafe { alloc.grow(block.cast::<u8>(), small, medium) }.unwrap();
        // SAFETY: Leading 16 bytes were initialized before `grow`.
        assert_eq!(unsafe { std::slice::from_raw_parts(grown.as_ptr().cast::<u8>(), 16) }, [0xA5; 16]);

        // SAFETY: `grown` was allocated by `alloc` with `medium` and `large.size() >= medium.size()`.
        let grown_zero = unsafe { alloc.grow_zeroed(grown.cast::<u8>(), medium, large) }.unwrap();
        // SAFETY: First 16 bytes preserved and bytes 32..64 were zeroed by `grow_zeroed`.
        let grown_bytes = unsafe { std::slice::from_raw_parts(grown_zero.as_ptr().cast::<u8>(), 64) };
        assert_eq!(&grown_bytes[..16], &[0xA5; 16]);
        assert_eq!(&grown_bytes[32..64], &[0u8; 32]);

        // SAFETY: `grown_zero` was allocated by `alloc` with `large` and `small.size() <= large.size()`.
        let shrunk = unsafe { alloc.shrink(grown_zero.cast::<u8>(), large, small) }.unwrap();
        // SAFETY: Leading 16 bytes remain preserved after `shrink`.
        assert_eq!(unsafe { std::slice::from_raw_parts(shrunk.as_ptr().cast::<u8>(), 16) }, [0xA5; 16]);
        // SAFETY: `shrunk` is currently backed by `alloc` with layout `small`.
        unsafe { alloc.deallocate(shrunk.cast::<u8>(), small) };

        // allocate_zeroed + deallocate
        let zeroed = alloc.allocate_zeroed(small).unwrap();
        // SAFETY: `allocate_zeroed` initialized all 16 bytes to zero.
        assert_eq!(unsafe { std::slice::from_raw_parts(zeroed.as_ptr().cast::<u8>(), 16) }, [0u8; 16]);
        // SAFETY: `zeroed` was allocated by `alloc` with layout `small`.
        unsafe { alloc.deallocate(zeroed.cast::<u8>(), small) };
    }

    // Default `Allocator::{allocate_zeroed, grow, grow_zeroed, shrink}` delegate through `allocate`/`deallocate`
    // on `CountingAllocator`, so every allocation must have a matching deallocation.
    assert!(counting.allocs.load(Ordering::Relaxed) >= 2);
    assert_eq!(counting.allocs.load(Ordering::Relaxed), counting.deallocs.load(Ordering::Relaxed));
}

#[test]
fn bytes_buf_default_zero_capacity_allocator_and_swap() {
    let default_buf: BytesBuf = BytesBuf::default();
    assert!(default_buf.is_empty());
    assert_eq!(default_buf.capacity(), 0);
    assert!(default_buf.into_view().is_empty());

    let zero_cap = BytesBuf::with_capacity(0);
    assert_eq!(zero_cap.capacity(), 0);
    assert!(zero_cap.into_view().is_empty());

    let zero_aligned = BytesBuf::with_capacity_aligned(0, 64);
    assert_eq!(zero_aligned.capacity(), 0);

    let nonzero_aligned = BytesBuf::with_capacity_aligned(64, 64);
    assert!(nonzero_aligned.remaining_capacity() >= 64);
    let mut nonzero_aligned = nonzero_aligned;
    assert_eq!(nonzero_aligned.first_unfilled_slice().as_ptr().addr() % 64, 0);

    let first_alloc = CountingAllocator::new();
    let second_alloc = CountingAllocator::new();
    let mut buf = BytesBuf::with_capacity_in(64, first_alloc.clone());
    assert_eq!(buf.allocator().allocs.load(Ordering::Relaxed), 1);
    buf.put_slice(b"before-");

    let (mut swapped, prev_alloc) = buf.swap_allocator(second_alloc.clone());
    assert_eq!(prev_alloc.allocs.load(Ordering::Relaxed), 1);
    assert_eq!(swapped.allocator().allocs.load(Ordering::Relaxed), 0);

    let rem = swapped.remaining_capacity();
    swapped.reserve(rem + 256);
    assert_eq!(second_alloc.allocs.load(Ordering::Relaxed), 1);
    swapped.put_slice(b"after");

    let view = swapped.into_view();
    assert_eq!(view, b"before-after");
    drop(view);
    assert_eq!(first_alloc.deallocs.load(Ordering::Relaxed), 1);
    assert_eq!(second_alloc.deallocs.load(Ordering::Relaxed), 1);
}

#[test]
fn from_raw_owner_mut_and_raw_header_mut_zero_len_release_immediately() {
    struct DropCounter(Arc<AtomicUsize>);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[repr(C)]
    struct ZeroSlot {
        raw: RawBlockHeader,
        released: Arc<AtomicUsize>,
    }

    unsafe fn release_zero(raw: NonNull<RawBlockHeader>) {
        // SAFETY: `raw` is the first `#[repr(C)]` field of `ZeroSlot`.
        let slot = unsafe { &*raw.cast::<ZeroSlot>().as_ptr() };
        slot.released.fetch_add(1, Ordering::Release);
    }

    let dropped = Arc::new(AtomicUsize::new(0));
    // SAFETY: `len == 0` never dereferences `ptr` and drops `owner` immediately.
    let buf = unsafe { BytesBuf::from_raw_owner_mut(DropCounter(Arc::clone(&dropped)), NonNull::dangling(), 0) };
    assert_eq!(dropped.load(Ordering::Relaxed), 1);
    assert_eq!(buf.capacity(), 0);

    let released = Arc::new(AtomicUsize::new(0));
    let slot = Box::new(ZeroSlot {
        raw: RawBlockHeader::new(release_zero),
        released: Arc::clone(&released),
    });
    assert!(format!("{:?}", slot.raw).contains("RawBlockHeader"));

    let hdr_ptr = NonNull::from(&*slot).cast::<RawBlockHeader>();
    // SAFETY: `slot` outlives this call, refcount starts at 1, and `len == 0` invokes `release` immediately.
    let buf = unsafe { BytesBuf::from_raw_header_mut(hdr_ptr, NonNull::dangling(), 0) };
    assert_eq!(released.load(Ordering::Acquire), 1);
    assert_eq!(buf.capacity(), 0);
}

#[test]
fn reserve_variants_cover_noop_and_custom_allocator_paths() {
    let alloc = CountingAllocator::new();

    // Aligned reserve on empty buffers (`span_builders_reversed` is empty).
    let mut empty_global = BytesBuf::new();
    empty_global.reserve_aligned(64, 64);
    assert_eq!(empty_global.first_unfilled_slice().as_ptr().addr() % 64, 0);

    let mut buf = BytesBuf::with_capacity(64);
    let initial_cap = buf.remaining_capacity();

    // No-op paths when existing capacity already satisfies the request.
    buf.reserve(0);
    buf.reserve(initial_cap);
    buf.reserve_contiguous(0);
    buf.reserve_contiguous(16);
    buf.reserve_aligned(0, 64);
    buf.reserve_aligned(16, 16);
    buf.reserve_in(initial_cap, &alloc);
    assert_eq!(alloc.allocs.load(Ordering::Relaxed), 0);

    // Force `reserve_in` to allocate a fresh span from `alloc`.
    buf.reserve_in(initial_cap + 64, &alloc);
    assert_eq!(alloc.allocs.load(Ordering::Relaxed), 1);

    // Force `reserve_contiguous` and `reserve_aligned` to allocate fresh front spans.
    buf.put_byte_repeated(0x11, initial_cap - 2);
    buf.reserve_contiguous(32);
    assert!(buf.first_unfilled_slice().len() >= 32);
    buf.reserve_aligned(256, 256);
    let aligned_slice = buf.first_unfilled_slice();
    assert!(aligned_slice.len() >= 256);
    assert_eq!(aligned_slice.as_ptr().addr() % 256, 0);
    buf.reserve_aligned(128, 256);

    drop(buf);
    assert_eq!(alloc.deallocs.load(Ordering::Relaxed), 1);
}

#[test]
fn put_edge_cases_peek_native_endian_and_io_write() {
    let mut buf = BytesBuf::new();
    buf.put_slice(b"");
    buf.put_slice(b"".as_slice());
    buf.put_byte_repeated(0xFF, 0);
    // SAFETY: Advancing by zero bytes accesses no memory.
    unsafe { buf.advance(0) };
    buf.put_bytes(BytesView::new());
    assert_eq!(buf.capacity(), 0);
    assert!(buf.peek().is_empty());

    // Exact-fill `put_small` freezes the front builder immediately.
    let mut exact = BytesBuf::with_capacity(64);
    let exact_cap = exact.remaining_capacity();
    exact.put_byte_repeated(b'x', exact_cap - 4);
    exact.put_slice(b"1234".as_slice());
    assert_eq!(exact.remaining_capacity(), 0);
    assert_eq!(exact.len(), exact_cap);

    // Peek on a buffer with allocated capacity but zero filled bytes.
    buf.reserve(64);
    assert!(buf.peek().is_empty());

    // Whole-builder split-off on an empty buffer (`remaining == 0` path) plus checked boundaries.
    let mut empty_split = BytesBuf::with_capacity(64);
    let empty_rem = empty_split.remaining_capacity();
    assert!(empty_split.split_off_remaining_checked(empty_rem + 1).is_none());
    assert_eq!(empty_split.split_off_remaining(0).remaining_capacity(), 0);
    let taken = empty_split.split_off_remaining(empty_rem);
    assert_eq!(empty_split.remaining_capacity(), 0);
    assert_eq!(taken.remaining_capacity(), empty_rem);

    // Multi-span `put_slice` where total remaining capacity suffices without auto-growth.
    let first_len = buf.first_unfilled_slice().len();
    buf.put_byte_repeated(b'a', first_len - 4);
    buf.reserve(64);
    let rem_before = buf.remaining_capacity();
    assert_eq!(buf.first_unfilled_slice().len(), 4);
    buf.put_slice(b"0123456789");
    assert_eq!(buf.remaining_capacity(), rem_before - 10);

    // `put_bytes` freezes unfrozen bytes in the active builder first.
    buf.put_slice(b"unfrozen");
    assert_eq!(buf.peek().len(), first_len - 4 + 10 + 8);
    buf.put_bytes(BytesView::from_static(b"-appended-"));

    // `std::io::Write::write` directly.
    assert_eq!(buf.write(b"written").unwrap(), 7);

    // Native-endian numeric round-trip covering all numeric widths.
    let mut nums = BytesBuf::new();
    nums.put_u16_ne(0x1234);
    nums.put_i16_ne(-0x1234);
    nums.put_u32_ne(0x1234_5678);
    nums.put_i32_ne(-0x1234_5678);
    nums.put_u64_ne(0x0123_4567_89AB_CDEF);
    nums.put_i64_ne(-0x0123_4567_89AB_CDEF);
    nums.put_u128_ne(0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210);
    nums.put_i128_ne(-0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210);
    nums.put_f32_ne(1.5_f32);
    nums.put_f64_ne(-2.25_f64);

    let mut view = nums.into_view();
    assert_eq!(view.get_u16_ne(), 0x1234);
    assert_eq!(view.get_i16_ne(), -0x1234);
    assert_eq!(view.get_u32_ne(), 0x1234_5678);
    assert_eq!(view.get_i32_ne(), -0x1234_5678);
    assert_eq!(view.get_u64_ne(), 0x0123_4567_89AB_CDEF);
    assert_eq!(view.get_i64_ne(), -0x0123_4567_89AB_CDEF);
    assert_eq!(view.get_u128_ne(), 0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210);
    assert_eq!(view.get_i128_ne(), -0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210);
    assert_eq!(view.get_f32_ne().to_bits(), 1.5_f32.to_bits());
    assert_eq!(view.get_f64_ne().to_bits(), (-2.25_f64).to_bits());
    assert!(view.is_empty());

    let full = buf.into_view();
    assert!(full.to_vec().ends_with(b"0123456789unfrozen-appended-written"));
}

#[test]
fn consume_across_multiple_and_partial_frozen_spans() {
    let mut buf = BytesBuf::new();
    buf.put_bytes(BytesView::from_static(b"aaaa"));
    buf.put_bytes(BytesView::from_static(b"bbbbbb"));
    buf.put_bytes(BytesView::from_static(b"cccc"));

    assert!(buf.consume_checked(buf.len() + 1).is_none());
    assert!(buf.consume_checked(0).unwrap().is_empty());

    // Consumes span 0 completely and slices 3 bytes from span 1.
    let head = buf.consume(7);
    assert_eq!(head, b"aaaabbb");
    assert_eq!(buf.len(), 7);

    // Consumes remaining 3 bytes of span 1 and all of span 2.
    let tail = buf.consume(7);
    assert_eq!(tail, b"bbbcccc");
    assert!(buf.is_empty());
}

#[test]
fn vectored_write_unbounded_multi_span_zero_cap_and_extend_lifetime() {
    let mut buf = BytesBuf::with_capacity(64);
    let first_cap = buf.remaining_capacity();
    buf.reserve(first_cap + 64);
    let total_cap = buf.remaining_capacity();
    assert!(total_cap > first_cap);

    // Requesting more than remaining capacity returns None.
    assert!(buf.begin_vectored_write_checked(Some(total_cap + 1)).is_none());

    // Zero-capped vectored write yields no slices.
    {
        let mut vw_zero = buf.begin_vectored_write(Some(0));
        assert!(vw_zero.slices_mut().next().is_none());
        // SAFETY: Zero bytes written.
        unsafe { vw_zero.commit(0) };
    }

    // Bounded vectored write spanning two builders plus `extend_lifetime`.
    let target = first_cap + 5;
    let guard = {
        let mut vw = buf.begin_vectored_write(Some(target));
        let guard = vw.extend_lifetime();
        let mut written = 0;
        for slice in vw.slices_mut() {
            for slot in slice.iter_mut() {
                slot.write(0x2A);
                written += 1;
            }
        }
        assert_eq!(written, target);
        // SAFETY: Initialized exactly `target` sequential bytes across exposed slices.
        unsafe { vw.commit(written) };
        guard
    };
    assert_eq!(buf.len(), target);

    // Unbounded vectored write (`max_len = None`) across remaining capacity plus a newly added builder.
    buf.reserve(buf.remaining_capacity() + 64);
    let remaining_before = buf.remaining_capacity();
    {
        let mut vw = buf.begin_vectored_write(None);
        let mut written = 0;
        for slice in vw.slices_mut() {
            for slot in slice.iter_mut() {
                slot.write(0x3B);
                written += 1;
            }
        }
        assert_eq!(written, remaining_before);
        // SAFETY: Initialized all `remaining_before` bytes across every exposed slice.
        unsafe { vw.commit(written) };
    }
    assert_eq!(buf.remaining_capacity(), 0);
    let view = buf.into_view();
    assert_eq!(view.len(), target + remaining_before);
    drop(view);
    drop(guard);
}
