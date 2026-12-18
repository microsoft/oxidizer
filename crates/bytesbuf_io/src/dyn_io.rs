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

use std::alloc::{Allocator, Global, Layout, handle_alloc_error};
use std::any::Any;
use std::cell::UnsafeCell;
use std::fmt::{self, Debug};
use std::mem::{self, ManuallyDrop, MaybeUninit};
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::ptr::NonNull;
use std::task::{Context, Poll};

use bytesbuf::{BytesBuf, BytesView};

use crate::{Error, Read, Write};

#[inline]
fn wrap_error<E: std::error::Error + Send + Sync + 'static>(err: E) -> Error {
    let any: &dyn Any = &err;
    if any.is::<Error>() {
        // Avoid double-wrapping when `E` is already `bytesbuf_io::Error`.
        let boxed: Box<dyn Any> = Box::new(err);
        return *boxed.downcast::<Error>().expect("checked type match above");
    }
    Error::caused_by(err)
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
    fn read_into_dyn(&mut self, into: BytesBuf) -> Pin<Box<dyn Future<Output = Result<(usize, BytesBuf), Error>> + Send + '_>>;

    /// Dynamically dispatched equivalent of [`Read::read_at_most_into`].
    #[expect(clippy::type_complexity, reason = "explicit boxed future avoids exporting a BoxFuture alias")]
    fn read_at_most_into_dyn(
        &mut self,
        len: usize,
        into: BytesBuf,
    ) -> Pin<Box<dyn Future<Output = Result<(usize, BytesBuf), Error>> + Send + '_>>;
}

/// Dyn-compatible counterpart to [`Write`].
///
/// Returns boxed futures and erases the concrete error type into [`crate::Error`].
/// Automatically implemented for every `T: Write + Send`.
pub trait DynWrite: Send {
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
    fn read_into_dyn(&mut self, into: BytesBuf) -> Pin<Box<dyn Future<Output = Result<(usize, BytesBuf), Error>> + Send + '_>> {
        Box::pin(async move { self.read_into(into).await.map_err(wrap_error) })
    }

    #[inline]
    fn read_at_most_into_dyn(
        &mut self,
        len: usize,
        into: BytesBuf,
    ) -> Pin<Box<dyn Future<Output = Result<(usize, BytesBuf), Error>> + Send + '_>> {
        Box::pin(async move { self.read_at_most_into(len, into).await.map_err(wrap_error) })
    }
}

impl<T: Write + Send> DynWrite for T {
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
        let (erased, alloc) = into.swap_allocator(Global);
        let (n, out) = self.read_into_dyn(erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = into.swap_allocator(Global);
        let (n, out) = self.read_at_most_into_dyn(len, erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }
}

impl Write for DynWriteObj<'_> {
    type Error = Error;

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
        let (erased, alloc) = into.swap_allocator(Global);
        let (n, out) = self.read_into_dyn(erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = into.swap_allocator(Global);
        let (n, out) = self.read_at_most_into_dyn(len, erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }
}

impl Write for DynReadWriteObj<'_> {
    type Error = Error;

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
    /// No future is currently placed in the slot.
    None,
    /// A zero-sized future is active (occupies neither inline nor heap storage).
    Zst,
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
// is required to be `Send` by `ReusableFutureSlot::place`.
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
            self.heap_layout = Layout::new::<()>();
        }
    }

    #[inline]
    fn place<'a, F: Future + Send + 'a>(&'a mut self, fut: F) -> SlotFuture<'a, F::Output> {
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

        match self.active {
            ActiveStorage::None => {}
            ActiveStorage::Zst => {
                // Defensive guard: a prior ZST `SlotFuture` was `mem::forget`-ed; no buffer was occupied.
                self.active = ActiveStorage::None;
            }
            ActiveStorage::Inline => {
                // Defensive guard: a prior inline `SlotFuture` was `mem::forget`-ed without running `Drop`.
                // Poison inline storage permanently so subsequent calls spill to the heap and never
                // overwrite or alias the forgotten future's bytes.
                self.inline_poisoned = true;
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

        let needed = Layout::new::<F>();
        let storage = if needed.size() == 0 {
            self.active = ActiveStorage::Zst;
            let align = NonZeroUsize::new(needed.align()).expect("Layout alignment is always nonzero");
            let p = NonNull::without_provenance(align);
            // SAFETY: Writing a ZST `F` to a properly aligned non-null pointer is valid.
            unsafe { p.cast::<F>().write(fut) };
            p
        } else if !self.inline_poisoned && needed.size() <= INLINE_STORAGE_SIZE && needed.align() <= INLINE_STORAGE_ALIGN {
            // Update `self.active` before deriving the raw pointer into `self.inline` so no
            // whole-struct `&mut self` accesses occur after `p` is created.
            self.active = ActiveStorage::Inline;
            let p = NonNull::new((&raw mut self.inline).cast::<u8>()).expect("inline storage address is always non-null");
            // SAFETY: `p` points to `self.inline`, which is aligned to `INLINE_STORAGE_ALIGN >= needed.align()`
            // and provides `INLINE_STORAGE_SIZE >= needed.size()` exclusively owned writable bytes
            // for the lifetime `'a` of the returned `SlotFuture`.
            unsafe { p.cast::<F>().write(fut) };
            p
        } else {
            let fits = self.heap_ptr.is_some() && self.heap_layout.size() >= needed.size() && self.heap_layout.align() >= needed.align();
            if !fits {
                self.grow(needed);
            }
            self.active = ActiveStorage::Heap;
            let p = self.heap_ptr.expect("slot heap storage ensured above");
            // SAFETY: `p` is aligned to `>= align_of::<F>()` and owns `>= size_of::<F>()` writable bytes.
            unsafe { p.cast::<F>().write(fut) };
            p
        };

        SlotFuture {
            storage,
            poll_fn: poll_erased::<F>,
            drop_fn: drop_erased::<F>,
            active: &mut self.active,
        }
    }

    #[cold]
    fn grow(&mut self, needed: Layout) {
        let new_size = self.heap_layout.size().max(needed.size());
        let new_align = self.heap_layout.align().max(needed.align());
        let new_layout = Layout::from_size_align(new_size, new_align).expect("future layout fits allocator bounds");
        if let Some(old_ptr) = self.heap_ptr.take() {
            // SAFETY: `old_ptr` was allocated from `Global` with `self.heap_layout` and is inactive.
            unsafe { Global.deallocate(old_ptr, self.heap_layout) };
            self.heap_layout = Layout::new::<()>();
        }
        let mem = Global
            .allocate(new_layout)
            .unwrap_or_else(|_| handle_alloc_error(new_layout))
            .cast::<u8>();
        self.heap_ptr = Some(mem);
        self.heap_layout = new_layout;
    }
}

impl Drop for ReusableFutureSlot {
    fn drop(&mut self) {
        self.deallocate_inactive_heap();
    }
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

// SAFETY: `ReusableFutureSlot::place` requires `F: Send`, and `SlotFuture` has unique ownership.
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
    fn read_slot(&mut self) -> SlotFuture<'_, Result<BytesBuf, Error>>;
    fn read_into_slot(&mut self, into: BytesBuf) -> SlotFuture<'_, Result<(usize, BytesBuf), Error>>;
    fn read_at_most_into_slot(&mut self, len: usize, into: BytesBuf) -> SlotFuture<'_, Result<(usize, BytesBuf), Error>>;
}

trait SlotWriteErased: SlotLifecycle + Send {
    fn write_slot(&mut self, data: BytesView) -> SlotFuture<'_, Result<(), Error>>;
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
    fn read_slot(&mut self) -> SlotFuture<'_, Result<BytesBuf, Error>> {
        self.slot.place(MapErrFuture(self.inner.read()))
    }

    #[inline]
    fn read_into_slot(&mut self, into: BytesBuf) -> SlotFuture<'_, Result<(usize, BytesBuf), Error>> {
        self.slot.place(MapErrFuture(self.inner.read_into(into)))
    }

    #[inline]
    fn read_at_most_into_slot(&mut self, len: usize, into: BytesBuf) -> SlotFuture<'_, Result<(usize, BytesBuf), Error>> {
        self.slot.place(MapErrFuture(self.inner.read_at_most_into(len, into)))
    }
}

