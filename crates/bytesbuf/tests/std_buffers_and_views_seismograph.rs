// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Seismograph integration for buffer and view shapes.

use std::sync::{LazyLock, Mutex, MutexGuard};

use bytesbuf::mem::{GlobalPool, Memory};
use bytesbuf::{BytesBuf, BytesView};
use new_zealand::nz;

static MEMORY: LazyLock<GlobalPool> = LazyLock::new(GlobalPool::new);
static RECORDER: Mutex<()> = Mutex::new(());

/// Serializes recorder configuration and restores it before another test can access it.
struct RecorderGuard {
    _guard: MutexGuard<'static, ()>,
}

impl RecorderGuard {
    fn new() -> Self {
        // A prior assertion may panic while another guard owns this lock; the
        // recorder is restored by this guard before the lock can be released.
        let guard = RECORDER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Self { _guard: guard }
    }
}

impl Drop for RecorderGuard {
    fn drop(&mut self) {
        // The mutex remains held until this field is dropped after this method.
        seismograph::recorder(seismograph::recorder::Configuration::default());
    }
}

mod std_alloc_block {
    // Copyright (c) Microsoft Corporation.
    // Licensed under the MIT License.

    use std::alloc::{Layout, alloc, dealloc};
    use std::mem::MaybeUninit;
    use std::num::NonZero;
    use std::ptr::NonNull;
    use std::sync::atomic::{self, AtomicUsize};

    use bytesbuf::mem::{Block, BlockRef, BlockRefDynamic, BlockRefVTable, BlockSize};

    /// Allocates a new memory block of the given length from the Rust global allocator.
    #[must_use]
    pub(crate) fn allocate(len: NonZero<BlockSize>) -> Block {
        // This will become the inner state behind the BlockRef instances.
        let block_ptr = new_block(len);

        // SAFETY: Yeah, there is a StdAllocBlock behind the pointer because we just created it.
        // We only ever created shared references to it - the data in this structure is immutable.
        let block = unsafe { block_ptr.as_ref() };

        // SAFETY: block_ptr must remain valid for reads and writes until drop()
        // is called via the dynamic fns. Yep, it does - the dynamic impl type takes ownership.
        let block_ref = unsafe { BlockRef::new(block_ptr, &BLOCK_REF_FNS) };

        // SAFETY: We promise that this block is exclusively owned, we do not share it to anyone.
        unsafe { Block::new(block.ptr, block.len, block_ref) }
    }

    /// A memory block that simply represents an allocation made via the Rust global allocator.
    ///
    /// This can be used both to control test conditions in tests of this package and also as
    /// the building block in memory providers that rely on the Rust global allocator.
    #[derive(Debug)]
    struct StdAllocBlock {
        ptr: NonNull<MaybeUninit<u8>>,
        len: NonZero<BlockSize>,
        ref_count: AtomicUsize,
    }

    // SAFETY: We must guarantee thread-safety. We do.
    unsafe impl BlockRefDynamic for StdAllocBlock {
        type State = Self;

        fn clone(state_ptr: NonNull<Self::State>) -> NonNull<Self::State> {
            // SAFETY: The state pointer is always valid for reads.
            // We only ever created shared references to it - the data in this structure is immutable.
            let state = unsafe { state_ptr.as_ref() };

            // Relaxed because incrementing reference count is independent of any other state.
            state.ref_count.fetch_add(1, atomic::Ordering::Relaxed);

            // We reuse the state for all clones.
            state_ptr
        }

        fn drop(state_ptr: NonNull<Self::State>) {
            // SAFETY: The state pointer is always valid for reads.
            // We only ever created shared references to it - the data in this structure is immutable.
            let state = unsafe { state_ptr.as_ref() };

            // Release because we are releasing the synchronization block of the state.
            if state.ref_count.fetch_sub(1, atomic::Ordering::Release) != 1 {
                return;
            }

            // This was the last reference, so we can deallocate the block.

            // Ensure that we have observed all writes into the block from other threads.
            // On x86 this does nothing but on weaker memory models writes could be delayed.
            atomic::fence(atomic::Ordering::Acquire);

            // First we deallocate the block's capacity.
            // SAFETY: Layout must match between allocation and deallocation. It does.
            unsafe { dealloc(state.ptr.as_ptr().cast(), byte_array_layout(state.len)) };

            // Then we deallocate the block object itself.
            // SAFETY: Layout must match between allocation and deallocation. It does.
            unsafe {
                dealloc(state_ptr.as_ptr().cast(), BLOCK_LAYOUT);
            }
        }
    }

