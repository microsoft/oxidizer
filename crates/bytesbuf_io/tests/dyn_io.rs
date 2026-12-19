// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for `dyn Read`, `dyn Write`, `dyn ReadWrite`, and zero-alloc
//! steady-state `DynReader` / `DynWriter` / `DynStream`.

#![cfg(feature = "test-util")]

use std::alloc::{AllocError, Allocator, Global, Layout};
use std::collections::VecDeque;
use std::convert::Infallible;
use std::error::Error as StdError;
use std::io::Error as StdIoError;
use std::marker::PhantomPinned;
use std::mem;
use std::pin::{Pin, pin};
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::dynamic::{DynRead, DynReadWrite, DynReader, DynStream, DynWrite, DynWriter};
use bytesbuf_io::ext::ReadExt;
use bytesbuf_io::testing::{FakeRead, FakeWrite, Null, Pending};
use bytesbuf_io::{Error, Read, Write};

// Wrapping `std::alloc::System` in a custom `#[global_allocator]` triggers a known
// Windows Miri Stacked Borrows false positive in `std::sys::alloc::windows::dealloc`
// for over-aligned allocations inside libtest. Keep native global-allocator tracking
// out of Miri while still executing all behavioral and unsafe-storage tests under Miri.
#[cfg(not(miri))]
mod alloc_counter {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    struct CountingAllocator;

    thread_local! {
        static THREAD_ALLOCS: Cell<usize> = const { Cell::new(0) };
        static THREAD_ALLOC_BYTES: Cell<usize> = const { Cell::new(0) };
        static THREAD_DEALLOCS: Cell<usize> = const { Cell::new(0) };
    }

    #[global_allocator]
    static ALLOCATOR: CountingAllocator = CountingAllocator;

    // SAFETY: Delegates directly to `System` and only updates a const-initialized
    // thread-local counter without allocating.
    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = THREAD_ALLOCS.try_with(|c| c.set(c.get().saturating_add(1)));
            let _ = THREAD_ALLOC_BYTES.try_with(|c| c.set(c.get().saturating_add(layout.size())));
            // SAFETY: Forwarding valid allocation request to `System`.
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            let _ = THREAD_DEALLOCS.try_with(|c| c.set(c.get().saturating_add(1)));
            // SAFETY: Forwarding valid deallocation request to `System`.
            unsafe { System.dealloc(ptr, layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            let _ = THREAD_ALLOCS.try_with(|c| c.set(c.get().saturating_add(1)));
            let _ = THREAD_ALLOC_BYTES.try_with(|c| c.set(c.get().saturating_add(layout.size())));
            // SAFETY: Forwarding valid zeroed allocation request to `System`.
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let _ = THREAD_ALLOCS.try_with(|c| c.set(c.get().saturating_add(1)));
            let _ = THREAD_ALLOC_BYTES.try_with(|c| c.set(c.get().saturating_add(new_size)));
            // SAFETY: Forwarding valid reallocation request to `System`.
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }

    pub(super) fn count_allocs<R>(f: impl FnOnce() -> R) -> (R, usize) {
        let before = THREAD_ALLOCS.with(Cell::get);
        let result = f();
        let after = THREAD_ALLOCS.with(Cell::get);
        (result, after - before)
    }

    pub(super) fn count_allocs_deallocs<R>(f: impl FnOnce() -> R) -> (R, usize, usize) {
        let a0 = THREAD_ALLOCS.with(Cell::get);
        let d0 = THREAD_DEALLOCS.with(Cell::get);
        let result = f();
        let a1 = THREAD_ALLOCS.with(Cell::get);
        let d1 = THREAD_DEALLOCS.with(Cell::get);
        (result, a1 - a0, d1 - d0)
    }

    pub(super) fn count_alloc_bytes<R>(f: impl FnOnce() -> R) -> (R, usize) {
        let b0 = THREAD_ALLOC_BYTES.with(Cell::get);
        let result = f();
        let b1 = THREAD_ALLOC_BYTES.with(Cell::get);
        (result, b1 - b0)
    }
}

#[cfg(miri)]
mod alloc_counter {
    pub(super) fn count_allocs<R>(f: impl FnOnce() -> R) -> (R, usize) {
        (f(), 0)
    }

    pub(super) fn count_allocs_deallocs<R>(f: impl FnOnce() -> R) -> (R, usize, usize) {
        (f(), 0, 0)
    }

    pub(super) fn count_alloc_bytes<R>(f: impl FnOnce() -> R) -> (R, usize) {
        (f(), 0)
    }
}

/// Polls a future to completion using a no-op waker and zero executor allocations.
fn block_on_noop<F: Future>(fut: F) -> F::Output {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut fut = pin!(fut);
    loop {
        if let Poll::Ready(out) = fut.as_mut().poll(&mut cx) {
            return out;
        }
    }
}

/// Yields `Poll::Pending` once, then resolves to `Poll::Ready(())`.
#[derive(Default)]
struct YieldOnce {
    yielded: bool,
}

impl Future for YieldOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        if self.yielded {
            Poll::Ready(())
        } else {
            self.yielded = true;
            Poll::Pending
        }
    }
}

