// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Dynamic dispatch (`dyn`) support for [`Read`] and [`Write`].
//!
//! Because [`Read`] and [`Write`] use `async fn` (RPITIT) and `Read` is generic
//! over the buffer's [`Allocator`](std::alloc::Allocator), they are not directly
//! dyn-compatible. This module provides two complementary dynamic-dispatch layers,
//! both working seamlessly with every existing [`Read`]/[`Write`] implementation
//! without modifying backend traits:
//!
//! 1. **Trait objects with boxed futures ([`DynRead`], [`DynWrite`], [`DynReadWrite`])**:
//!    Blanket-implemented for all `T: Read + Send`, `T: Write + Send`, and
//!    `T: Read + Write + Send`. Supports Rust trait upcasting (`&mut dyn DynReadWrite`
//!    coerces to `&mut dyn DynRead` or `&mut dyn DynWrite`). Each async call allocates
//!    one `Pin<Box<dyn Future>>` (~3–8 ns under `rallocator::Snmalloc`, ~30–60 ns under
//!    `System`).
//! 2. **Zero-allocation steady-state dynamic handles ([`DynReader`], [`DynWriter`],
//!    [`DynStream`])**:
//!    Stores a per-handle [`ReusableFutureSlot`] alongside the type-erased concrete
//!    stream. Because `&mut self` guarantees at most one in-flight operation per handle,
//!    all calls after the first reuse the same future storage slot with **zero heap
//!    allocations per I/O operation**.
//!
//! Both layers implement [`Read`] and [`Write`] directly (supporting any `BytesBuf<A>`
//! via zero-copy, zero-allocation [`BytesBuf::swap_allocator`]), so a `DynStream` or
//! `Box<dyn DynReadWrite>` can be passed to any generic `impl Read + Write` consumer.

use std::alloc::{Allocator, Global, Layout, handle_alloc_error};
use std::any::Any;
use std::fmt::{self, Debug};
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::ptr::NonNull;
use std::task::{Context, Poll};

use bytesbuf::{BytesBuf, BytesView};

use crate::{Error, Read, Write};

/// Boxed `Send` future returned by [`DynRead`] and [`DynWrite`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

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
pub trait DynRead: Debug + Send {
    /// Dynamically dispatched equivalent of [`Read::read_at_most_into`].
    fn read_at_most_into_dyn(&mut self, len: usize, into: BytesBuf) -> BoxFuture<'_, Result<(usize, BytesBuf), Error>>;

    /// Dynamically dispatched equivalent of [`Read::read_more_into`].
    fn read_more_into_dyn(&mut self, into: BytesBuf) -> BoxFuture<'_, Result<(usize, BytesBuf), Error>>;

    /// Dynamically dispatched equivalent of [`Read::read_any`].
    fn read_any_dyn(&mut self) -> BoxFuture<'_, Result<BytesBuf, Error>>;
}

/// Dyn-compatible counterpart to [`Write`].
///
/// Returns boxed futures and erases the concrete error type into [`crate::Error`].
/// Automatically implemented for every `T: Write + Send`.
pub trait DynWrite: Debug + Send {
    /// Dynamically dispatched equivalent of [`Write::write`].
    fn write_dyn(&mut self, data: BytesView) -> BoxFuture<'_, Result<(), Error>>;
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
    fn read_at_most_into_dyn(&mut self, len: usize, into: BytesBuf) -> BoxFuture<'_, Result<(usize, BytesBuf), Error>> {
        Box::pin(async move { self.read_at_most_into(len, into).await.map_err(wrap_error) })
    }

    #[inline]
    fn read_more_into_dyn(&mut self, into: BytesBuf) -> BoxFuture<'_, Result<(usize, BytesBuf), Error>> {
        Box::pin(async move { self.read_more_into(into).await.map_err(wrap_error) })
    }

    #[inline]
    fn read_any_dyn(&mut self) -> BoxFuture<'_, Result<BytesBuf, Error>> {
        Box::pin(async move { self.read_any().await.map_err(wrap_error) })
    }
}

