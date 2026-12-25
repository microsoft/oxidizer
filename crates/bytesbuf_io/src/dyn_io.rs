// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Dynamic dispatch (`dyn`) support for [`Read`] and [`Write`].
//!
//! Two dynamic-dispatch layers are available for every [`Read`] and [`Write`] implementation:
//!
//! 1. **Trait objects ([`DynRead`], [`DynWrite`], [`DynReadWrite`])**:
//!    Blanket-implemented for all `T: Read + Send`, `T: Write + Send`, and
//!    `T: Read + Write + Send`. Supports trait upcasting from `&mut dyn DynReadWrite`
//!    to `&mut dyn DynRead` or `&mut dyn DynWrite`, allocating one `Pin<Box<dyn Future>>`
//!    per call.
//! 2. **Pooled-slot handles ([`DynReader`], [`DynWriter`], [`DynStream`])**:
//!    Stores a reusable future slot alongside the erased stream so steady-state
//!    operations perform zero per-call heap allocations.
//!
//! Both layers implement [`Read`] and [`Write`] directly.

use std::alloc::{AllocError, Allocator, Global, Layout, handle_alloc_error};
use std::any::{Any, TypeId};
use std::cell::UnsafeCell;
use std::fmt::{self, Debug};
use std::mem::{self, ManuallyDrop, MaybeUninit};
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::ptr::NonNull;
use std::sync::{Mutex, PoisonError};
use std::task::{Context, Poll};

use bytesbuf::alloc::BufferAllocator;
use bytesbuf::{BytesBuf, BytesView};

use crate::{Error, Read, Write};

/// Wraps any `Allocator + Send + 'static` (even `!Sync`) so it can be erased into [`BufferAllocator`]
/// across dynamic dispatch without losing custom-allocator growth semantics.
struct SendAlloc<A>(Mutex<A>);

// SAFETY: Delegates allocation and deallocation directly to the `Mutex`-guarded allocator `A`.
unsafe impl<A: Allocator + Send> Allocator for SendAlloc<A> {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: Forwarding caller contract to `A::deallocate`.
        unsafe { self.0.lock().unwrap_or_else(PoisonError::into_inner).deallocate(ptr, layout) }
    }
}

/// Swaps a buffer's concrete allocator `A` to a type-erased [`BufferAllocator`] while preserving
/// growth allocation behavior for custom allocators and performing zero allocations for [`Global`].
#[inline]
fn erase_buf<A: Allocator + Clone + Send + 'static>(into: BytesBuf<A>) -> (BytesBuf<BufferAllocator>, A) {
    let dyn_alloc = if TypeId::of::<A>() == TypeId::of::<Global>() {
        BufferAllocator::global()
    } else if let Some(existing) = (into.allocator() as &dyn Any).downcast_ref::<BufferAllocator>() {
        existing.clone()
    } else {
        BufferAllocator::new(SendAlloc(Mutex::new(into.allocator().clone())))
    };
    into.swap_allocator(dyn_alloc)
}

fn wrap_erased_error(err: Box<dyn std::error::Error + Send + Sync + 'static>) -> Error {
    match err.downcast::<Error>() {
        // Avoid double-wrapping when the inner error is already `bytesbuf_io::Error`.
        Ok(existing) => *existing,
        Err(other) => Error::caused_by(other),
    }
}

#[inline]
fn wrap_error<E: std::error::Error + Send + Sync + 'static>(err: E) -> Error {
    wrap_erased_error(Box::new(err))
}

// ============================================================================
// Layer 1: Blanket-implemented boxed-future dyn traits
// ============================================================================

/// Dyn-compatible counterpart to [`Read`].
///
/// Returns boxed futures and erases the concrete error type into [`crate::Error`].
/// Automatically implemented for every `T: Read + Send`.
pub trait DynRead: Send {
    /// Dynamically dispatched equivalent of [`Read::read`].
    fn read_dyn(&mut self) -> Pin<Box<dyn Future<Output = Result<BytesBuf, Error>> + Send + '_>>;

    /// Dynamically dispatched equivalent of [`Read::read_into`].
    #[expect(clippy::type_complexity, reason = "explicit boxed future avoids exporting a BoxFuture alias")]
    fn read_into_dyn(
        &mut self,
        into: BytesBuf<BufferAllocator>,
    ) -> Pin<Box<dyn Future<Output = Result<(usize, BytesBuf<BufferAllocator>), Error>> + Send + '_>>;