struct DropCounter(Arc<AtomicUsize>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// Simple in-memory bidirectional loopback pipe implementing `Read + Write`.
#[derive(Debug, Default)]
struct EchoStream {
    queue: VecDeque<BytesView>,
}

impl Read for EchoStream {
    type Error = Infallible;

    async fn read(&mut self) -> Result<BytesBuf, Infallible> {
        let (_, buf) = self.read_into(BytesBuf::new()).await?;
        Ok(buf)
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Infallible> {
        self.read_at_most_into(usize::MAX, into).await
    }

    fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Infallible>> {
        let Some(mut front) = self.queue.pop_front() else {
            return std::future::ready(Ok((0, into)));
        };
        let take = len.min(front.len());
        let chunk = front.range(0..take);
        front.advance(take);
        if !front.is_empty() {
            self.queue.push_front(front);
        }
        into.put_bytes(chunk);
        std::future::ready(Ok((take, into)))
    }
}

impl Write for EchoStream {
    type Error = Infallible;

    fn write(&mut self, data: BytesView) -> impl Future<Output = Result<(), Infallible>> {
        if !data.is_empty() {
            self.queue.push_back(data);
        }
        std::future::ready(Ok(()))
    }
}

/// Wrapper stream simulating a runtime-selected layer (e.g. TLS or framing) over `EchoStream`.
#[derive(Debug, Default)]
struct XorStream {
    inner: EchoStream,
    key: u8,
}

impl Read for XorStream {
    type Error = Infallible;

    async fn read(&mut self) -> Result<BytesBuf, Infallible> {
        let (_, buf) = self.read_into(BytesBuf::new()).await?;
        Ok(buf)
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Infallible> {
        self.read_at_most_into(usize::MAX, into).await
    }

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Infallible> {
        let (n, mut raw) = self.inner.read_at_most_into(len, BytesBuf::new()).await?;
        let view = raw.consume_all();
        for slice in view.slices() {
            for &b in slice {
                into.put_byte(b ^ self.key);
            }
        }
        Ok((n, into))
    }
}

impl Write for XorStream {
    type Error = Infallible;

    async fn write(&mut self, data: BytesView) -> Result<(), Infallible> {
        let mut encoded = BytesBuf::with_capacity(data.len());
        for slice in data.slices() {
            for &b in slice {
                encoded.put_byte(b ^ self.key);
            }
        }
        self.inner.write(encoded.into_view()).await
    }
}

#[derive(Clone, Debug)]
struct TrackingAlloc {
    allocs: Arc<AtomicUsize>,
}

// SAFETY: Delegates directly to `Global`.
unsafe impl Allocator for TrackingAlloc {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.allocs.fetch_add(1, Ordering::Relaxed);
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: Forwarding to `Global`.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

#[expect(clippy::unwrap_used, reason = "test helper")]
async fn round_trip_generic(stream: &mut (impl Read + Write)) -> BytesView {
    stream.write(BytesView::from_static(b"hello dyn rw")).await.unwrap();
    stream.read_exactly(12).await.unwrap()
}

#[test]
fn heterogeneous_boxed_dyn_read_write_and_trait_upcasting() {
    futures::executor::block_on(async {
        let mut streams: Vec<Box<dyn DynReadWrite>> = vec![
            Box::new(EchoStream::default()),
            Box::new(XorStream {
                inner: EchoStream::default(),
                key: 0x5A,
            }),
        ];

        for stream in &mut streams {
            // Works directly through generic `impl Read + Write`!
            let got = round_trip_generic(stream).await;
            assert_eq!(got, b"hello dyn rw");

            // Trait upcasting: `&mut dyn DynReadWrite` coerces to `&mut dyn DynWrite` and `&mut dyn DynRead`.
            let w: &mut dyn DynWrite = &mut **stream;
            w.write(BytesView::from_static(b"upcast")).await.unwrap();

            let r: &mut dyn DynRead = &mut **stream;
            let back = r.read_exactly(6).await.unwrap();
            assert_eq!(back, b"upcast");
        }
    });
}

#[test]
fn heterogeneous_zero_alloc_dyn_stream_and_custom_allocator_round_trip() {
    futures::executor::block_on(async {
        let mut streams: Vec<DynStream> = vec![
            DynStream::new(EchoStream::default()),
            DynStream::new(XorStream {
                inner: EchoStream::default(),
                key: 0x3C,
            }),
        ];

        let alloc = TrackingAlloc {
            allocs: Arc::new(AtomicUsize::new(0)),
        };

        for stream in &mut streams {
            let got = round_trip_generic(stream).await;
            assert_eq!(got, b"hello dyn rw");

            // Pass a custom-allocator `BytesBuf<TrackingAlloc>` through `DynStream`!
            stream.write(BytesView::from_static(b"custom-alloc")).await.unwrap();
            let buf = BytesBuf::with_capacity_in(64, alloc.clone());
            let (n, returned) = stream.read_at_most_into(12, buf).await.unwrap();
            assert_eq!(n, 12);
            // `returned` kept its `TrackingAlloc` type and pre-allocated block.
            assert_eq!(returned.into_view(), b"custom-alloc");
        }

        assert!(alloc.allocs.load(Ordering::Relaxed) >= 2);
    });
}

#[test]
fn dyn_reader_and_dyn_writer_split_halves() {
    futures::executor::block_on(async {
        let mut reader = DynReader::new(FakeRead::new(BytesView::from_static(b"split-half-data")));
        let mut writer = DynWriter::new(FakeWrite::new());

        let data = reader.read_exactly(15).await.unwrap();
        writer.write(data).await.unwrap();

        let mut null_stream = DynStream::new(Null::new());
        null_stream.write(BytesView::from_static(b"discard")).await.unwrap();
        let buf = null_stream.read().await.unwrap();
        assert!(buf.is_empty());
    });
}

#[test]
fn dyn_stream_cancellation_and_reuse_after_drop() {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);

    let mut pending = DynStream::new(Pending::new());
    {
        let mut fut = pending.read();
        // SAFETY: `fut` is stack-pinned for this block and dropped before reuse.
        let pinned = unsafe { Pin::new_unchecked(&mut fut) };
        assert!(matches!(pinned.poll(&mut cx), Poll::Pending));
    }
    // Reusing the same `DynStream` slot after cancellation must work cleanly (Miri-checked!).
    {
        let mut fut = pending.write(BytesView::from_static(b"cancelled-write"));
        // SAFETY: `fut` is stack-pinned for this block.
        let pinned = unsafe { Pin::new_unchecked(&mut fut) };
        assert!(matches!(pinned.poll(&mut cx), Poll::Pending));
    }
}

#[test]
fn non_debug_type_implements_read_write_and_dyn_handles() {
    struct OpaqueStream(EchoStream);

    impl Read for OpaqueStream {
        type Error = Infallible;

        async fn read(&mut self) -> Result<BytesBuf, Infallible> {
            self.0.read().await
        }

        async fn read_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Infallible> {
            self.0.read_into(into).await
        }

        async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            len: usize,
            into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Infallible> {
            self.0.read_at_most_into(len, into).await
        }
    }

    impl Write for OpaqueStream {
        type Error = Infallible;

        async fn write(&mut self, data: BytesView) -> Result<(), Infallible> {
            self.0.write(data).await
        }
    }

    futures::executor::block_on(async {
        let mut boxed: Box<dyn DynReadWrite> = Box::new(OpaqueStream(EchoStream::default()));
        assert_eq!(round_trip_generic(&mut boxed).await, b"hello dyn rw");

        let mut handle = DynStream::new(OpaqueStream(EchoStream::default()));
        assert_eq!(round_trip_generic(&mut handle).await, b"hello dyn rw");
        assert!(format!("{handle:?}").contains("DynStream"));
    });
}

/// Stream with inline-sized (`<= 128 B`, `align <= 16`) self-referential futures
/// and zero internal heap allocations.
struct InlineStream {
    reads: usize,
    writes: usize,
    drops: Arc<AtomicUsize>,
}

impl InlineStream {
    fn new(drops: Arc<AtomicUsize>) -> Self {
        Self {
            reads: 0,
            writes: 0,
            drops,
        }
    }
}

impl Read for InlineStream {
    type Error = Infallible;

    async fn read(&mut self) -> Result<BytesBuf, Infallible> {
        let _guard = DropCounter(Arc::clone(&self.drops));
        // Hold a borrow of a local buffer across `.await` to exercise pinning
        // of self-referential state machines inside inline storage.
        let local = [0xA5_u8; 16];
        let borrowed: &[u8] = &local;
        YieldOnce::default().await;
        assert_eq!(borrowed[0], 0xA5);
        assert_eq!(borrowed[15], 0xA5);
        self.reads += 1;
        Ok(BytesBuf::new())
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Infallible> {
        self.read_at_most_into(usize::MAX, into).await
    }

    fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        _len: usize,
        into: BytesBuf<A>,
    ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Infallible>> {
        std::future::ready(Ok((0, into)))
    }
}

impl Write for InlineStream {
    type Error = Infallible;

    fn write(&mut self, data: BytesView) -> impl Future<Output = Result<(), Infallible>> {
        let len = data.len();
        async move {
            let _guard = DropCounter(Arc::clone(&self.drops));
            YieldOnce::default().await;
            self.writes += len;
            Ok(())
        }
    }
}

/// Stream whose `read` future exceeds 128 bytes (forcing a heap spill) while its
/// `write` future stays inline-sized, exercising mixed inline/heap slot transitions.
struct OversizedReadStream {
    reads: usize,
    writes: usize,
    drops: Arc<AtomicUsize>,
}

impl OversizedReadStream {
    fn new(drops: Arc<AtomicUsize>) -> Self {
        Self {
            reads: 0,
            writes: 0,
            drops,
        }
    }
}

impl Read for OversizedReadStream {
    type Error = Infallible;

    async fn read(&mut self) -> Result<BytesBuf, Infallible> {
        let _guard = DropCounter(Arc::clone(&self.drops));
        // 256-byte local state held across `.await` forces the future well above
        // the 128-byte inline capacity and also creates a self-reference.
        let payload = [0x5A_u8; 256];
        let borrowed: &[u8] = &payload;
        YieldOnce::default().await;
        assert_eq!(borrowed[0], 0x5A);
        assert_eq!(borrowed[255], 0x5A);
        self.reads += 1;
        Ok(BytesBuf::new())
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Infallible> {
        self.read_at_most_into(usize::MAX, into).await
    }

    fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        _len: usize,
        into: BytesBuf<A>,
    ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Infallible>> {
        std::future::ready(Ok((0, into)))
    }
}

impl Write for OversizedReadStream {
    type Error = Infallible;

    fn write(&mut self, data: BytesView) -> impl Future<Output = Result<(), Infallible>> {
        let len = data.len();
        async move {
            YieldOnce::default().await;
            self.writes += len;
            Ok(())
        }
    }
}

/// Stream whose `read` future fits within 128 bytes in size but requires 32-byte
/// alignment (`> 16`), so it must spill to a suitably aligned heap allocation.
#[repr(align(32))]
struct Align32([u8; 32]);

struct OverAlignedReadStream;

impl Read for OverAlignedReadStream {
    type Error = Infallible;

    async fn read(&mut self) -> Result<BytesBuf, Infallible> {
        let aligned = Align32([0x33; 32]);
        YieldOnce::default().await;
        assert_eq!((&raw const aligned).addr() % 32, 0);
        assert_eq!(aligned.0[31], 0x33);
        Ok(BytesBuf::new())
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Infallible> {
        self.read_at_most_into(usize::MAX, into).await
    }

    fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        _len: usize,
        into: BytesBuf<A>,
    ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Infallible>> {
        std::future::ready(Ok((0, into)))
    }
}

#[test]
fn inline_small_futures_perform_zero_allocations_and_handle_cancellation() {
    fn assert_send<T: Send>() {}
    assert_send::<DynReader>();
    assert_send::<DynWriter>();
    assert_send::<DynStream>();

    let drops = Arc::new(AtomicUsize::new(0));
    let mut stream = DynStream::new(InlineStream::new(Arc::clone(&drops)));

    // Warm one-time thread-local `nm` metrics in `BytesView::from_static` outside measurement.
    let _ = BytesView::from_static(b"warm");

    // Very first call after construction uses inline storage: zero heap allocations.
    let (buf, first_read_allocs) = alloc_counter::count_allocs(|| block_on_noop(stream.read()).unwrap());
    assert!(buf.is_empty());
    #[cfg(not(miri))]
    assert_eq!(first_read_allocs, 0);
    #[cfg(miri)]
    let _ = first_read_allocs;
    assert_eq!(drops.load(Ordering::Relaxed), 1);

    // Steady-state reads and writes reuse inline storage with zero allocations.
    let ((), steady_allocs) = alloc_counter::count_allocs(|| {
        for _ in 0..8 {
            let b = block_on_noop(stream.read()).unwrap();
            assert!(b.is_empty());
            block_on_noop(stream.write(BytesView::from_static(b"inline"))).unwrap();
        }
    });
    #[cfg(not(miri))]
    assert_eq!(steady_allocs, 0);
    #[cfg(miri)]
    let _ = steady_allocs;
    assert_eq!(drops.load(Ordering::Relaxed), 1 + 16);

    // Cancel an in-flight inline future mid-poll, drop it, and reuse inline storage cleanly.
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let ((), cancel_allocs) = alloc_counter::count_allocs(|| {
        {
            let mut fut = pin!(stream.read());
            assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));
        }
        let b = block_on_noop(stream.read()).unwrap();
        assert!(b.is_empty());
    });
    #[cfg(not(miri))]
    assert_eq!(cancel_allocs, 0);
    #[cfg(miri)]
    let _ = cancel_allocs;
    assert_eq!(drops.load(Ordering::Relaxed), 1 + 16 + 2);
}

#[test]
fn oversized_and_overaligned_futures_spill_to_reused_heap_slot_and_handle_cancellation() {
    let drops = Arc::new(AtomicUsize::new(0));
    let mut stream = DynStream::new(OversizedReadStream::new(Arc::clone(&drops)));

    // Warm one-time thread-local `nm` metrics in `BytesView::from_static` outside measurement.
    let _ = BytesView::from_static(b"warm");

    // Inline write works with zero allocations before any oversized call.
    let ((), inline_write_allocs) = alloc_counter::count_allocs(|| {
        block_on_noop(stream.write(BytesView::from_static(b"small"))).unwrap();
    });
    #[cfg(not(miri))]
    assert_eq!(inline_write_allocs, 0);
    #[cfg(miri)]
    let _ = inline_write_allocs;

    // First oversized read (> 128 B) allocates the overflow heap slot once.
    let (buf, first_oversized_allocs) = alloc_counter::count_allocs(|| block_on_noop(stream.read()).unwrap());
    assert!(buf.is_empty());
    #[cfg(not(miri))]
    assert_eq!(first_oversized_allocs, 1);
    #[cfg(miri)]
    let _ = first_oversized_allocs;
    assert_eq!(drops.load(Ordering::Relaxed), 1);

    // Subsequent oversized reads and interleaved inline writes allocate zero times.
    let ((), steady_allocs) = alloc_counter::count_allocs(|| {
        for _ in 0..4 {
            let b = block_on_noop(stream.read()).unwrap();
            assert!(b.is_empty());
            block_on_noop(stream.write(BytesView::from_static(b"small"))).unwrap();
        }
    });
    #[cfg(not(miri))]
    assert_eq!(steady_allocs, 0);
    #[cfg(miri)]
    let _ = steady_allocs;
    assert_eq!(drops.load(Ordering::Relaxed), 5);

    // Cancel an in-flight oversized future and reuse the same heap slot cleanly.
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let ((), cancel_allocs) = alloc_counter::count_allocs(|| {
        {
            let mut fut = pin!(stream.read());
            assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));
        }
        let b = block_on_noop(stream.read()).unwrap();
        assert!(b.is_empty());
    });
    #[cfg(not(miri))]
    assert_eq!(cancel_allocs, 0);
    #[cfg(miri)]
    let _ = cancel_allocs;
    assert_eq!(drops.load(Ordering::Relaxed), 7);

    // Over-aligned future (align 32 > 16, size <= 128) spills to heap and reuses it.
    let mut over_aligned = DynReader::new(OverAlignedReadStream);
    let (buf, first_align_allocs) = alloc_counter::count_allocs(|| block_on_noop(over_aligned.read()).unwrap());
    assert!(buf.is_empty());
    #[cfg(not(miri))]
    assert_eq!(first_align_allocs, 1);
    #[cfg(miri)]
    let _ = first_align_allocs;

    let (buf, second_align_allocs) = alloc_counter::count_allocs(|| block_on_noop(over_aligned.read()).unwrap());
    assert!(buf.is_empty());
    #[cfg(not(miri))]
    assert_eq!(second_align_allocs, 0);
    #[cfg(miri)]
    let _ = second_align_allocs;
}

const CANARY_VALUE: u64 = 0xDEAD_BEEF_CAFE_BABE;

struct PinnedCanaryFuture {
    canary: u64,
    published: Arc<AtomicPtr<u64>>,
    drops: Arc<AtomicUsize>,
    yielded: bool,
    _pin: PhantomPinned,
}

impl Future for PinnedCanaryFuture {
    type Output = Result<BytesBuf, Infallible>;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        // SAFETY: `self` is never moved out; we only toggle `yielded` and publish
        // a pointer to the pinned `canary` field (relying on Rust's Pin drop guarantee).
        let this = unsafe { self.get_unchecked_mut() };
        if this.yielded {
            Poll::Ready(Ok(BytesBuf::new()))
        } else {
            this.yielded = true;
            let _ = this.published.compare_exchange(
                ptr::null_mut(),
                (&raw const this.canary).cast_mut(),
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            Poll::Pending
        }
    }
}

impl Drop for PinnedCanaryFuture {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::Relaxed);
    }
}

