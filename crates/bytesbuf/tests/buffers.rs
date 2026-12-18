// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for `BytesBuf` construction, writing, alignment, custom allocators,
//! intrusive `RawBlockHeader`, `!Sync` raw owners, and `std::io::Write`.

#![cfg(feature = "std")]

use std::alloc::{AllocError, Allocator, Global, Layout};
use std::cell::Cell;
use std::io::Write;
use std::marker::PhantomData;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytesbuf::alloc::DynAllocator;
use bytesbuf::raw::RawBlockHeader;
use bytesbuf::{BytesBuf, BytesView};
use static_assertions::assert_impl_all;

assert_impl_all!(BytesBuf: Send, Sync);
assert_impl_all!(BytesBuf<DynAllocator>: Send, Sync);
assert_impl_all!(DynAllocator: Allocator, Clone, Send, Sync, Default, std::fmt::Debug);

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
fn dyn_allocator_global_and_shared_round_trip() {
    let g = DynAllocator::new(Global);
    assert!(g.is_global());
    let g2 = DynAllocator::new(g);
    assert!(g2.is_global());

    let counting = CountingAllocator::new();
    let d = DynAllocator::new(counting.clone());
    assert!(!d.is_global());
    let d2 = DynAllocator::new(d.clone());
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
    buf.put_slice(b"arena-style");
    let guard = buf.extend_lifetime();
    let view = buf.into_view();
    assert_eq!(view, b"arena-style");
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
    drop(view);
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
    drop(guard);
    assert_eq!(dropped.load(Ordering::Relaxed), 1);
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
    assert_eq!(buf.consume_all(), &[0x42; 8]);

    split.put_slice(b"tail");
    assert_eq!(split.into_view(), b"tail");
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