    /// Dynamically dispatched equivalent of [`Read::read_at_most_into`].
    #[expect(clippy::type_complexity, reason = "explicit boxed future avoids exporting a BoxFuture alias")]
    fn read_at_most_into_dyn(
        &mut self,
        len: usize,
        into: BytesBuf<BufferAllocator>,
    ) -> Pin<Box<dyn Future<Output = Result<(usize, BytesBuf<BufferAllocator>), Error>> + Send + '_>>;
}

/// Dyn-compatible counterpart to [`Write`].
///
/// Returns boxed futures and erases the concrete error type into [`crate::Error`].
/// Automatically implemented for every `T: Write + Send`.
pub trait DynWrite: Send {
    /// Dynamically dispatched equivalent of [`Write::tx_allocator`].
    #[must_use]
    fn tx_allocator_dyn(&self) -> BufferAllocator;

    /// Dynamically dispatched equivalent of [`Write::write`].
    fn write_dyn(&mut self, data: BytesView) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>>;
}

/// Combined dyn-compatible [`DynRead`] + [`DynWrite`] trait object.
///
/// Automatically implemented for every `T: DynRead + DynWrite` (including all
/// `T: Read + Write + Send`). Supports Rust trait upcasting to `&mut dyn DynRead`
/// and `&mut dyn DynWrite`.
pub trait DynReadWrite: DynRead + DynWrite {}

impl<T: DynRead + DynWrite + ?Sized> DynReadWrite for T {}

impl<T: Read + Send> DynRead for T {
    #[inline]
    fn read_dyn(&mut self) -> Pin<Box<dyn Future<Output = Result<BytesBuf, Error>> + Send + '_>> {
        Box::pin(async move { self.read().await.map_err(wrap_error) })
    }

    #[inline]
    fn read_into_dyn(
        &mut self,
        into: BytesBuf<BufferAllocator>,
    ) -> Pin<Box<dyn Future<Output = Result<(usize, BytesBuf<BufferAllocator>), Error>> + Send + '_>> {
        Box::pin(async move { self.read_into(into).await.map_err(wrap_error) })
    }

    #[inline]
    fn read_at_most_into_dyn(
        &mut self,
        len: usize,
        into: BytesBuf<BufferAllocator>,
    ) -> Pin<Box<dyn Future<Output = Result<(usize, BytesBuf<BufferAllocator>), Error>> + Send + '_>> {
        Box::pin(async move { self.read_at_most_into(len, into).await.map_err(wrap_error) })
    }
}

impl<T: Write + Send> DynWrite for T {
    #[inline]
    fn tx_allocator_dyn(&self) -> BufferAllocator {
        self.tx_allocator()
    }

    #[inline]
    fn write_dyn(&mut self, data: BytesView) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>> {
        Box::pin(async move { self.write(data).await.map_err(wrap_error) })
    }
}

// Named aliases for bare trait-object impl targets (`impl Read for dyn DynRead + '_`)
// are type-identical in Rust while keeping `&mut Self` syntactically unambiguous for
// source-level AST analyzers such as `cargo-gamma`.
type DynReadObj<'a> = dyn DynRead + 'a;
type DynWriteObj<'a> = dyn DynWrite + 'a;
type DynReadWriteObj<'a> = dyn DynReadWrite + 'a;

impl Read for DynReadObj<'_> {
    type Error = Error;

    async fn read(&mut self) -> Result<BytesBuf, Error> {
        self.read_dyn().await
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = erase_buf(into);
        let (n, out) = self.read_into_dyn(erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = erase_buf(into);
        let (n, out) = self.read_at_most_into_dyn(len, erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }
}

impl Write for DynWriteObj<'_> {
    type Error = Error;

    #[inline]
    fn tx_allocator(&self) -> BufferAllocator {
        self.tx_allocator_dyn()
    }

    async fn write(&mut self, data: BytesView) -> Result<(), Error> {
        self.write_dyn(data).await
    }
}

impl Read for DynReadWriteObj<'_> {
    type Error = Error;

    async fn read(&mut self) -> Result<BytesBuf, Error> {
        self.read_dyn().await
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = erase_buf(into);
        let (n, out) = self.read_into_dyn(erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = erase_buf(into);
        let (n, out) = self.read_at_most_into_dyn(len, erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }
}

impl Write for DynReadWriteObj<'_> {
    type Error = Error;

    #[inline]
    fn tx_allocator(&self) -> BufferAllocator {
        self.tx_allocator_dyn()
    }

    async fn write(&mut self, data: BytesView) -> Result<(), Error> {
        self.write_dyn(data).await
    }
}