impl<T: Write + Send> DynWrite for T {
    #[inline]
    fn write_dyn(&mut self, data: BytesView) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move { self.write(data).await.map_err(wrap_error) })
    }
}

impl Read for dyn DynRead + '_ {
    type Error = Error;

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = into.swap_allocator(Global);
        let (n, out) = self.read_at_most_into_dyn(len, erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = into.swap_allocator(Global);
        let (n, out) = self.read_more_into_dyn(erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Error> {
        self.read_any_dyn().await
    }
}

impl Write for dyn DynWrite + '_ {
    type Error = Error;

    async fn write(&mut self, data: BytesView) -> Result<(), Error> {
        self.write_dyn(data).await
    }
}

impl Read for dyn DynReadWrite + '_ {
    type Error = Error;

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = into.swap_allocator(Global);
        let (n, out) = self.read_at_most_into_dyn(len, erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = into.swap_allocator(Global);
        let (n, out) = self.read_more_into_dyn(erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Error> {
        self.read_any_dyn().await
    }
}

impl Write for dyn DynReadWrite + '_ {
    type Error = Error;

    async fn write(&mut self, data: BytesView) -> Result<(), Error> {
        self.write_dyn(data).await
    }
}

impl Read for Box<dyn DynRead + '_> {
    type Error = Error;

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Error> {
        (**self).read_at_most_into(len, into).await
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Error> {
        (**self).read_more_into(into).await
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Error> {
        (**self).read_any().await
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

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Error> {
        (**self).read_at_most_into(len, into).await
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Error> {
        (**self).read_more_into(into).await
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Error> {
        (**self).read_any().await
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

/// Single-slot reusable heap buffer that hosts one in-flight type-erased future
/// at a time without reallocating on subsequent calls.
struct ReusableFutureSlot {
    ptr: Option<NonNull<u8>>,
    layout: Layout,
    active: bool,
}

// SAFETY: Access requires `&mut ReusableFutureSlot` (exclusive ownership), so no
// concurrent thread access can occur.
unsafe impl Send for ReusableFutureSlot {}

impl Debug for ReusableFutureSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReusableFutureSlot")
            .field("capacity", &self.layout.size())
            .field("active", &self.active)
            .finish_non_exhaustive()
    }
}

impl ReusableFutureSlot {
    const fn new() -> Self {
        Self {
            ptr: None,
            layout: Layout::new::<()>(),
            active: false,
        }
    }

    #[inline]
    fn place<'a, F: Future + Send + 'a>(&'a mut self, fut: F) -> SlotFuture<'a, F::Output> {
        unsafe fn poll_erased<F: Future>(storage: NonNull<u8>, cx: &mut Context<'_>) -> Poll<F::Output> {
            // SAFETY: `storage` holds an exclusively owned, live `F` until `Drop`.
            let fut_mut = unsafe { storage.cast::<F>().as_mut() };
            // SAFETY: `fut_mut` lives in a pinned slot and is never moved out.
            let pinned = unsafe { Pin::new_unchecked(fut_mut) };
            pinned.poll(cx)
        }

        unsafe fn drop_erased<F>(storage: NonNull<u8>) {
            // SAFETY: `storage` holds a live `F`; dropped exactly once on `SlotFuture::drop`.
            unsafe { storage.cast::<F>().drop_in_place() };
        }

        if self.active {
            // Defensive guard: a prior `SlotFuture` was `mem::forget`-ed without running `Drop`.
            // Leak the old buffer instead of overwriting or aliasing the forgotten future.
            self.ptr = None;
            self.layout = Layout::new::<()>();
            self.active = false;
        }

        let needed = Layout::new::<F>();
        let storage = if needed.size() == 0 {
            let align = NonZeroUsize::new(needed.align()).expect("Layout alignment is always nonzero");
            let p = NonNull::without_provenance(align);
            // SAFETY: Writing a ZST `F` to a properly aligned non-null pointer is valid.
            unsafe { p.cast::<F>().write(fut) };
            p
        } else {
            let fits = self.ptr.is_some() && self.layout.size() >= needed.size() && self.layout.align() >= needed.align();
            if !fits {
                self.grow(needed);
            }
            let p = self.ptr.expect("slot storage ensured above");
            // SAFETY: `p` is aligned to `>= align_of::<F>()` and owns `>= size_of::<F>()` writable bytes.
            unsafe { p.cast::<F>().write(fut) };
            p
        };

        self.active = true;

        SlotFuture {
            storage,
            poll_fn: poll_erased::<F>,
            drop_fn: drop_erased::<F>,
            active: &mut self.active,
        }
    }

    #[cold]
    fn grow(&mut self, needed: Layout) {
        if let Some(old_ptr) = self.ptr.take() {
            // SAFETY: `old_ptr` was allocated from `Global` with `self.layout` and is inactive.
            unsafe { Global.deallocate(old_ptr, self.layout) };
        }
        let new_size = self.layout.size().max(needed.size());
        let new_align = self.layout.align().max(needed.align());
        let new_layout = Layout::from_size_align(new_size, new_align).expect("future layout fits allocator bounds");
        let mem = Global
            .allocate(new_layout)
            .unwrap_or_else(|_| handle_alloc_error(new_layout))
            .cast::<u8>();
        self.ptr = Some(mem);
        self.layout = new_layout;
    }
}

impl Drop for ReusableFutureSlot {
    fn drop(&mut self) {
        if !self.active
            && let Some(ptr) = self.ptr.take()
        {
            // SAFETY: Inactive slot buffer was allocated from `Global` with `self.layout`.
            unsafe { Global.deallocate(ptr, self.layout) };
        }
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
    active: &'a mut bool,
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
        *self.active = false;
    }
}

trait SlotReadErased: Debug + Send {
    fn read_at_most_into_slot(&mut self, len: usize, into: BytesBuf) -> SlotFuture<'_, Result<(usize, BytesBuf), Error>>;
    fn read_more_into_slot(&mut self, into: BytesBuf) -> SlotFuture<'_, Result<(usize, BytesBuf), Error>>;
    fn read_any_slot(&mut self) -> SlotFuture<'_, Result<BytesBuf, Error>>;
}

trait SlotWriteErased: Debug + Send {
    fn write_slot(&mut self, data: BytesView) -> SlotFuture<'_, Result<(), Error>>;
}

trait SlotStreamErased: SlotReadErased + SlotWriteErased {}
impl<T: SlotReadErased + SlotWriteErased + ?Sized> SlotStreamErased for T {}

struct SlotAdapter<T> {
    inner: T,
    slot: ReusableFutureSlot,
}

impl<T: Debug> Debug for SlotAdapter<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlotAdapter").field("inner", &self.inner).finish_non_exhaustive()
    }
}

impl<T: Read + Send> SlotReadErased for SlotAdapter<T> {
    #[inline]
    fn read_at_most_into_slot(&mut self, len: usize, into: BytesBuf) -> SlotFuture<'_, Result<(usize, BytesBuf), Error>> {
        let inner = &mut self.inner;
        self.slot
            .place(async move { inner.read_at_most_into(len, into).await.map_err(wrap_error) })
    }

    #[inline]
    fn read_more_into_slot(&mut self, into: BytesBuf) -> SlotFuture<'_, Result<(usize, BytesBuf), Error>> {
        let inner = &mut self.inner;
        self.slot.place(async move { inner.read_more_into(into).await.map_err(wrap_error) })
    }

    #[inline]
    fn read_any_slot(&mut self) -> SlotFuture<'_, Result<BytesBuf, Error>> {
        let inner = &mut self.inner;
        self.slot.place(async move { inner.read_any().await.map_err(wrap_error) })
    }
}