impl<T: Write + Send> SlotWriteErased for SlotAdapter<T> {
    #[inline]
    fn write_slot(&mut self, data: BytesView) -> SlotFuture<'_, Result<(), Error>> {
        self.slot.place(MapErrFuture(self.inner.write(data)))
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
    async fn read(&mut self) -> Result<BytesBuf, Error> {
        self.inner.get_mut().read_slot().await
    }

    #[inline]
    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = into.swap_allocator(Global);
        let (n, out) = self.inner.get_mut().read_into_slot(erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }

    #[inline]
    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = into.swap_allocator(Global);
        let (n, out) = self.inner.get_mut().read_at_most_into_slot(len, erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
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
    async fn write(&mut self, data: BytesView) -> Result<(), Error> {
        self.inner.get_mut().write_slot(data).await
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
    async fn read(&mut self) -> Result<BytesBuf, Error> {
        self.inner.get_mut().read_slot().await
    }

    #[inline]
    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = into.swap_allocator(Global);
        let (n, out) = self.inner.get_mut().read_into_slot(erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }

    #[inline]
    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = into.swap_allocator(Global);
        let (n, out) = self.inner.get_mut().read_at_most_into_slot(len, erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }
}

impl Write for DynStream {
    type Error = Error;

    #[inline]
    async fn write(&mut self, data: BytesView) -> Result<(), Error> {
        self.inner.get_mut().write_slot(data).await
    }
}

#[cfg(test)]
mod tests {
    use std::task::Waker;

    use super::*;

    struct ZstReady;

    impl Future for ZstReady {
        type Output = usize;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
            Poll::Ready(42)
        }
    }

    #[test]
    fn zst_future_and_forget_do_not_occupy_or_poison_storage() {
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut slot = ReusableFutureSlot::new();

        {
            let mut fut = slot.place(ZstReady);
            assert!(format!("{fut:?}").contains("SlotFuture"));
            assert_eq!(Pin::new(&mut fut).poll(&mut cx), Poll::Ready(42));
        }

        // Forgetting a ZST future neither leaks heap memory nor poisons inline storage.
        let fut = slot.place(ZstReady);
        mem::forget(fut);
        assert!(!slot.has_leaked_inline_future());

        let mut next = slot.place(async { 7_u64 });
        assert_eq!(Pin::new(&mut next).poll(&mut cx), Poll::Ready(7));
        drop(next);

        assert!(!slot.has_leaked_inline_future());
        assert!(format!("{slot:?}").contains("ReusableFutureSlot"));
    }
}