impl Read for Box<dyn DynRead + '_> {
    type Error = Error;

    async fn read(&mut self) -> Result<BytesBuf, Error> {
        (**self).read().await
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Error> {
        (**self).read_into(into).await
    }

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Error> {
        (**self).read_at_most_into(len, into).await
    }
}

impl Write for Box<dyn DynWrite + '_> {
    type Error = Error;

    #[inline]
    fn tx_allocator(&self) -> BufferAllocator {
        (**self).tx_allocator()
    }

    async fn write(&mut self, data: BytesView) -> Result<(), Error> {
        (**self).write(data).await
    }
}

impl Read for Box<dyn DynReadWrite + '_> {
    type Error = Error;

    async fn read(&mut self) -> Result<BytesBuf, Error> {
        (**self).read().await
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Error> {
        (**self).read_into(into).await
    }

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Error> {
        (**self).read_at_most_into(len, into).await
    }
}

impl Write for Box<dyn DynReadWrite + '_> {
    type Error = Error;

    #[inline]
    fn tx_allocator(&self) -> BufferAllocator {
        (**self).tx_allocator()
    }

    async fn write(&mut self, data: BytesView) -> Result<(), Error> {
        (**self).write(data).await
    }
}

// ============================================================================
// Layer 2: Zero-allocation steady-state reusable future slot
// ============================================================================

/// Capacity in bytes of the inline future storage inside [`ReusableFutureSlot`].
///
/// 128 bytes fits typical small-to-medium async I/O state machines directly
/// inside the boxed [`SlotAdapter`] with zero cold or steady-state heap
/// allocations and no extra pointer indirection. Larger futures spill to a
/// lazily allocated, reused heap buffer.
const INLINE_STORAGE_SIZE: usize = 128;

/// Alignment in bytes of the inline future storage inside [`ReusableFutureSlot`].
///
/// 16-byte alignment covers all standard scalar, pointer, `u128`, and common
/// SIMD/platform max-align requirements on 64-bit targets. Futures requiring
/// stricter alignment spill to the heap buffer.
const INLINE_STORAGE_ALIGN: usize = 16;

/// Aligned inline backing store for small futures inside [`ReusableFutureSlot`].
#[repr(C, align(16))]
struct InlineStorage([MaybeUninit<u8>; INLINE_STORAGE_SIZE]);

const _: () = {
    assert!(size_of::<InlineStorage>() == INLINE_STORAGE_SIZE);
    assert!(align_of::<InlineStorage>() == INLINE_STORAGE_ALIGN);
};

impl InlineStorage {
    const fn uninit() -> Self {
        Self([MaybeUninit::uninit(); INLINE_STORAGE_SIZE])
    }
}

/// Which backing region currently holds a live (or `mem::forget`-ed) future.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveStorage {
    /// No future is currently placed in inline or heap storage (including ZST futures, which occupy zero bytes).
    None,
    /// A future is active in `ReusableFutureSlot::inline`.
    Inline,
    /// A future is active in `ReusableFutureSlot::heap_ptr`.
    Heap,
}

/// Single-slot reusable future storage with an inline buffer for small futures
/// and a lazily grown, reused heap buffer for oversized futures.
///
/// Hosts one in-flight type-erased future at a time without reallocating on
/// subsequent calls. Small futures (`size <= 128`, `align <= 16`) live directly
/// inside the boxed [`SlotAdapter`] and never allocate from the heap.
struct ReusableFutureSlot {
    /// Inline storage wrapped in `UnsafeCell` so raw pointers into it preserve
    /// interior-mutability provenance under Tree Borrows (including if a prior
    /// inline future was `mem::forget`-ed and `self` is later accessed).
    inline: UnsafeCell<InlineStorage>,
    heap_ptr: Option<NonNull<u8>>,
    heap_layout: Layout,
    active: ActiveStorage,
    /// Permanently set if an inline-resident `SlotFuture` is `mem::forget`-ed
    /// without running `Drop`. Once poisoned, all subsequent futures spill to
    /// the heap buffer so the forgotten inline bytes are never overwritten.
    inline_poisoned: bool,
}

// SAFETY: Access requires `&mut ReusableFutureSlot` (exclusive ownership), so no
// concurrent thread access can occur. Any future placed in `inline` or `heap_ptr`
// is required to be `Send` by `ReusableFutureSlot::poll_or_place`.
unsafe impl Send for ReusableFutureSlot {}

impl Debug for ReusableFutureSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReusableFutureSlot")
            .field("inline_capacity", &INLINE_STORAGE_SIZE)
            .field("heap_capacity", &self.heap_layout.size())
            .field("active", &self.active)
            .field("inline_poisoned", &self.inline_poisoned)
            .finish_non_exhaustive()
    }
}