    const BLOCK_REF_FNS: BlockRefVTable<StdAllocBlock> = BlockRefVTable::from_trait();

    fn byte_array_layout(len: NonZero<BlockSize>) -> Layout {
        Layout::array::<u8>(len.get() as usize).expect("the layout of a byte array can always be determined")
    }

    // SAFETY: We are asking for the layout of a valid Rust type and passing its natural size
    // and alignment - nothing can go wrong.
    const BLOCK_LAYOUT: Layout = unsafe { Layout::from_size_align_unchecked(size_of::<StdAllocBlock>(), align_of::<StdAllocBlock>()) };

    fn new_block(len: NonZero<BlockSize>) -> NonNull<StdAllocBlock> {
        // TODO: Can we merge these two allocations to optimize this more?

        // SAFETY: Layout must be non-zero and otherwise sane.
        // It is - we use NonZero for len to ensure non-zero size.
        let capacity_ptr = NonNull::new(unsafe { alloc(byte_array_layout(len)) })
            .expect("we do not intend to handle failed allocations - they are fatal")
            .cast::<MaybeUninit<u8>>();

        // SAFETY: Layout must be non-zero and otherwise sane.
        // It is - we know that Block is a normal type and we have a normal layout for it.
        let block_ptr = NonNull::new(unsafe { alloc(BLOCK_LAYOUT) })
            .expect("we do not intend to handle failed allocations - they are fatal")
            .cast::<StdAllocBlock>();

        let block = StdAllocBlock {
            ptr: capacity_ptr,
            len,
            ref_count: AtomicUsize::new(1),
        };

        // SAFETY: We just allocated that memory with a proper layout, so it is both valid
        // for writes and properly aligned.
        unsafe { block_ptr.write(block) };

        block_ptr
    }
}

use std::num::NonZero;

use bytesbuf::mem::BlockSize;
use std_alloc_block::allocate;

/// Controls block sizes without enabling the library's `std` feature.
///
/// `new` reserves exactly the requested total capacity, with each block limited to `BlockSize::MAX`.
/// `with_block_size` reserves whole fixed-size blocks until their capacity meets or exceeds the request.
#[derive(Debug, Default)]
pub(crate) struct TestMemory {
    block_size: Option<NonZero<BlockSize>>,
}

impl TestMemory {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) const fn with_block_size(block_size: NonZero<BlockSize>) -> Self {
        Self {
            block_size: Some(block_size),
        }
    }

    /// Keeps the final fixed-size block whole so tests can control segment boundaries.
    pub(crate) fn reserve(&self, min_bytes: usize) -> BytesBuf {
        let mut remaining = min_bytes;
        let blocks = std::iter::from_fn(|| {
            NonZero::new(remaining)?;
            let len = self
                .block_size
                .map_or_else(|| remaining.min(BlockSize::MAX as usize), |size| size.get() as usize);
            remaining = remaining.saturating_sub(len);
            Some(allocate(
                NonZero::new(BlockSize::try_from(len).expect("generated block length fits BlockSize"))
                    .expect("reservation blocks are nonzero"),
            ))
        });
        BytesBuf::from_blocks(blocks)
    }
}

impl Memory for TestMemory {
    fn reserve(&self, min_bytes: usize) -> BytesBuf {
        self.reserve(min_bytes)
    }
}

#[test]
fn seismograph_identity_follows_consumed_data() {
    use seismograph_io::Buffer;

    let memory = &*MEMORY;
    let mut buffer = memory.reserve(16);
    buffer.put_slice(*b"abcd");
    let original_id = buffer.recording_state().id();

    let view = buffer.consume(2);
    let cloned = view.clone();

    assert_eq!(view.recording_state().id(), original_id);
    assert_ne!(buffer.recording_state().id(), original_id);
    assert_ne!(cloned.recording_state().id(), original_id);
    assert_ne!(view.range(..1).recording_state().id(), original_id);
}