struct CanaryReader {
    published: Arc<AtomicPtr<u64>>,
    drops: Arc<AtomicUsize>,
}

impl Read for CanaryReader {
    type Error = Infallible;

    fn read(&mut self) -> impl Future<Output = Result<BytesBuf, Infallible>> {
        PinnedCanaryFuture {
            canary: CANARY_VALUE,
            published: Arc::clone(&self.published),
            drops: Arc::clone(&self.drops),
            yielded: false,
            _pin: PhantomPinned,
        }
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Infallible> {
        self.read_at_most_into(usize::MAX, into).await
    }

    fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        _len: usize,
        into: BytesBuf<A>,
    ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Infallible>> {
        std::future::ready(Ok((0, into)))
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "intentionally leaks memory via mem::forget, which trips Miri's default leak detector"
)]
fn mem_forget_poisons_inline_storage_and_leaks_heap_slot_safely() {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);

    // Case 1: forgetting an inline-resident future permanently poisons inline storage
    // so subsequent inline-sized futures spill to the heap instead of overwriting it,
    // and dropping the handle keeps the forgotten pinned memory live and readable.
    {
        let published = Arc::new(AtomicPtr::new(ptr::null_mut()));
        let drops = Arc::new(AtomicUsize::new(0));
        let mut reader = DynReader::new(CanaryReader {
            published: Arc::clone(&published),
            drops: Arc::clone(&drops),
        });

        let (_, warm_allocs) = alloc_counter::count_allocs(|| block_on_noop(reader.read()).unwrap());
        #[cfg(not(miri))]
        assert_eq!(warm_allocs, 0);
        #[cfg(miri)]
        let _ = warm_allocs;
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        // Reset pointer after the completed future dropped cleanly.
        published.store(ptr::null_mut(), Ordering::Release);

        // Poll once so the inline future is live & pinned, then forget it without dropping.
        let mut forgotten = Box::pin(reader.read());
        assert!(matches!(forgotten.as_mut().poll(&mut cx), Poll::Pending));
        let forgotten_canary_ptr = published.load(Ordering::Acquire);
        assert!(!forgotten_canary_ptr.is_null());
        mem::forget(forgotten);
        assert_eq!(drops.load(Ordering::Relaxed), 1);

        // Next call must spill to a fresh heap slot (inline is poisoned).
        let (buf, post_forget_allocs) = alloc_counter::count_allocs(|| block_on_noop(reader.read()).unwrap());
        assert!(buf.is_empty());
        #[cfg(not(miri))]
        assert_eq!(post_forget_allocs, 1);
        #[cfg(miri)]
        let _ = post_forget_allocs;
        assert_eq!(drops.load(Ordering::Relaxed), 2);

        // Subsequent calls reuse the heap slot with zero allocations.
        let (buf, reuse_allocs) = alloc_counter::count_allocs(|| block_on_noop(reader.read()).unwrap());
        assert!(buf.is_empty());
        #[cfg(not(miri))]
        assert_eq!(reuse_allocs, 0);
        #[cfg(miri)]
        let _ = reuse_allocs;
        assert_eq!(drops.load(Ordering::Relaxed), 3);

        // Dropping `reader` leaks the boxed adapter rather than freeing the forgotten
        // inline future's memory, preserving Rust's Pin drop guarantee.
        drop(reader);
        assert_eq!(drops.load(Ordering::Relaxed), 3);
        // SAFETY: `forgotten` was pinned and never dropped, so its inline backing memory
        // remains allocated and untouched per the Pin drop guarantee.
        assert_eq!(unsafe { *forgotten_canary_ptr }, CANARY_VALUE);
    }