impl ReusableFutureSlot {
    const fn new() -> Self {
        Self {
            inline: UnsafeCell::new(InlineStorage::uninit()),
            heap_ptr: None,
            heap_layout: Layout::new::<()>(),
            active: ActiveStorage::None,
            inline_poisoned: false,
        }
    }

    const fn has_leaked_inline_future(&self) -> bool {
        self.inline_poisoned || matches!(self.active, ActiveStorage::Inline)
    }

    fn deallocate_inactive_heap(&mut self) {
        if self.active != ActiveStorage::Heap
            && let Some(ptr) = self.heap_ptr.take()
        {
            // SAFETY: `ptr` was allocated from `Global` with `self.heap_layout` and does
            // not host an active or forgotten future.
            unsafe { Global.deallocate(ptr, self.heap_layout) };
        }
    }

    #[inline]
    fn prepare_storage(&mut self, needed: Layout) -> (NonNull<u8>, ActiveStorage, &mut ActiveStorage) {
        match self.active {
            ActiveStorage::None => {}
            ActiveStorage::Inline => {
                // Defensive guard: a prior inline `SlotFuture` was `mem::forget`-ed without running `Drop`.
                // Poison inline storage permanently so subsequent calls spill to the heap and never
                // overwrite or alias the forgotten future's bytes.
                self.inline_poisoned = true;
                // #[gamma::skip(stmt.delete_assign, tag = "equivalent", reason = "Once inline_poisoned is set, has_leaked_inline_future() is permanently true and future calls never reuse inline storage.")]
                self.active = ActiveStorage::None;
            }
            ActiveStorage::Heap => {
                // Defensive guard: a prior heap `SlotFuture` was `mem::forget`-ed without running `Drop`.
                // Leak the old buffer instead of overwriting or aliasing the forgotten future.
                self.heap_ptr = None;
                self.heap_layout = Layout::new::<()>();
                self.active = ActiveStorage::None;
            }
        }

        let (storage, kind) = if needed.size() == 0 {
            let align = NonZeroUsize::new(needed.align()).expect("Layout alignment is always nonzero");
            (NonNull::without_provenance(align), ActiveStorage::None)
        } else if !self.inline_poisoned && needed.size() <= INLINE_STORAGE_SIZE && needed.align() <= INLINE_STORAGE_ALIGN {
            let p = NonNull::new((&raw mut self.inline).cast::<u8>()).expect("inline storage address is always non-null");
            (p, ActiveStorage::Inline)
        } else {
            // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "When heap_ptr is None, heap_layout is always Layout::new::<()>() (size 0), and needed.size() > 0 here so heap_layout.size() >= needed.size() is already false.")]
            let fits = self.heap_ptr.is_some() && self.heap_layout.size() >= needed.size() && self.heap_layout.align() >= needed.align();
            if !fits {
                self.grow(needed);
            }
            let p = self.heap_ptr.expect("slot heap storage ensured above");
            (p, ActiveStorage::Heap)
        };

        // Project `self.active` directly without re-borrowing `&mut self` (preserving
        // Stacked Borrows provenance of `storage` inside `self.inline`).
        (storage, kind, &mut self.active)
    }

    #[inline]
    fn poll_or_place<'a, F: Future + Send + 'a>(&'a mut self, fut: F, cx: &mut Context<'_>) -> PollOrSlot<'a, F::Output> {
        struct InPlaceGuard<F>(NonNull<F>);

        impl<F> Drop for InPlaceGuard<F> {
            #[inline]
            fn drop(&mut self) {
                // SAFETY: `self.0` holds an initialized `F` that has not yet been transferred to `SlotFuture`.
                unsafe { self.0.drop_in_place() };
            }
        }

        unsafe fn poll_erased<F: Future>(storage: NonNull<u8>, cx: &mut Context<'_>) -> Poll<F::Output> {
            // SAFETY: `storage` holds an exclusively owned, live `F` until `Drop`.
            let fut_mut = unsafe { storage.cast::<F>().as_mut() };
            // SAFETY: `fut_mut` lives at a stable address inside the boxed `SlotAdapter`'s
            // inline buffer or heap slot and is never moved out before `Drop`.
            let pinned = unsafe { Pin::new_unchecked(fut_mut) };
            pinned.poll(cx)
        }

        unsafe fn drop_erased<F>(storage: NonNull<u8>) {
            // SAFETY: `storage` holds a live `F`; dropped exactly once on `SlotFuture::drop`.
            unsafe { storage.cast::<F>().drop_in_place() };
        }

