// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Type-erased [`Allocator`] handle with optional buffer block-size hint.

use core::any::Any;
use core::fmt;
use core::num::NonZeroUsize;
use core::ptr::NonNull;

use std_alloc::alloc::{AllocError, Allocator, Global, Layout};
use std_alloc::sync::Arc;

/// A cheap-to-clone, type-erased [`Allocator`] handle (16 bytes) carrying an
/// optional preferred block size for buffer chunking.
///
/// Use `BufferAllocator` at non-generic library and I/O boundaries (such as
/// HTTP body builders, compression resource pools, or socket TX allocators)
/// where exposing a generic `A` parameter on public types is undesirable.
/// Prefer concrete allocator types (such as [`Global`]) everywhere else.
///
/// The [`Global`](Self::global) / [`Default`] variant performs zero heap
/// allocations and dispatches directly to [`Global`].
///
/// When constructed with [`with_preferred_block_size`](Self::with_preferred_block_size),
/// `BufferAllocator` advertises the backing pool's optimal chunk size (such as a
/// registered DMA slab's slot size) via [`preferred_block_size`](Self::preferred_block_size).
/// Both [`BytesBuf`](crate::BytesBuf) reservations and downstream streaming libraries
/// (such as `compressors`) automatically align their allocations to that size.
#[derive(Clone)]
pub struct BufferAllocator {
    inner: Inner,
}

struct SharedAlloc<A: ?Sized> {
    preferred_block_size: Option<NonZeroUsize>,
    alloc: A,
}

#[derive(Clone)]
enum Inner {
    Global,
    Shared(Arc<SharedAlloc<dyn Allocator + Send + Sync + 'static>>),
}

const _: () = assert!(core::mem::size_of::<BufferAllocator>() == 16);

impl Default for BufferAllocator {
    #[inline]
    fn default() -> Self {
        Self::global()
    }
}

impl fmt::Debug for BufferAllocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.inner {
            Inner::Global => f.write_str("BufferAllocator::Global"),
            Inner::Shared(shared) => f
                .debug_struct("BufferAllocator::Shared")
                .field("preferred_block_size", &shared.preferred_block_size)
                .finish_non_exhaustive(),
        }
    }
}

impl BufferAllocator {
    /// Creates a `BufferAllocator` backed by [`Global`] without heap allocation.
    #[must_use]
    #[inline]
    pub const fn global() -> Self {
        Self { inner: Inner::Global }
    }

    /// Wraps any `Allocator + Send + Sync + 'static` into a `BufferAllocator`.
    ///
    /// Passing [`Global`] produces [`Self::global()`] with zero heap allocation;
    /// passing an existing [`BufferAllocator`] returns it directly without double-wrapping
    /// and preserves its [`preferred_block_size`](Self::preferred_block_size).
    #[must_use]
    pub fn new<A: Allocator + Send + Sync + 'static>(alloc: A) -> Self {
        Self::try_reuse(&alloc).unwrap_or_else(|| {
            let shared: Arc<SharedAlloc<A>> = Arc::new(SharedAlloc {
                preferred_block_size: None,
                alloc,
            });
            Self {
                inner: Inner::Shared(shared),
            }
        })
    }

    /// Wraps `alloc` into a `BufferAllocator` advertising `block_size` as its preferred
    /// allocation chunk size.
    ///
    /// Passing an existing [`BufferAllocator`] with the same `block_size` returns it
    /// directly without double-wrapping.
    #[must_use]
    pub fn with_preferred_block_size<A: Allocator + Send + Sync + 'static>(alloc: A, block_size: NonZeroUsize) -> Self {
        if let Some(existing) = (&alloc as &dyn Any).downcast_ref::<Self>()
            && existing.preferred_block_size() == Some(block_size)
        {
            return existing.clone();
        }
        let shared: Arc<SharedAlloc<A>> = Arc::new(SharedAlloc {
            preferred_block_size: Some(block_size),
            alloc,
        });
        Self {
            inner: Inner::Shared(shared),
        }
    }

    fn try_reuse(alloc: &dyn Any) -> Option<Self> {
        if alloc.is::<Global>() {
            return Some(Self::global());
        }
        alloc.downcast_ref::<Self>().cloned()
    }

    /// Returns the preferred block size advertised by this allocator, if any.
    ///
    /// Streaming producers and [`BytesBuf`](crate::BytesBuf) reservations use this hint
    /// to size allocations to fit fixed-slot pools (such as registered I/O slabs) without
    /// falling back to [`Global`].
    #[must_use]
    #[inline]
    pub fn preferred_block_size(&self) -> Option<NonZeroUsize> {
        match &self.inner {
            Inner::Global => None,
            Inner::Shared(shared) => shared.preferred_block_size,
        }
    }

    /// Returns `true` if backed by the unhinted [`Global`] variant.
    #[must_use]
    #[inline]
    pub const fn is_global(&self) -> bool {
        matches!(self.inner, Inner::Global)
    }
}

// SAFETY: Delegates all operations directly to either `Global` or an `Arc<SharedAlloc<dyn Allocator + Send + Sync>>`,
// both of which satisfy `Allocator` across clones.
unsafe impl Allocator for BufferAllocator {
    #[inline]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        match &self.inner {
            Inner::Global => Global.allocate(layout),
            Inner::Shared(shared) => shared.alloc.allocate(layout),
        }
    }

    #[inline]
    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        match &self.inner {
            Inner::Global => Global.allocate_zeroed(layout),
            Inner::Shared(shared) => shared.alloc.allocate_zeroed(layout),
        }
    }

    #[inline]
    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        match &self.inner {
            // SAFETY: Forwarding caller contract to `Global`.
            Inner::Global => unsafe { Global.deallocate(ptr, layout) },
            // SAFETY: Forwarding caller contract to the wrapped allocator.
            Inner::Shared(shared) => unsafe { shared.alloc.deallocate(ptr, layout) },
        }
    }

    #[inline]
    unsafe fn grow(&self, ptr: NonNull<u8>, old_layout: Layout, new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        match &self.inner {
            // SAFETY: Forwarding caller contract to `Global`.
            Inner::Global => unsafe { Global.grow(ptr, old_layout, new_layout) },
            // SAFETY: Forwarding caller contract to the wrapped allocator.
            Inner::Shared(shared) => unsafe { shared.alloc.grow(ptr, old_layout, new_layout) },
        }
    }

    #[inline]
    unsafe fn grow_zeroed(&self, ptr: NonNull<u8>, old_layout: Layout, new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        match &self.inner {
            // SAFETY: Forwarding caller contract to `Global`.
            Inner::Global => unsafe { Global.grow_zeroed(ptr, old_layout, new_layout) },
            // SAFETY: Forwarding caller contract to the wrapped allocator.
            Inner::Shared(shared) => unsafe { shared.alloc.grow_zeroed(ptr, old_layout, new_layout) },
        }
    }

    #[inline]
    unsafe fn shrink(&self, ptr: NonNull<u8>, old_layout: Layout, new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        match &self.inner {
            // SAFETY: Forwarding caller contract to `Global`.
            Inner::Global => unsafe { Global.shrink(ptr, old_layout, new_layout) },
            // SAFETY: Forwarding caller contract to the wrapped allocator.
            Inner::Shared(shared) => unsafe { shared.alloc.shrink(ptr, old_layout, new_layout) },
        }
    }
}