    // Case 2: forgetting a heap-resident oversized future leaks that heap buffer so
    // subsequent calls allocate fresh storage without aliasing or overwriting it.
    {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut stream = DynStream::new(OversizedReadStream::new(Arc::clone(&drops)));

        let (_, first_allocs) = alloc_counter::count_allocs(|| block_on_noop(stream.read()).unwrap());
        #[cfg(not(miri))]
        assert_eq!(first_allocs, 1);
        #[cfg(miri)]
        let _ = first_allocs;
        assert_eq!(drops.load(Ordering::Relaxed), 1);

        let (_, second_allocs) = alloc_counter::count_allocs(|| block_on_noop(stream.read()).unwrap());
        #[cfg(not(miri))]
        assert_eq!(second_allocs, 0);
        #[cfg(miri)]
        let _ = second_allocs;
        assert_eq!(drops.load(Ordering::Relaxed), 2);

        // Poll once so the oversized future is live & pinned in `heap_ptr`, then forget it.
        let mut forgotten = Box::pin(stream.read());
        assert!(matches!(forgotten.as_mut().poll(&mut cx), Poll::Pending));
        mem::forget(forgotten);
        assert_eq!(drops.load(Ordering::Relaxed), 2);

        // Next oversized call must allocate a fresh heap slot (old heap buffer leaked).
        let (buf, post_forget_allocs) = alloc_counter::count_allocs(|| block_on_noop(stream.read()).unwrap());
        assert!(buf.is_empty());
        #[cfg(not(miri))]
        assert_eq!(post_forget_allocs, 1);
        #[cfg(miri)]
        let _ = post_forget_allocs;
        assert_eq!(drops.load(Ordering::Relaxed), 3);

        // Subsequent oversized calls reuse the new heap slot with zero allocations.
        let (buf, reuse_allocs) = alloc_counter::count_allocs(|| block_on_noop(stream.read()).unwrap());
        assert!(buf.is_empty());
        #[cfg(not(miri))]
        assert_eq!(reuse_allocs, 0);
        #[cfg(miri)]
        let _ = reuse_allocs;
        assert_eq!(drops.load(Ordering::Relaxed), 4);

        drop(stream);
        assert_eq!(drops.load(Ordering::Relaxed), 4);
    }

    // Case 3: forgetting a zero-sized future neither leaks heap storage nor poisons inline storage.
    {
        let mut stream = DynStream::new(ZstStream);
        let mut forgotten = Box::pin(stream.write(BytesView::new()));
        assert!(matches!(forgotten.as_mut().poll(&mut cx), Poll::Pending));
        mem::forget(forgotten);

        // Next call clears the forgotten ZST marker and still uses zero heap allocations.
        let (buf, allocs) = alloc_counter::count_allocs(|| block_on_noop(stream.read()).unwrap());
        assert!(buf.is_empty());
        #[cfg(not(miri))]
        assert_eq!(allocs, 0);
        #[cfg(miri)]
        let _ = allocs;
    }
}

/// Zero-sized ready future for `Read::read`.
struct ZstReadyRead;

impl Future for ZstReadyRead {
    type Output = Result<BytesBuf, Infallible>;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        Poll::Ready(Ok(BytesBuf::new()))
    }
}

/// Zero-sized pending future for `Write::write`.
struct ZstPendingWrite;

impl Future for ZstPendingWrite {
    type Output = Result<(), Infallible>;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        Poll::Pending
    }
}

/// Stream whose `read` and `write` futures are zero-sized types, exercising the ZST slot path
/// through `DynStream`'s public API.
struct ZstStream;

impl Read for ZstStream {
    type Error = Infallible;

    fn read(&mut self) -> impl Future<Output = Result<BytesBuf, Infallible>> {
        ZstReadyRead
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Infallible> {
        Ok((0, into))
    }

    fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        _len: usize,
        into: BytesBuf<A>,
    ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Infallible>> {
        std::future::ready(Ok((0, into)))
    }
}

impl Write for ZstStream {
    type Error = Infallible;

    fn write(&mut self, _data: BytesView) -> impl Future<Output = Result<(), Infallible>> {
        ZstPendingWrite
    }
}

#[test]
fn dyn_read_into_preserves_custom_and_buffer_allocator_on_growth() {
    use std::alloc::{AllocError, Layout};
    use std::ptr::NonNull;

    use bytesbuf::alloc::BufferAllocator;

    #[derive(Clone)]
    struct CountingAlloc {
        allocs: Arc<AtomicUsize>,
        deallocs: Arc<AtomicUsize>,
    }

    // SAFETY: Delegates directly to `Global` while tracking allocation/deallocation counts.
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

    struct SliceGrowingRead(&'static [u8]);

    impl Read for SliceGrowingRead {
        type Error = Infallible;

        async fn read(&mut self) -> Result<BytesBuf, Infallible> {
            let mut buf = BytesBuf::with_capacity(self.0.len());
            buf.put_slice(self.0);
            Ok(buf)
        }

        async fn read_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            mut into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Infallible> {
            into.put_slice(self.0);
            Ok((self.0.len(), into))
        }

        async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            len: usize,
            mut into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Infallible> {
            let take = self.0.len().min(len);
            into.put_slice(&self.0[..take]);
            Ok((take, into))
        }
    }

    let allocs = Arc::new(AtomicUsize::new(0));
    let deallocs = Arc::new(AtomicUsize::new(0));
    let alloc = CountingAlloc {
        allocs: Arc::clone(&allocs),
        deallocs: Arc::clone(&deallocs),
    };

    // Layer 1: `Box<dyn DynRead>` growing an empty custom-allocator buffer.
    let mut boxed: Box<dyn DynRead> = Box::new(SliceGrowingRead(b"hello-boxed"));
    let (n, out) = block_on_noop(boxed.read_into(BytesBuf::new_in(alloc.clone()))).unwrap();
    assert_eq!(n, 11);
    assert_eq!(out.into_view().to_vec(), b"hello-boxed");
    assert!(allocs.load(Ordering::Relaxed) >= 1);

    // Layer 2: `DynReader` growing an empty custom-allocator buffer AND an existing `BufferAllocator` buffer.
    let prev = allocs.load(Ordering::Relaxed);
    let mut reader = DynReader::new(SliceGrowingRead(b"hello-slot"));
    let (n, out) = block_on_noop(reader.read_at_most_into(10, BytesBuf::new_in(alloc.clone()))).unwrap();
    assert_eq!(n, 10);
    assert_eq!(out.into_view().to_vec(), b"hello-slot");
    assert!(allocs.load(Ordering::Relaxed) > prev);

    let prev = allocs.load(Ordering::Relaxed);
    let dyn_alloc = BufferAllocator::new(alloc);
    let mut reader2 = DynReader::new(SliceGrowingRead(b"hello-dyn"));
    let (n, out) = block_on_noop(reader2.read_into(BytesBuf::new_in(dyn_alloc))).unwrap();
    assert_eq!(n, 9);
    assert_eq!(out.into_view().to_vec(), b"hello-dyn");
    assert!(allocs.load(Ordering::Relaxed) > prev);
    assert_eq!(deallocs.load(Ordering::Relaxed), allocs.load(Ordering::Relaxed));
}

#[test]
fn dyn_write_forwards_tx_allocator_and_preferred_block_size() {
    use std::num::NonZeroUsize;

    use bytesbuf::alloc::BufferAllocator;

    struct CustomSink(BufferAllocator);

    impl Read for CustomSink {
        type Error = Infallible;

        async fn read(&mut self) -> Result<BytesBuf, Infallible> {
            Ok(BytesBuf::new())
        }

        async fn read_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Infallible> {
            Ok((0, into))
        }

        async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            _len: usize,
            into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Infallible> {
            Ok((0, into))
        }
    }

    impl Write for CustomSink {
        type Error = Infallible;

        fn tx_allocator(&self) -> BufferAllocator {
            self.0.clone()
        }

        async fn write(&mut self, _data: BytesView) -> Result<(), Infallible> {
            Ok(())
        }
    }

    // Default `Write::tx_allocator` returns `Global`.
    assert!(Null::new().tx_allocator().is_global());

    let hint = NonZeroUsize::new(16_384).unwrap();
    let alloc = BufferAllocator::with_preferred_block_size(Global, hint);

    let w: &dyn DynWrite = &CustomSink(alloc.clone());
    assert_eq!(w.tx_allocator().preferred_block_size(), Some(hint));

    let rw: &dyn DynReadWrite = &CustomSink(alloc.clone());
    assert_eq!(rw.tx_allocator().preferred_block_size(), Some(hint));

    let boxed_writer: Box<dyn DynWrite> = Box::new(CustomSink(alloc.clone()));
    assert_eq!(boxed_writer.tx_allocator().preferred_block_size(), Some(hint));

    let boxed_stream: Box<dyn DynReadWrite> = Box::new(CustomSink(alloc.clone()));
    assert_eq!(boxed_stream.tx_allocator().preferred_block_size(), Some(hint));

    let dyn_writer = DynWriter::new(CustomSink(alloc.clone()));
    assert_eq!(dyn_writer.tx_allocator().preferred_block_size(), Some(hint));

    let dyn_stream = DynStream::new(CustomSink(alloc));
    assert_eq!(dyn_stream.tx_allocator().preferred_block_size(), Some(hint));
}

#[test]
fn zst_futures_execute_and_cancel_without_allocating() {
    const { assert!(size_of::<ZstReadyRead>() == 0) };
    const { assert!(size_of::<ZstPendingWrite>() == 0) };

    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut stream = DynStream::new(ZstStream);

    let (buf, allocs) = alloc_counter::count_allocs(|| block_on_noop(stream.read()).unwrap());
    assert!(buf.is_empty());
    #[cfg(not(miri))]
    assert_eq!(allocs, 0);
    #[cfg(miri)]
    let _ = allocs;

    let ((), cancel_allocs) = alloc_counter::count_allocs(|| {
        let mut fut = pin!(stream.write(BytesView::new()));
        assert!(fut.as_mut().poll(&mut cx).is_pending());
        assert!(fut.as_mut().poll(&mut cx).is_pending());
    });
    #[cfg(not(miri))]
    assert_eq!(cancel_allocs, 0);
    #[cfg(miri)]
    let _ = cancel_allocs;
}

/// Yields `Poll::Pending` `remaining` times before resolving to `Poll::Ready(())`.
struct YieldN(usize);

impl Future for YieldN {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        if self.0 == 0 {
            Poll::Ready(())
        } else {
            self.0 -= 1;
            Poll::Pending
        }
    }
}

/// Scripted bidirectional stream with configurable yield counts and `std::io::Error` failures.
#[derive(Default)]
struct ScriptedIoStream {
    reads: VecDeque<(usize, Result<BytesView, StdIoError>)>,
    writes: VecDeque<(usize, Result<(), StdIoError>)>,
    written: Vec<BytesView>,
}

impl Read for ScriptedIoStream {
    type Error = StdIoError;