        let (storage, kind, active_slot) = self.prepare_storage(Layout::new::<F>());
        // SAFETY: `storage` is aligned to `>= align_of::<F>()` and provides `>= size_of::<F>()`
        // exclusively owned writable bytes (or a properly aligned non-null ZST pointer).
        unsafe { storage.cast::<F>().write(fut) };

        // Guard ensures `F` is dropped in place if `poll` returns `Ready` OR unwinds, with zero
        // indirect function-pointer calls on the synchronous-ready fast path.
        let guard = InPlaceGuard(storage.cast::<F>());
        // SAFETY: `storage` holds an exclusively owned, live `F` until `guard` drops.
        let fut_mut = unsafe { storage.cast::<F>().as_mut() };
        // SAFETY: `fut_mut` lives at a stable address inside `self.inline` or `self.heap_ptr`
        // and will not move before `drop_in_place`.
        let pinned = unsafe { Pin::new_unchecked(fut_mut) };
        let poll_res = pinned.poll(cx);
        match poll_res {
            Poll::Ready(out) => {
                drop(guard);
                PollOrSlot::Ready(out)
            }
            Poll::Pending => {
                mem::forget(guard);
                *active_slot = kind;
                PollOrSlot::Pending(SlotFuture {
                    storage,
                    poll_fn: poll_erased::<F>,
                    drop_fn: drop_erased::<F>,
                    active: active_slot,
                })
            }
        }
    }

    #[cold]
    #[cfg_attr(coverage_nightly, coverage(off))] // OOM cannot be triggered deterministically in tests.
    fn allocate_or_oom(layout: Layout) -> NonNull<u8> {
        Global.allocate(layout).unwrap_or_else(|_| handle_alloc_error(layout)).cast::<u8>()
    }

    #[cold]
    fn grow(&mut self, needed: Layout) {
        let new_size = self.heap_layout.size().max(needed.size());
        let new_align = self.heap_layout.align().max(needed.align());
        let new_layout = Layout::from_size_align(new_size, new_align).expect("future layout fits allocator bounds");
        if let Some(old_ptr) = self.heap_ptr.take() {
            debug_assert!(self.heap_layout.size() > 0, "live heap_ptr always has a non-zero layout");
            // SAFETY: `old_ptr` was allocated from `Global` with `self.heap_layout` and is inactive.
            unsafe { Global.deallocate(old_ptr, self.heap_layout) };
        }
        let mem = Self::allocate_or_oom(new_layout);
        self.heap_ptr = Some(mem);
        self.heap_layout = new_layout;
    }
}

impl Drop for ReusableFutureSlot {
    fn drop(&mut self) {
        self.deallocate_inactive_heap();
    }
}

/// Outcome of an optimistic monomorphized first poll in [`ReusableFutureSlot::poll_or_place`].
enum PollOrSlot<'a, Out> {
    Ready(Out),
    Pending(SlotFuture<'a, Out>),
}

/// Future living inside a `ReusableFutureSlot`.
///
/// Implements [`Future`] + [`Send`] + [`Unpin`], and drops the contained future
/// in place without freeing the underlying slot buffer.
struct SlotFuture<'a, Out> {
    storage: NonNull<u8>,
    poll_fn: unsafe fn(NonNull<u8>, &mut Context<'_>) -> Poll<Out>,
    drop_fn: unsafe fn(NonNull<u8>),
    active: &'a mut ActiveStorage,
}

// SAFETY: `ReusableFutureSlot::poll_or_place` requires `F: Send`, and `SlotFuture` has unique ownership.
unsafe impl<Out> Send for SlotFuture<'_, Out> {}

impl<Out> Unpin for SlotFuture<'_, Out> {}

impl<Out> Debug for SlotFuture<'_, Out> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlotFuture").finish_non_exhaustive()
    }
}

impl<Out> Future for SlotFuture<'_, Out> {
    type Output = Out;

    #[inline]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Out> {
        // SAFETY: `self.storage` holds a pinned, live `F` until `Drop`.
        unsafe { (self.poll_fn)(self.storage, cx) }
    }
}

impl<Out> Drop for SlotFuture<'_, Out> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: `self.storage` holds a live `F`; destroy it in place before marking inactive.
        unsafe { (self.drop_fn)(self.storage) };
        *self.active = ActiveStorage::None;
    }
}

trait SlotLifecycle {
    fn has_leaked_inline_future(&self) -> bool;
    fn deallocate_inactive_heap(&mut self);
}

