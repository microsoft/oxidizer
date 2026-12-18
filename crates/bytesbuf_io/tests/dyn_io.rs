// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for `dyn Read`, `dyn Write`, `dyn ReadWrite`, and zero-alloc
//! steady-state `DynReader` / `DynWriter` / `DynStream`.

#![cfg(feature = "test-util")]

use std::alloc::{AllocError, Allocator, Global, Layout};
use std::collections::VecDeque;
use std::convert::Infallible;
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
use bytesbuf_io::{Read, Write};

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
    }

    #[global_allocator]
    static ALLOCATOR: CountingAllocator = CountingAllocator;

    // SAFETY: Delegates directly to `System` and only updates a const-initialized
    // thread-local counter without allocating.
    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = THREAD_ALLOCS.try_with(|c| c.set(c.get().saturating_add(1)));
            // SAFETY: Forwarding valid allocation request to `System`.
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // SAFETY: Forwarding valid deallocation request to `System`.
            unsafe { System.dealloc(ptr, layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            let _ = THREAD_ALLOCS.try_with(|c| c.set(c.get().saturating_add(1)));
            // SAFETY: Forwarding valid zeroed allocation request to `System`.
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let _ = THREAD_ALLOCS.try_with(|c| c.set(c.get().saturating_add(1)));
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
}

#[cfg(miri)]
mod alloc_counter {
    pub(super) fn count_allocs<R>(f: impl FnOnce() -> R) -> (R, usize) {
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
}