    async fn read(&mut self) -> Result<BytesBuf, StdIoError> {
        let (yields, outcome) = self.reads.pop_front().unwrap_or((0, Ok(BytesView::new())));
        YieldN(yields).await;
        let view = outcome?;
        let mut buf = BytesBuf::with_capacity(view.len());
        buf.put_bytes(view);
        Ok(buf)
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        mut into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), StdIoError> {
        let (yields, outcome) = self.reads.pop_front().unwrap_or((0, Ok(BytesView::new())));
        YieldN(yields).await;
        let view = outcome?;
        let n = view.len();
        into.put_bytes(view);
        Ok((n, into))
    }

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), StdIoError> {
        let (yields, outcome) = self.reads.pop_front().unwrap_or((0, Ok(BytesView::new())));
        YieldN(yields).await;
        let view = outcome?;
        let take = len.min(view.len());
        into.put_bytes(view.range(0..take));
        Ok((take, into))
    }
}

impl Write for ScriptedIoStream {
    type Error = StdIoError;

    async fn write(&mut self, data: BytesView) -> Result<(), StdIoError> {
        let (yields, outcome) = self.writes.pop_front().unwrap_or((0, Ok(())));
        YieldN(yields).await;
        outcome?;
        self.written.push(data);
        Ok(())
    }
}

/// Stream whose concrete error type is already `bytesbuf_io::Error` (produced through public APIs),
/// verifying passthrough without double-wrapping.
struct ExistingErrorStream;

impl ExistingErrorStream {
    async fn make_error() -> Error {
        Null::new()
            .read_exactly(1)
            .await
            .expect_err("Null always returns EOF error for non-zero exact read")
    }
}

impl Read for ExistingErrorStream {
    type Error = Error;

    async fn read(&mut self) -> Result<BytesBuf, Error> {
        Err(Self::make_error().await)
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, _into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Error> {
        Err(Self::make_error().await)
    }

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        _len: usize,
        _into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Error> {
        Err(Self::make_error().await)
    }
}

impl Write for ExistingErrorStream {
    type Error = Error;

