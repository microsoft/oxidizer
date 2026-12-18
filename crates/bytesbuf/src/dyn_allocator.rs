// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Type-erased [`Allocator`] handle for non-generic library builder boundaries.

use core::any::{Any, TypeId};
use core::fmt;
use core::ptr::NonNull;
use std_alloc::alloc::{AllocError, Allocator, Global, Layout};
use std_alloc::sync::Arc;

/// A cheap-to-clone, type-erased [`Allocator`] handle (16 bytes).
///
/// Use `DynAllocator` only at non-generic library builder boundaries (such as
/// HTTP body builders or codec resource pools) where exposing a generic `A`
/// parameter on public types is undesirable. Prefer concrete allocator types
/// (such as [`Global`]) everywhere else.
///
/// The [`Global`](Self::global) / [`Default`] variant performs zero heap
/// allocations and dispatches directly to [`Global`].
#[derive(Clone)]
pub struct DynAllocator {
    inner: Inner,
}

#[derive(Clone)]
enum Inner {
    Global,
    Shared(Arc<dyn Allocator + Send + Sync + 'static>),
}

const _: () = assert!(core::mem::size_of::<DynAllocator>() == 16);

impl Default for DynAllocator {
    #[inline]
    fn default() -> Self {
        Self::global()
    }
}

impl fmt::Debug for DynAllocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.inner {
            Inner::Global => f.write_str("DynAllocator::Global"),
            Inner::Shared(_) => f.write_str("DynAllocator::Shared(..)"),
        }
    }
}

impl DynAllocator {
    /// Creates a `DynAllocator` backed by [`Global`] without heap allocation.
    #[must_use]
    #[inline]
    pub const fn global() -> Self {
        Self { inner: Inner::Global }
    }

    /// Wraps any `Allocator + Send + Sync + 'static` into a `DynAllocator`.
    ///
    /// Passing [`Global`] produces [`Self::global()`] with zero heap allocation;
    /// passing an existing [`DynAllocator`] returns it directly without double-wrapping.
    #[must_use]
    pub fn new<A: Allocator + Send + Sync + 'static>(alloc: A) -> Self {
        if TypeId::of::<A>() == TypeId::of::<Global>() {
            return Self::global();
        }
        if let Some(existing) = (&alloc as &dyn Any).downcast_ref::<Self>() {
            return existing.clone();
        }
        Self {
            inner: Inner::Shared(Arc::new(alloc)),
        }
    }

    /// Wraps an already-`Arc`-ed allocator without an additional heap allocation.
    #[must_use]
    pub fn from_arc(alloc: Arc<dyn Allocator + Send + Sync + 'static>) -> Self {
        Self {
            inner: Inner::Shared(alloc),
        }
    }

    /// Returns `true` if this handle is the zero-allocation [`Global`] variant.
    #[must_use]
    #[inline]
    pub const fn is_global(&self) -> bool {
        matches!(self.inner, Inner::Global)
    }
}

// SAFETY: Delegates all operations directly to either `Global` or an `Arc<dyn Allocator + Send + Sync>`,
// both of which satisfy `Allocator` across clones.
unsafe impl Allocator for DynAllocator {
    #[inline]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        match &self.inner {
            Inner::Global => Global.allocate(layout),
            Inner::Shared(alloc) => alloc.allocate(layout),
        }
    }

    #[inline]
    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        match &self.inner {
            Inner::Global => Global.allocate_zeroed(layout),
            Inner::Shared(alloc) => alloc.allocate_zeroed(layout),
        }
    }

    #[inline]
    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        match &self.inner {
            // SAFETY: Forwarding caller contract to `Global`.
            Inner::Global => unsafe { Global.deallocate(ptr, layout) },
            // SAFETY: Forwarding caller contract to the wrapped allocator.
            Inner::Shared(alloc) => unsafe { alloc.deallocate(ptr, layout) },
        }
    }

    #[inline]
    unsafe fn grow(&self, ptr: NonNull<u8>, old_layout: Layout, new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        match &self.inner {
            // SAFETY: Forwarding caller contract to `Global`.
            Inner::Global => unsafe { Global.grow(ptr, old_layout, new_layout) },
            // SAFETY: Forwarding caller contract to the wrapped allocator.
            Inner::Shared(alloc) => unsafe { alloc.grow(ptr, old_layout, new_layout) },
        }
    }

    #[inline]
    unsafe fn grow_zeroed(&self, ptr: NonNull<u8>, old_layout: Layout, new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        match &self.inner {
            // SAFETY: Forwarding caller contract to `Global`.
            Inner::Global => unsafe { Global.grow_zeroed(ptr, old_layout, new_layout) },
            // SAFETY: Forwarding caller contract to the wrapped allocator.
            Inner::Shared(alloc) => unsafe { alloc.grow_zeroed(ptr, old_layout, new_layout) },
        }
    }

    #[inline]
    unsafe fn shrink(&self, ptr: NonNull<u8>, old_layout: Layout, new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        match &self.inner {
            // SAFETY: Forwarding caller contract to `Global`.
            Inner::Global => unsafe { Global.shrink(ptr, old_layout, new_layout) },
            // SAFETY: Forwarding caller contract to the wrapped allocator.
            Inner::Shared(alloc) => unsafe { alloc.shrink(ptr, old_layout, new_layout) },
        }
    }
}