trait SlotReadErased: SlotLifecycle + Send {
    fn poll_read_or_slot<'a>(&'a mut self, cx: &mut Context<'_>) -> PollOrSlot<'a, Result<BytesBuf, Error>>;
    fn poll_read_into_or_slot<'a>(
        &'a mut self,
        into: BytesBuf<BufferAllocator>,
        cx: &mut Context<'_>,
    ) -> PollOrSlot<'a, Result<(usize, BytesBuf<BufferAllocator>), Error>>;
    fn poll_read_at_most_into_or_slot<'a>(
        &'a mut self,
        len: usize,
        into: BytesBuf<BufferAllocator>,
        cx: &mut Context<'_>,
    ) -> PollOrSlot<'a, Result<(usize, BytesBuf<BufferAllocator>), Error>>;
}

trait SlotWriteErased: SlotLifecycle + Send {
    fn tx_allocator_erased(&self) -> BufferAllocator;
    fn poll_write_or_slot<'a>(&'a mut self, data: BytesView, cx: &mut Context<'_>) -> PollOrSlot<'a, Result<(), Error>>;
}

trait SlotStreamErased: SlotReadErased + SlotWriteErased {}
impl<T: SlotReadErased + SlotWriteErased + ?Sized> SlotStreamErased for T {}

/// Owns a boxed [`SlotAdapter`] and leaks it on drop if an inline-resident future
/// was `mem::forget`-ed, preserving Rust's [`Pin`] drop guarantee.
struct SlotBox<T: SlotLifecycle + ?Sized>(ManuallyDrop<Box<T>>);

impl<T: SlotLifecycle + ?Sized> SlotBox<T> {
    fn new(inner: Box<T>) -> Self {
        Self(ManuallyDrop::new(inner))
    }

    #[inline]
    fn get(&self) -> &T {
        self.0.as_ref()
    }

    #[inline]
    fn get_mut(&mut self) -> &mut T {
        self.0.as_mut()
    }
}

impl<T: SlotLifecycle + ?Sized> Drop for SlotBox<T> {
    fn drop(&mut self) {
        // SAFETY: `self.0` is never accessed again after `Drop::drop`.
        let mut inner = unsafe { ManuallyDrop::take(&mut self.0) };
        if inner.has_leaked_inline_future() {
            // Preserve Rust's `Pin` drop guarantee: an inline future was `mem::forget`-ed
            // without running `Drop`, so the boxed `SlotAdapter` holding its bytes must not
            // be deallocated. Free any inactive overflow heap buffer first.
            inner.deallocate_inactive_heap();
            mem::forget(inner);
        }
    }
}

struct MapErrFuture<F>(F);

impl<F, T, E> Future for MapErrFuture<F>
where
    F: Future<Output = Result<T, E>>,
    E: std::error::Error + Send + Sync + 'static,
{
    type Output = Result<T, Error>;

    #[inline]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // SAFETY: Structural pin projection to the sole field `self.0`.
        // `MapErrFuture` has no `Drop` impl, does not manually implement `Unpin`,
        // and never moves `self.0` after pinning.
        let inner = unsafe { self.map_unchecked_mut(|this| &mut this.0) };
        match inner.poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(val)) => Poll::Ready(Ok(val)),
            Poll::Ready(Err(err)) => Poll::Ready(Err(wrap_error(err))),
        }
    }
}

struct SlotAdapter<T> {
    inner: T,
    slot: ReusableFutureSlot,
}

impl<T> SlotLifecycle for SlotAdapter<T> {
    fn has_leaked_inline_future(&self) -> bool {
        self.slot.has_leaked_inline_future()
    }

    fn deallocate_inactive_heap(&mut self) {
        self.slot.deallocate_inactive_heap();
    }
}

impl<T: Read + Send> SlotReadErased for SlotAdapter<T> {
    #[inline]
    fn poll_read_or_slot<'a>(&'a mut self, cx: &mut Context<'_>) -> PollOrSlot<'a, Result<BytesBuf, Error>> {
        self.slot.poll_or_place(MapErrFuture(self.inner.read()), cx)
    }

    #[inline]
    fn poll_read_into_or_slot<'a>(
        &'a mut self,
        into: BytesBuf<BufferAllocator>,
        cx: &mut Context<'_>,
    ) -> PollOrSlot<'a, Result<(usize, BytesBuf<BufferAllocator>), Error>> {
        self.slot.poll_or_place(MapErrFuture(self.inner.read_into(into)), cx)
    }

    #[inline]
    fn poll_read_at_most_into_or_slot<'a>(
        &'a mut self,
        len: usize,
        into: BytesBuf<BufferAllocator>,
        cx: &mut Context<'_>,
    ) -> PollOrSlot<'a, Result<(usize, BytesBuf<BufferAllocator>), Error>> {
        self.slot.poll_or_place(MapErrFuture(self.inner.read_at_most_into(len, into)), cx)
    }
}