    async fn write(&mut self, _data: BytesView) -> Result<(), Error> {
        Err(Self::make_error().await)
    }
}

#[test]
fn boxed_and_borrowed_dyn_traits_cover_all_methods_and_error_wrapping() {
    let alloc = TrackingAlloc {
        allocs: Arc::new(AtomicUsize::new(0)),
    };

    // Box<dyn DynRead> and &mut dyn DynRead: read, read_into, read_at_most_into (Ok and Err).
    {
        let mut scripted = ScriptedIoStream {
            reads: VecDeque::from([
                (0, Ok(BytesView::from_static(b"r1"))),
                (0, Ok(BytesView::from_static(b"r2"))),
                (0, Ok(BytesView::from_static(b"r3xyz"))),
                (0, Err(StdIoError::other("io-read-err"))),
                (0, Err(StdIoError::other("io-read-into-err"))),
                (0, Err(StdIoError::other("io-read-at-most-err"))),
            ]),
            ..ScriptedIoStream::default()
        };

        let mut boxed: Box<dyn DynRead> = Box::new(scripted);
        assert_eq!(block_on_noop(boxed.read()).unwrap().into_view(), b"r1");

        let buf = BytesBuf::with_capacity_in(16, alloc.clone());
        let (n, out) = block_on_noop(boxed.read_into(buf)).unwrap();
        assert_eq!(n, 2);
        assert_eq!(out.into_view(), b"r2");

        let buf = BytesBuf::with_capacity_in(16, alloc.clone());
        let (n, out) = block_on_noop(boxed.read_at_most_into(2, buf)).unwrap();
        assert_eq!(n, 2);
        assert_eq!(out.into_view(), b"r3");

        let err = block_on_noop(boxed.read()).unwrap_err();
        assert!(err.source().is_some());
        assert!(format!("{err:?}").contains("io-read-err"));

        let err = block_on_noop(boxed.read_into(BytesBuf::new())).unwrap_err();
        assert!(format!("{err:?}").contains("io-read-into-err"));

        let err = block_on_noop(boxed.read_at_most_into(4, BytesBuf::new())).unwrap_err();
        assert!(format!("{err:?}").contains("io-read-at-most-err"));

        // Direct &mut dyn DynRead with ExistingErrorStream verifies Error passthrough without double-wrapping.
        let mut existing = ExistingErrorStream;
        let dyn_read: &mut dyn DynRead = &mut existing;
        let err = block_on_noop(dyn_read.read()).unwrap_err();
        assert!(format!("{err:?}").contains("source was closed"));
        assert!(err.source().and_then(StdError::source).is_none());

        let err = block_on_noop(dyn_read.read_into(BytesBuf::new())).unwrap_err();
        assert!(format!("{err:?}").contains("source was closed"));

        let err = block_on_noop(dyn_read.read_at_most_into(4, BytesBuf::new())).unwrap_err();
        assert!(format!("{err:?}").contains("source was closed"));

        // Rebind to satisfy clippy about unused mut on local.
        scripted = ScriptedIoStream::default();
        let mut boxed_write: Box<dyn DynWrite> = Box::new(scripted);
        block_on_noop(boxed_write.write(BytesView::from_static(b"bw"))).unwrap();

        let mut err_write: Box<dyn DynWrite> = Box::new(ExistingErrorStream);
        let err = block_on_noop(err_write.write(BytesView::from_static(b"fail"))).unwrap_err();
        assert!(format!("{err:?}").contains("source was closed"));
    }

    // Box<dyn DynReadWrite> and &mut dyn DynReadWrite: read, read_into, read_at_most_into, write (Ok and Err).
    {
        let scripted = ScriptedIoStream {
            reads: VecDeque::from([
                (0, Ok(BytesView::from_static(b"rw1"))),
                (0, Ok(BytesView::from_static(b"rw2"))),
                (0, Ok(BytesView::from_static(b"rw345"))),
                (0, Err(StdIoError::other("rw-read-err"))),
                (0, Err(StdIoError::other("rw-read-into-err"))),
                (0, Err(StdIoError::other("rw-read-at-most-err"))),
            ]),
            writes: VecDeque::from([(0, Ok(())), (0, Err(StdIoError::other("rw-write-err")))]),
            written: Vec::new(),
        };

        let mut boxed: Box<dyn DynReadWrite> = Box::new(scripted);
        assert_eq!(block_on_noop(boxed.read()).unwrap().into_view(), b"rw1");

        let buf = BytesBuf::with_capacity_in(16, alloc.clone());
        let (n, out) = block_on_noop(boxed.read_into(buf)).unwrap();
        assert_eq!(n, 3);
        assert_eq!(out.into_view(), b"rw2");

        let buf = BytesBuf::with_capacity_in(16, alloc);
        let (n, out) = block_on_noop(boxed.read_at_most_into(3, buf)).unwrap();
        assert_eq!(n, 3);
        assert_eq!(out.into_view(), b"rw3");

        let err = block_on_noop(boxed.read()).unwrap_err();
        assert!(format!("{err:?}").contains("rw-read-err"));

        let err = block_on_noop(boxed.read_into(BytesBuf::new())).unwrap_err();
        assert!(format!("{err:?}").contains("rw-read-into-err"));

        let err = block_on_noop(boxed.read_at_most_into(4, BytesBuf::new())).unwrap_err();
        assert!(format!("{err:?}").contains("rw-read-at-most-err"));

        block_on_noop(boxed.write(BytesView::from_static(b"ok"))).unwrap();
        let err = block_on_noop(boxed.write(BytesView::from_static(b"bad"))).unwrap_err();
        assert!(format!("{err:?}").contains("rw-write-err"));

        // Passthrough check for Box<dyn DynReadWrite> wrapping ExistingErrorStream.
        let mut existing_rw: Box<dyn DynReadWrite> = Box::new(ExistingErrorStream);
        let err = block_on_noop(existing_rw.read()).unwrap_err();
        assert!(format!("{err:?}").contains("source was closed"));
        assert!(err.source().and_then(StdError::source).is_none());
    }
}

#[test]
fn dyn_reader_and_writer_cover_sync_ready_multi_poll_custom_alloc_errors_and_debug() {
    let alloc = TrackingAlloc {
        allocs: Arc::new(AtomicUsize::new(0)),
    };

    // DynReader: sync-ready + multi-poll (YieldN(2)) + errors + custom allocator + Debug.
    {
        let scripted = ScriptedIoStream {
            reads: VecDeque::from([
                (0, Ok(BytesView::from_static(b"sync-r"))),
                (2, Ok(BytesView::from_static(b"pend-r"))),
                (2, Err(StdIoError::other("reader-read-err"))),
                (0, Ok(BytesView::from_static(b"sync-ri"))),
                (2, Ok(BytesView::from_static(b"pend-ri"))),
                (2, Err(StdIoError::other("reader-ri-err"))),
                (0, Ok(BytesView::from_static(b"sync-ram"))),
                (2, Ok(BytesView::from_static(b"pend-ram"))),
                (2, Err(StdIoError::other("reader-ram-err"))),
            ]),
            ..ScriptedIoStream::default()
        };

        let mut reader = DynReader::new(scripted);
        assert!(format!("{reader:?}").contains("DynReader"));

        assert_eq!(block_on_noop(reader.read()).unwrap().into_view(), b"sync-r");
        assert_eq!(block_on_noop(reader.read()).unwrap().into_view(), b"pend-r");
        let err = block_on_noop(reader.read()).unwrap_err();
        assert!(format!("{err:?}").contains("reader-read-err"));

        let (n, out) = block_on_noop(reader.read_into(BytesBuf::with_capacity_in(16, alloc.clone()))).unwrap();
        assert_eq!(n, 7);
        assert_eq!(out.into_view(), b"sync-ri");

        let (n, out) = block_on_noop(reader.read_into(BytesBuf::with_capacity_in(16, alloc.clone()))).unwrap();
        assert_eq!(n, 7);
        assert_eq!(out.into_view(), b"pend-ri");

        let err = block_on_noop(reader.read_into(BytesBuf::with_capacity_in(16, alloc.clone()))).unwrap_err();
        assert!(format!("{err:?}").contains("reader-ri-err"));

        let (n, out) = block_on_noop(reader.read_at_most_into(4, BytesBuf::with_capacity_in(16, alloc.clone()))).unwrap();
        assert_eq!(n, 4);
        assert_eq!(out.into_view(), b"sync");

        let (n, out) = block_on_noop(reader.read_at_most_into(4, BytesBuf::with_capacity_in(16, alloc.clone()))).unwrap();
        assert_eq!(n, 4);
        assert_eq!(out.into_view(), b"pend");

        let err = block_on_noop(reader.read_at_most_into(4, BytesBuf::with_capacity_in(16, alloc))).unwrap_err();
        assert!(format!("{err:?}").contains("reader-ram-err"));

        // Passthrough check for ExistingErrorStream inside DynReader.
        let mut passthrough = DynReader::new(ExistingErrorStream);
        let err = block_on_noop(passthrough.read()).unwrap_err();
        assert!(format!("{err:?}").contains("source was closed"));
        assert!(err.source().and_then(StdError::source).is_none());
    }

    // DynWriter: sync-ready + multi-poll (YieldN(2)) + error + Debug.
    {
        let scripted = ScriptedIoStream {
            writes: VecDeque::from([(0, Ok(())), (2, Ok(())), (2, Err(StdIoError::other("writer-err")))]),
            ..ScriptedIoStream::default()
        };

        let mut writer = DynWriter::new(scripted);
        assert!(format!("{writer:?}").contains("DynWriter"));

        block_on_noop(writer.write(BytesView::from_static(b"w0"))).unwrap();
        block_on_noop(writer.write(BytesView::from_static(b"w2"))).unwrap();
        let err = block_on_noop(writer.write(BytesView::from_static(b"we"))).unwrap_err();
        assert!(format!("{err:?}").contains("writer-err"));
    }
}

#[test]
fn dyn_stream_and_pending_cancellation_cover_all_operations() {
    let alloc = TrackingAlloc {
        allocs: Arc::new(AtomicUsize::new(0)),
    };

    // DynStream: read, read_into, read_at_most_into, write (sync-ready + multi-poll + custom alloc + errors + Debug).
    {
        let scripted = ScriptedIoStream {
            reads: VecDeque::from([
                (0, Ok(BytesView::from_static(b"s-r0"))),
                (2, Ok(BytesView::from_static(b"s-r2"))),
                (0, Ok(BytesView::from_static(b"s-ri0"))),
                (2, Ok(BytesView::from_static(b"s-ri2"))),
                (0, Ok(BytesView::from_static(b"s-ram0"))),
                (2, Ok(BytesView::from_static(b"s-ram2"))),
            ]),
            writes: VecDeque::from([(0, Ok(())), (2, Ok(())), (0, Err(StdIoError::other("stream-write-err")))]),
            written: Vec::new(),
        };

        let mut stream = DynStream::new(scripted);
        assert!(format!("{stream:?}").contains("DynStream"));

        assert_eq!(block_on_noop(stream.read()).unwrap().into_view(), b"s-r0");
        assert_eq!(block_on_noop(stream.read()).unwrap().into_view(), b"s-r2");

        let (n, out) = block_on_noop(stream.read_into(BytesBuf::with_capacity_in(16, alloc.clone()))).unwrap();
        assert_eq!(n, 5);
        assert_eq!(out.into_view(), b"s-ri0");

        let (n, out) = block_on_noop(stream.read_into(BytesBuf::with_capacity_in(16, alloc.clone()))).unwrap();
        assert_eq!(n, 5);
        assert_eq!(out.into_view(), b"s-ri2");

        let (n, out) = block_on_noop(stream.read_at_most_into(5, BytesBuf::with_capacity_in(16, alloc.clone()))).unwrap();
        assert_eq!(n, 5);
        assert_eq!(out.into_view(), b"s-ram");

        let (n, out) = block_on_noop(stream.read_at_most_into(6, BytesBuf::with_capacity_in(16, alloc.clone()))).unwrap();
        assert_eq!(n, 6);
        assert_eq!(out.into_view(), b"s-ram2");

        block_on_noop(stream.write(BytesView::from_static(b"sw0"))).unwrap();
        block_on_noop(stream.write(BytesView::from_static(b"sw2"))).unwrap();
        let err = block_on_noop(stream.write(BytesView::from_static(b"swe"))).unwrap_err();
        assert!(format!("{err:?}").contains("stream-write-err"));
    }

    // Cancellation after multiple pending polls on DynReader and DynWriter.
    {
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);

        let mut reader = DynReader::new(Pending::new());
        {
            let mut fut = pin!(reader.read_into(BytesBuf::with_capacity_in(8, alloc.clone())));
            assert!(fut.as_mut().poll(&mut cx).is_pending());
            assert!(fut.as_mut().poll(&mut cx).is_pending());
        }
        {
            let mut fut = pin!(reader.read_at_most_into(4, BytesBuf::with_capacity_in(8, alloc)));
            assert!(fut.as_mut().poll(&mut cx).is_pending());
            assert!(fut.as_mut().poll(&mut cx).is_pending());
        }

        let mut writer = DynWriter::new(Pending::new());
        {
            let mut fut = pin!(writer.write(BytesView::from_static(b"cancel")));
            assert!(fut.as_mut().poll(&mut cx).is_pending());
            assert!(fut.as_mut().poll(&mut cx).is_pending());
        }
    }
}

/// Stream whose methods have escalating heap layout requirements to exercise
/// heap slot grow, reuse, and re-grow for both larger size and stricter alignment.
struct EscalatingHeapStream;

impl Read for EscalatingHeapStream {
    type Error = Infallible;