impl<T: Write + Send> SlotWriteErased for SlotAdapter<T> {
    #[inline]
    fn write_slot(&mut self, data: BytesView) -> SlotFuture<'_, Result<(), Error>> {
        let inner = &mut self.inner;
        self.slot.place(async move { inner.write(data).await.map_err(wrap_error) })
    }
}

/// Owned, type-erased [`Read`] handle with pooled future slot.
///
/// Reuses one internal future slot so steady-state reads perform zero heap allocations.
#[derive(Debug)]
pub struct DynReader {
    inner: Box<dyn SlotReadErased>,
}

impl DynReader {
    /// Wraps any `Read + Send + 'static` in a [`DynReader`].
    #[must_use]
    pub fn new<R: Read + Send + 'static>(reader: R) -> Self {
        Self {
            inner: Box::new(SlotAdapter {
                inner: reader,
                slot: ReusableFutureSlot::new(),
            }),
        }
    }
}

impl Read for DynReader {
    type Error = Error;

    #[inline]
    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = into.swap_allocator(Global);
        let (n, out) = self.inner.read_at_most_into_slot(len, erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }

    #[inline]
    async fn read_more_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = into.swap_allocator(Global);
        let (n, out) = self.inner.read_more_into_slot(erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }

    #[inline]
    async fn read_any(&mut self) -> Result<BytesBuf, Error> {
        self.inner.read_any_slot().await
    }
}