impl<T: Write + Send> SlotWriteErased for SlotAdapter<T> {
    #[inline]
    fn tx_allocator_erased(&self) -> BufferAllocator {
        self.inner.tx_allocator()
    }

    #[inline]
    fn poll_write_or_slot<'a>(&'a mut self, data: BytesView, cx: &mut Context<'_>) -> PollOrSlot<'a, Result<(), Error>> {
        self.slot.poll_or_place(MapErrFuture(self.inner.write(data)), cx)
    }
}

enum DynReadFuture<'a> {
    Start(Option<&'a mut dyn SlotReadErased>),
    Pending(SlotFuture<'a, Result<BytesBuf, Error>>),
}

impl Future for DynReadFuture<'_> {
    type Output = Result<BytesBuf, Error>;

    #[inline]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match this {
            Self::Start(slot) => {
                let inner = slot.take().expect("DynReadFuture polled after completion");
                match inner.poll_read_or_slot(cx) {
                    PollOrSlot::Ready(res) => Poll::Ready(res),
                    PollOrSlot::Pending(fut) => {
                        *this = Self::Pending(fut);
                        Poll::Pending
                    }
                }
            }
            Self::Pending(fut) => match Pin::new(fut).poll(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(res) => {
                    *this = Self::Start(None);
                    Poll::Ready(res)
                }
            },
        }
    }
}

#[expect(
    clippy::large_enum_variant,
    reason = "BytesBuf<A> must live inline in the future until first poll to avoid per-call heap allocation"
)]
enum DynReadIntoFuture<'a, A: Allocator + Clone + Send + 'static> {
    Start(Option<(&'a mut dyn SlotReadErased, BytesBuf<A>, Option<usize>)>),
    Pending {
        fut: SlotFuture<'a, Result<(usize, BytesBuf<BufferAllocator>), Error>>,
        alloc: Option<A>,
    },
}

impl<A: Allocator + Clone + Send + 'static> Unpin for DynReadIntoFuture<'_, A> {}

impl<A: Allocator + Clone + Send + 'static> Future for DynReadIntoFuture<'_, A> {
    type Output = Result<(usize, BytesBuf<A>), Error>;

    #[inline]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match this {
            Self::Start(slot) => {
                let (inner, into, max_len) = slot.take().expect("DynReadIntoFuture polled after completion");
                let (erased, alloc) = erase_buf(into);
                let outcome = match max_len {
                    None => inner.poll_read_into_or_slot(erased, cx),
                    Some(len) => inner.poll_read_at_most_into_or_slot(len, erased, cx),
                };
                match outcome {
                    PollOrSlot::Ready(res) => Poll::Ready(res.map(|(n, out)| (n, out.swap_allocator(alloc).0))),
                    PollOrSlot::Pending(fut) => {
                        *this = Self::Pending { fut, alloc: Some(alloc) };
                        Poll::Pending
                    }
                }
            }
            Self::Pending { fut, alloc } => match Pin::new(fut).poll(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(res) => {
                    let alloc = alloc.take().expect("allocator present until completion");
                    *this = Self::Start(None);
                    Poll::Ready(res.map(|(n, out)| (n, out.swap_allocator(alloc).0)))
                }
            },
        }
    }
}

enum DynWriteFuture<'a> {
    Start(Option<(&'a mut dyn SlotWriteErased, BytesView)>),
    Pending(SlotFuture<'a, Result<(), Error>>),
}

impl Future for DynWriteFuture<'_> {
    type Output = Result<(), Error>;

    #[inline]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match this {
            Self::Start(slot) => {
                let (inner, data) = slot.take().expect("DynWriteFuture polled after completion");
                match inner.poll_write_or_slot(data, cx) {
                    PollOrSlot::Ready(res) => Poll::Ready(res),
                    PollOrSlot::Pending(fut) => {
                        *this = Self::Pending(fut);
                        Poll::Pending
                    }
                }
            }
            Self::Pending(fut) => match Pin::new(fut).poll(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(res) => {
                    *this = Self::Start(None);
                    Poll::Ready(res)
                }
            },
        }
    }
}

/// Owned, type-erased [`Read`] handle with pooled future slot.
///
/// Reuses one internal future slot so steady-state reads perform zero heap allocations.
pub struct DynReader {
    inner: SlotBox<dyn SlotReadErased>,
}

impl Debug for DynReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DynReader").finish_non_exhaustive()
    }
}