    async fn read(&mut self) -> Result<BytesBuf, Infallible> {
        let payload = [0x11_u8; 256];
        let borrowed: &[u8] = &payload;
        YieldOnce::default().await;
        assert_eq!(borrowed[0], 0x11);
        assert_eq!(borrowed[255], 0x11);
        Ok(BytesBuf::new())
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Infallible> {
        let payload = [0x22_u8; 512];
        let borrowed: &[u8] = &payload;
        YieldOnce::default().await;
        assert_eq!(borrowed[0], 0x22);
        assert_eq!(borrowed[511], 0x22);
        Ok((0, into))
    }

    fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        _len: usize,
        into: BytesBuf<A>,
    ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Infallible>> {
        std::future::ready(Ok((0, into)))
    }
}

impl Write for EscalatingHeapStream {
    type Error = Infallible;

    async fn write(&mut self, _data: BytesView) -> Result<(), Infallible> {
        let aligned = Align32([0x44; 32]);
        YieldOnce::default().await;
        assert_eq!((&raw const aligned).addr() % 32, 0);
        assert_eq!(aligned.0[0], 0x44);
        Ok(())
    }
}

#[test]
fn heap_slot_grows_reuses_and_regrows_for_larger_size_and_stricter_alignment() {
    let mut stream = DynStream::new(EscalatingHeapStream);
    let _ = BytesView::from_static(b"warm");

    // 1. Initial oversized read (256 B, align <= 16) allocates the heap slot.
    let (buf, allocs) = alloc_counter::count_allocs(|| block_on_noop(stream.read()).unwrap());
    assert!(buf.is_empty());
    #[cfg(not(miri))]
    assert_eq!(allocs, 1);
    #[cfg(miri)]
    let _ = allocs;

    // 2. Re-running the same size reuses the heap slot with zero allocations.
    let (buf, allocs) = alloc_counter::count_allocs(|| block_on_noop(stream.read()).unwrap());
    assert!(buf.is_empty());
    #[cfg(not(miri))]
    assert_eq!(allocs, 0);
    #[cfg(miri)]
    let _ = allocs;

    // 3. Larger read_into (512 B) re-grows the existing heap slot (dealloc old + alloc new).
    let ((n, _), allocs) = alloc_counter::count_allocs(|| block_on_noop(stream.read_into(BytesBuf::new())).unwrap());
    assert_eq!(n, 0);
    #[cfg(not(miri))]
    assert_eq!(allocs, 1);
    #[cfg(miri)]
    let _ = allocs;

    // 4. Stricter alignment write (align 32) re-grows again while retaining >= 512 B size.
    let ((), allocs) = alloc_counter::count_allocs(|| block_on_noop(stream.write(BytesView::from_static(b"a"))).unwrap());
    #[cfg(not(miri))]
    assert_eq!(allocs, 1);
    #[cfg(miri)]
    let _ = allocs;

    // 5. All three operations now fit in the unified 512 B / align-32 heap slot with zero allocations.
    let ((), allocs) = alloc_counter::count_allocs(|| {
        let _ = block_on_noop(stream.read()).unwrap();
        let _ = block_on_noop(stream.read_into(BytesBuf::new())).unwrap();
        block_on_noop(stream.write(BytesView::from_static(b"a"))).unwrap();
    });
    #[cfg(not(miri))]
    assert_eq!(allocs, 0);
    #[cfg(miri)]
    let _ = allocs;
}

#[test]
fn fake_read_trait_read_at_most_into_respects_exact_len() {
    let mut reader = FakeRead::new(BytesView::from_static(b"abcdef"));
    let (n, buf) = block_on_noop(Read::read_at_most_into(&mut reader, 3, BytesBuf::new())).unwrap();
    assert_eq!(n, 3);
    assert_eq!(buf.into_view(), b"abc");
}

#[test]
fn exact_inline_boundary_size_and_align_do_not_spill_to_heap() {
    #[repr(align(16))]
    struct Exact128Align16Future([u8; 128]);

    impl Future for Exact128Align16Future {
        type Output = Result<BytesBuf, Infallible>;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
            assert_eq!((&raw const self.0).addr() % 16, 0);
            Poll::Ready(Ok(BytesBuf::new()))
        }
    }

    struct BoundaryReader;

    impl Read for BoundaryReader {
        type Error = Infallible;

        fn read(&mut self) -> impl Future<Output = Result<BytesBuf, Infallible>> {
            Exact128Align16Future([0x77; 128])
        }

        async fn read_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Infallible> {
            Ok((0, into))
        }

        fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            _len: usize,
            into: BytesBuf<A>,
        ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Infallible>> {
            std::future::ready(Ok((0, into)))
        }
    }

    const { assert!(size_of::<Exact128Align16Future>() == 128) };
    const { assert!(align_of::<Exact128Align16Future>() == 16) };

    let mut reader = DynReader::new(BoundaryReader);
    let (buf, allocs) = alloc_counter::count_allocs(|| block_on_noop(reader.read()).unwrap());
    assert!(buf.is_empty());
    #[cfg(not(miri))]
    assert_eq!(allocs, 0);
    #[cfg(miri)]
    let _ = allocs;
}

#[test]
fn first_poll_panic_drops_placed_future_in_place() {
    struct PanickingFuture {
        _guard: DropCounter,
    }

    impl Future for PanickingFuture {
        type Output = Result<BytesBuf, Infallible>;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
            panic!("boom on first poll");
        }
    }

    struct PanicReader(Arc<AtomicUsize>);

    impl Read for PanicReader {
        type Error = Infallible;

        fn read(&mut self) -> impl Future<Output = Result<BytesBuf, Infallible>> {
            PanickingFuture {
                _guard: DropCounter(Arc::clone(&self.0)),
            }
        }

        async fn read_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Infallible> {
            Ok((0, into))
        }

        fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            _len: usize,
            into: BytesBuf<A>,
        ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Infallible>> {
            std::future::ready(Ok((0, into)))
        }
    }

    let drops = Arc::new(AtomicUsize::new(0));
    let mut reader = DynReader::new(PanicReader(Arc::clone(&drops)));
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = block_on_noop(reader.read());
    }));
    assert!(res.is_err());
    assert_eq!(drops.load(Ordering::Relaxed), 1);
}

#[test]
fn pending_futures_drop_inner_slot_immediately_upon_ready() {
    struct ManualYieldFuture<T> {
        yielded: bool,
        output: Option<T>,
        _drop: DropCounter,
    }

    impl<T> Future for ManualYieldFuture<T> {
        type Output = T;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<T> {
            // SAFETY: `ManualYieldFuture` has no self-referential fields; we only toggle `yielded`
            // and take `output` out of `Option`.
            let this = unsafe { self.get_unchecked_mut() };
            if this.yielded {
                Poll::Ready(this.output.take().unwrap())
            } else {
                this.yielded = true;
                Poll::Pending
            }
        }
    }

    struct CountingYieldStream(Arc<AtomicUsize>);

    impl Read for CountingYieldStream {
        type Error = Infallible;

        fn read(&mut self) -> impl Future<Output = Result<BytesBuf, Infallible>> {
            ManualYieldFuture {
                yielded: false,
                output: Some(Ok(BytesBuf::new())),
                _drop: DropCounter(Arc::clone(&self.0)),
            }
        }

        fn read_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            into: BytesBuf<A>,
        ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Infallible>> {
            ManualYieldFuture {
                yielded: false,
                output: Some(Ok((0, into))),
                _drop: DropCounter(Arc::clone(&self.0)),
            }
        }

        fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            _len: usize,
            into: BytesBuf<A>,
        ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Infallible>> {
            ManualYieldFuture {
                yielded: false,
                output: Some(Ok((0, into))),
                _drop: DropCounter(Arc::clone(&self.0)),
            }
        }
    }

    impl Write for CountingYieldStream {
        type Error = Infallible;

        fn write(&mut self, _data: BytesView) -> impl Future<Output = Result<(), Infallible>> {
            ManualYieldFuture {
                yielded: false,
                output: Some(Ok(())),
                _drop: DropCounter(Arc::clone(&self.0)),
            }
        }
    }

    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let drops = Arc::new(AtomicUsize::new(0));
    let mut stream = DynStream::new(CountingYieldStream(Arc::clone(&drops)));

    {
        let mut fut = pin!(stream.read());
        assert!(fut.as_mut().poll(&mut cx).is_pending());
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        assert!(fut.as_mut().poll(&mut cx).is_ready());
        // ManualYieldFuture does NOT drop `_drop` on Poll::Ready; only transitioning
        // `DynReadFuture` out of `Pending` drops `SlotFuture` immediately.
        assert_eq!(drops.load(Ordering::Relaxed), 1, "DynReadFuture must drop SlotFuture on Ready");
    }
    {
        let mut fut = pin!(stream.read_into(BytesBuf::new()));
        assert!(fut.as_mut().poll(&mut cx).is_pending());
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert!(fut.as_mut().poll(&mut cx).is_ready());
        assert_eq!(drops.load(Ordering::Relaxed), 2, "DynReadIntoFuture must drop SlotFuture on Ready");
    }
    {
        let mut fut = pin!(stream.write(BytesView::new()));
        assert!(fut.as_mut().poll(&mut cx).is_pending());
        assert_eq!(drops.load(Ordering::Relaxed), 2);
        assert!(fut.as_mut().poll(&mut cx).is_ready());
        assert_eq!(drops.load(Ordering::Relaxed), 3, "DynWriteFuture must drop SlotFuture on Ready");
    }
}