#[test]
fn seismograph_recording_state_reports_exact_buffer_shape() {
    use seismograph_io::Buffer;

    let memory = TestMemory::with_block_size(nz!(4));
    let mut buffer = memory.reserve(8);
    buffer.put_slice(*b"abcdef");

    let state = buffer.recording_state();
    assert_eq!((state.len(), state.span_count()), (6, 2));

    let empty = BytesBuf::new();
    let state = empty.recording_state();
    assert_eq!((state.len(), state.span_count()), (0, 0));
}

#[test]
fn seismograph_io_recording_is_gated_and_captures_buffer_state_delta() {
    use seismograph::recorder::event::EventKind;
    use seismograph::recorder::{Configuration, EventBufferCapacity, Policy};
    use seismograph::snapshot::{EventBufferDisposition, SnapshotOptions};
    use seismograph_io::{Buffer, IoOutcome, IoResourceKind, Operation, Resource};

    let _recorder = RecorderGuard::new();
    let release = SnapshotOptions::default().event_buffers(EventBufferDisposition::Release);
    let memory = TestMemory::with_block_size(nz!(4));
    let mut buffer = memory.reserve(8);
    buffer.put_slice(*b"abcdef");
    let resource = Resource::new(IoResourceKind::Other);

    seismograph::recorder(Configuration::default());
    seismograph::snapshot(release).unwrap();
    let disabled = Operation::write_started(&resource, 2, || buffer.recording_state());
    assert!(!disabled.was_recorded());
    disabled.finish(0, IoOutcome::Canceled, || buffer.recording_state());
    let snapshot = seismograph::snapshot(release).unwrap();
    let disabled_events = seismograph::snapshot::decode(snapshot.as_bytes()).unwrap().events;
    assert_eq!(
        (
            disabled_events.total_events,
            disabled_events.lost_events,
            disabled_events.threads.len(),
            disabled_events.events.len(),
        ),
        (0, 0, 0, 0)
    );

    seismograph::recorder(
        Configuration::default()
            .io(Policy::enabled())
            .event_capacity_per_thread(EventBufferCapacity::new(64)),
    );
    let initial_state = buffer.recording_state();
    let operation = Operation::write_started(&resource, 2, || buffer.recording_state());
    buffer.put_slice(*b"gh");
    operation.finish(2, IoOutcome::Success, || buffer.recording_state());

    let snapshot = seismograph::snapshot(release).unwrap();
    let events = seismograph::snapshot::decode(snapshot.as_bytes()).unwrap().events;
    let io = events
        .events
        .iter()
        .map(|event| (event.kind, event.io().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        (
            events.total_events,
            events.lost_events,
            events.threads.len(),
            io.iter()
                .map(|(kind, event)| (*kind, event.buffer_id, event.buffer_len, event.buffer_span_count))
                .collect::<Vec<_>>(),
        ),
        (
            2,
            0,
            1,
            vec![
                (
                    EventKind::IoWriteStarted,
                    initial_state.id(),
                    initial_state.len(),
                    initial_state.span_count(),
                ),
                (EventKind::IoWriteFinished, initial_state.id(), 8, 2),
            ],
        )
    );
}

#[test]
fn append_preserves_identity_when_only_one_view_has_data() {
    use seismograph_io::Buffer;

    let memory = TestMemory::new();
    let mut populated = BytesView::copied_from_slice(b"Hello", &memory);
    let populated_id = populated.recording_state().id();
    populated.append(BytesView::new());

    let mut empty = BytesView::new();
    let transferred = BytesView::copied_from_slice(b"world", &memory);
    let transferred_id = transferred.recording_state().id();
    empty.append(transferred);

    assert_eq!(
        (populated.recording_state().id(), empty.recording_state().id()),
        (populated_id, transferred_id)
    );
}