/// Owned, type-erased [`Write`] handle with pooled future slot.
///
/// Reuses one internal future slot so steady-state writes perform zero heap allocations.
#[derive(Debug)]
pub struct DynWriter {
    inner: Box<dyn SlotWriteErased>,
}

impl DynWriter {
    /// Wraps any `Write + Send + 'static` in a [`DynWriter`].
    #[must_use]
    pub fn new<W: Write + Send + 'static>(writer: W) -> Self {
        Self {
            inner: Box::new(SlotAdapter {
                inner: writer,
                slot: ReusableFutureSlot::new(),
            }),
        }
    }
}

impl Write for DynWriter {
    type Error = Error;

    #[inline]
    async fn write(&mut self, data: BytesView) -> Result<(), Error> {
        self.inner.write_slot(data).await
    }
}

/// Owned, type-erased [`Read`] + [`Write`] stream handle.
///
/// Reuses one internal future slot for zero steady-state per-op heap allocations.
/// Ideal for runtime-selected transports (such as plain TCP vs TLS streams stored
/// in a homogeneous collection or returned from a connector).
#[derive(Debug)]
pub struct DynStream {
    inner: Box<dyn SlotStreamErased>,
}

impl DynStream {
    /// Wraps any `Read + Write + Send + 'static` in a [`DynStream`].
    #[must_use]
    pub fn new<S: Read + Write + Send + 'static>(stream: S) -> Self {
        Self {
            inner: Box::new(SlotAdapter {
                inner: stream,
                slot: ReusableFutureSlot::new(),
            }),
        }
    }
}

impl Read for DynStream {
    type Error = Error;

    #[inline]
    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = into.swap_allocator(Global);
        let (n, out) = self.inner.read_at_most_into_slot(len, erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }

    #[inline]
    async fn read_more_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Error> {
        let (erased, alloc) = into.swap_allocator(Global);
        let (n, out) = self.inner.read_more_into_slot(erased).await?;
        Ok((n, out.swap_allocator(alloc).0))
    }

    #[inline]
    async fn read_any(&mut self) -> Result<BytesBuf, Error> {
        self.inner.read_any_slot().await
    }
}

impl Write for DynStream {
    type Error = Error;

    #[inline]
    async fn write(&mut self, data: BytesView) -> Result<(), Error> {
        self.inner.write_slot(data).await
    }
}