#[test]
fn drop_frees_inactive_heap_slot_and_inner_adapter() {
    struct TrackedOversizedStream {
        inner_drops: Arc<AtomicUsize>,
    }

    impl Drop for TrackedOversizedStream {
        fn drop(&mut self) {
            self.inner_drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl Read for TrackedOversizedStream {
        type Error = Infallible;

        async fn read(&mut self) -> Result<BytesBuf, Infallible> {
            let payload = [0x22_u8; 256];
            YieldOnce::default().await;
            assert_eq!(payload[0], 0x22);
            Ok(BytesBuf::new())
        }

        async fn read_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Infallible> {
            Ok((0, into))
        }

        fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            _len: usize,
            into: BytesBuf<A>,
        ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Infallible>> {
            std::future::ready(Ok((0, into)))
        }
    }

    let inner_drops = Arc::new(AtomicUsize::new(0));
    let mut reader = DynReader::new(TrackedOversizedStream {
        inner_drops: Arc::clone(&inner_drops),
    });
    let _ = block_on_noop(reader.read()).unwrap();

    // Dropping `reader` must deallocate BOTH the overflow heap slot and `Box<SlotAdapter>`,
    // and run `TrackedOversizedStream::drop`.
    let ((), allocs, deallocs) = alloc_counter::count_allocs_deallocs(|| drop(reader));
    assert_eq!(inner_drops.load(Ordering::Relaxed), 1);
    #[cfg(not(miri))]
    {
        assert_eq!(allocs, 0);
        assert_eq!(deallocs, 2);
    }
    #[cfg(miri)]
    let _ = (allocs, deallocs);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "intentionally leaks memory via mem::forget, which trips Miri's default leak detector"
)]
fn mem_forget_inline_future_frees_inactive_heap_and_leaks_adapter() {
    struct SmallInlinePendingAndHeapStream {
        inner_drops: Arc<AtomicUsize>,
    }

    impl Drop for SmallInlinePendingAndHeapStream {
        fn drop(&mut self) {
            self.inner_drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl Read for SmallInlinePendingAndHeapStream {
        type Error = Infallible;

        // Small inline pending future (1 byte, <= 128 B).
        fn read(&mut self) -> impl Future<Output = Result<BytesBuf, Infallible>> {
            struct PendingInline(u8);
            impl Future for PendingInline {
                type Output = Result<BytesBuf, Infallible>;
                fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
                    let _ = self.0;
                    Poll::Pending
                }
            }
            const { assert!(size_of::<PendingInline>() > 0 && size_of::<PendingInline>() <= 128) };
            PendingInline(1)
        }

        async fn read_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Infallible> {
            Ok((0, into))
        }

        fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            _len: usize,
            into: BytesBuf<A>,
        ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Infallible>> {
            std::future::ready(Ok((0, into)))
        }
    }

    impl Write for SmallInlinePendingAndHeapStream {
        type Error = Infallible;

        // Oversized sync-ready future (> 128 B) to populate an inactive heap slot.
        fn write(&mut self, _data: BytesView) -> impl Future<Output = Result<(), Infallible>> {
            struct Ready256([u8; 256]);
            impl Future for Ready256 {
                type Output = Result<(), Infallible>;
                fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
                    assert_eq!(self.0[0], 0x99);
                    Poll::Ready(Ok(()))
                }
            }
            Ready256([0x99; 256])
        }
    }

    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);

    let inner_drops = Arc::new(AtomicUsize::new(0));
    let mut stream = DynStream::new(SmallInlinePendingAndHeapStream {
        inner_drops: Arc::clone(&inner_drops),
    });
    // Populate an inactive overflow heap buffer via oversized sync-ready write.
    block_on_noop(stream.write(BytesView::new())).unwrap();
    // Now forget a small inline future (`active == Inline`).
    let mut forgotten = Box::pin(stream.read());
    assert!(forgotten.as_mut().poll(&mut cx).is_pending());
    mem::forget(forgotten);

    let ((), allocs, deallocs) = alloc_counter::count_allocs_deallocs(|| drop(stream));
    assert_eq!(inner_drops.load(Ordering::Relaxed), 0);
    #[cfg(not(miri))]
    {
        assert_eq!(allocs, 0);
        assert_eq!(deallocs, 1, "must free inactive heap slot while leaking Box<SlotAdapter>");
    }
    #[cfg(miri)]
    let _ = (allocs, deallocs);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "intentionally leaks memory via mem::forget, which trips Miri's default leak detector"
)]
fn mem_forget_zst_and_heap_leak_guards_preserve_pinned_memory() {
    struct TrackedZstAndHeapStream {
        inner_drops: Arc<AtomicUsize>,
    }

    impl Drop for TrackedZstAndHeapStream {
        fn drop(&mut self) {
            self.inner_drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl Read for TrackedZstAndHeapStream {
        type Error = Infallible;

        // Oversized sync-ready future (> 128 B).
        fn read(&mut self) -> impl Future<Output = Result<BytesBuf, Infallible>> {
            struct Ready256([u8; 256]);
            impl Future for Ready256 {
                type Output = Result<BytesBuf, Infallible>;
                fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
                    assert_eq!(self.0[0], 0x99);
                    Poll::Ready(Ok(BytesBuf::new()))
                }
            }
            Ready256([0x99; 256])
        }

        // Oversized pending future (> 128 B).
        async fn read_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Infallible> {
            let payload = [0x88_u8; 256];
            YieldOnce::default().await;
            assert_eq!(payload[0], 0x88);
            Ok((0, into))
        }

        fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            _len: usize,
            into: BytesBuf<A>,
        ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Infallible>> {
            std::future::ready(Ok((0, into)))
        }
    }

    impl Write for TrackedZstAndHeapStream {
        type Error = Infallible;

        fn write(&mut self, _data: BytesView) -> impl Future<Output = Result<(), Infallible>> {
            ZstPendingWrite
        }
    }

    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);

    // 1. Forgetting a ZST future does NOT poison inline storage, so dropping the stream
    //    still drops the inner adapter normally (`inner_drops == 1`).
    {
        let inner_drops = Arc::new(AtomicUsize::new(0));
        let mut stream = DynStream::new(TrackedZstAndHeapStream {
            inner_drops: Arc::clone(&inner_drops),
        });
        let mut forgotten = Box::pin(stream.write(BytesView::new()));
        assert!(forgotten.as_mut().poll(&mut cx).is_pending());
        mem::forget(forgotten);
        drop(stream);
        assert_eq!(inner_drops.load(Ordering::Relaxed), 1);
    }

    // 2. Forgetting a heap-resident future, then executing a sync-ready oversized call,
    //    must NOT deallocate the forgotten heap buffer (`deallocs == 0` during reuse),
    //    and dropping the stream afterwards must free the new inactive heap slot AND
    //    `Box<SlotAdapter>` (`deallocs == 2`, `inner_drops == 1`).
    {
        let inner_drops = Arc::new(AtomicUsize::new(0));
        let mut stream = DynStream::new(TrackedZstAndHeapStream {
            inner_drops: Arc::clone(&inner_drops),
        });
        let mut forgotten = Box::pin(stream.read_into(BytesBuf::new()));
        assert!(forgotten.as_mut().poll(&mut cx).is_pending());
        mem::forget(forgotten);

        // Reuse with a smaller oversized sync-ready future (256 B vs forgotten ~512 B):
        // MUST allocate a fresh heap slot sized for ~256 B (not the forgotten larger layout!)
        // and MUST NOT deallocate the forgotten heap slot (`deallocs == 0`).
        let (((), reuse_bytes), reuse_allocs, reuse_deallocs) = alloc_counter::count_allocs_deallocs(|| {
            alloc_counter::count_alloc_bytes(|| {
                let _ = block_on_noop(stream.read()).unwrap();
            })
        });
        #[cfg(not(miri))]
        {
            assert_eq!(reuse_allocs, 1);
            assert_eq!(reuse_deallocs, 0, "must leak forgotten heap buffer instead of freeing it");
            assert!(
                reuse_bytes <= 320,
                "heap_layout must reset after leaking a larger future (got {reuse_bytes} B)"
            );
        }
        #[cfg(miri)]
        let _ = (reuse_bytes, reuse_allocs, reuse_deallocs);

        // Because `active` was reset to `None` before the sync-ready call, dropping the
        // stream now frees the NEW inactive heap buffer + `Box<SlotAdapter>` (`deallocs == 2`).
        let ((), drop_allocs, drop_deallocs) = alloc_counter::count_allocs_deallocs(|| drop(stream));
        assert_eq!(inner_drops.load(Ordering::Relaxed), 1);
        #[cfg(not(miri))]
        {
            assert_eq!(drop_allocs, 0);
            assert_eq!(drop_deallocs, 2);
        }
        #[cfg(miri)]
        let _ = (drop_allocs, drop_deallocs);
    }
}