impl DynReader {
    /// Wraps any `Read + Send + 'static` in a [`DynReader`].
    #[must_use]
    pub fn new<R: Read + Send + 'static>(reader: R) -> Self {
        Self {
            inner: SlotBox::new(Box::new(SlotAdapter {
                inner: reader,
                slot: ReusableFutureSlot::new(),
            })),
        }
    }
}

impl Read for DynReader {
    type Error = Error;

    #[inline]
    fn read(&mut self) -> impl Future<Output = Result<BytesBuf, Error>> + Send {
        DynReadFuture::Start(Some(self.inner.get_mut()))
    }

    #[inline]
    fn read_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Error>> + Send {
        DynReadIntoFuture::Start(Some((self.inner.get_mut(), into, None)))
    }

    #[inline]
    fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Error>> + Send {
        DynReadIntoFuture::Start(Some((self.inner.get_mut(), into, Some(len))))
    }
}

/// Owned, type-erased [`Write`] handle with pooled future slot.
///
/// Reuses one internal future slot so steady-state writes perform zero heap allocations.
pub struct DynWriter {
    inner: SlotBox<dyn SlotWriteErased>,
}

impl Debug for DynWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DynWriter").finish_non_exhaustive()
    }
}

impl DynWriter {
    /// Wraps any `Write + Send + 'static` in a [`DynWriter`].
    #[must_use]
    pub fn new<W: Write + Send + 'static>(writer: W) -> Self {
        Self {
            inner: SlotBox::new(Box::new(SlotAdapter {
                inner: writer,
                slot: ReusableFutureSlot::new(),
            })),
        }
    }
}

impl Write for DynWriter {
    type Error = Error;

    #[inline]
    fn tx_allocator(&self) -> BufferAllocator {
        self.inner.get().tx_allocator_erased()
    }

    #[inline]
    fn write(&mut self, data: BytesView) -> impl Future<Output = Result<(), Error>> + Send {
        DynWriteFuture::Start(Some((self.inner.get_mut(), data)))
    }
}

/// Owned, type-erased [`Read`] + [`Write`] stream handle.
///
/// Reuses one internal future slot for zero steady-state per-op heap allocations.
/// Ideal for runtime-selected transports (such as plain TCP vs TLS streams stored
/// in a homogeneous collection or returned from a connector).
pub struct DynStream {
    inner: SlotBox<dyn SlotStreamErased>,
}

impl Debug for DynStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DynStream").finish_non_exhaustive()
    }
}

impl DynStream {
    /// Wraps any `Read + Write + Send + 'static` in a [`DynStream`].
    #[must_use]
    pub fn new<S: Read + Write + Send + 'static>(stream: S) -> Self {
        Self {
            inner: SlotBox::new(Box::new(SlotAdapter {
                inner: stream,
                slot: ReusableFutureSlot::new(),
            })),
        }
    }
}

impl Read for DynStream {
    type Error = Error;

    #[inline]
    fn read(&mut self) -> impl Future<Output = Result<BytesBuf, Error>> + Send {
        DynReadFuture::Start(Some(self.inner.get_mut()))
    }

    #[inline]
    fn read_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Error>> + Send {
        DynReadIntoFuture::Start(Some((self.inner.get_mut(), into, None)))
    }

    #[inline]
    fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Error>> + Send {
        DynReadIntoFuture::Start(Some((self.inner.get_mut(), into, Some(len))))
    }
}

impl Write for DynStream {
    type Error = Error;

    #[inline]
    fn tx_allocator(&self) -> BufferAllocator {
        self.inner.get().tx_allocator_erased()
    }

    #[inline]
    fn write(&mut self, data: BytesView) -> impl Future<Output = Result<(), Error>> + Send {
        DynWriteFuture::Start(Some((self.inner.get_mut(), data)))
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::task::Waker;

    use super::*;

    struct ZstPending;

    impl Future for ZstPending {
        type Output = Infallible;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
            Poll::Pending
        }
    }

    #[test]
    fn internal_slot_and_future_debug_format() {
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut slot = ReusableFutureSlot::new();
        assert!(format!("{slot:?}").contains("ReusableFutureSlot"));

        let debug_text = match slot.poll_or_place(ZstPending, &mut cx) {
            PollOrSlot::Pending(mut fut) => {
                assert_eq!(Pin::new(&mut fut).poll(&mut cx), Poll::Pending);
                format!("{fut:?}")
            }
            PollOrSlot::Ready(never) => match never {},
        };
        assert!(debug_text.contains("SlotFuture"));
    }
}
