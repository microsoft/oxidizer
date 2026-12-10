// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::boxed::Box as AllocBox;
use alloc::vec::Vec;
use core::any::type_name;
use core::cell::{Cell, UnsafeCell};
use core::fmt;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::pin::Pin;
use core::ptr::NonNull;

use allocator_api2::alloc::{Allocator, Global};

use crate::AllocError;
use crate::chunk::chunk_layout;
use crate::geometry::TypedGeometry;
use crate::local_alloc::LocalAlloc;
use crate::local_box::LocalBox;
use crate::local_rc::LocalRc;
use crate::pool::{
    LocalCore, PoolCore, PoolCoreOps, PoolInner, allocation_failed, occupy_local, publish_address, teardown, teardown_erased,
};
#[cfg(any(test, feature = "stats"))]
use crate::pool_stats::PoolStats;
use crate::slot::{MAX_CHUNK_SIZE_SLOTS, MAX_POOL_SLOTS, SlotCell};

const DEFAULT_CHUNK_SIZE: u32 = 32;

/// Configures a [`LocalPool`].
///
/// The builder is `!Send + !Sync`, like the pool it creates.
#[derive(Debug)]
pub struct LocalPoolBuilder<T, A: Allocator = Global> {
    chunk_size: u32,
    max_chunks: Option<u32>,
    allocator: A,
    _marker: PhantomData<fn() -> T>,
    _not_send_sync: PhantomData<alloc::rc::Rc<()>>,
}

impl<T> LocalPoolBuilder<T, Global> {
    #[inline]
    fn new() -> Self {
        Self {
            chunk_size: DEFAULT_CHUNK_SIZE,
            max_chunks: None,
            allocator: Global,
            _marker: PhantomData,
            _not_send_sync: PhantomData,
        }
    }
}

impl<T, A: Allocator> LocalPoolBuilder<T, A> {
    /// Sets the requested slots per chunk.
    #[must_use]
    pub fn chunk_size(mut self, slots_per_chunk: u32) -> Self {
        self.chunk_size = slots_per_chunk;
        self
    }

    /// Sets the maximum number of chunks.
    #[must_use]
    pub fn max_chunks(mut self, max: u32) -> Self {
        self.max_chunks = Some(max);
        self
    }

    /// Uses `allocator` for chunk allocations.
    #[must_use]
    pub fn allocator<A2: Allocator>(self, allocator: A2) -> LocalPoolBuilder<T, A2> {
        LocalPoolBuilder {
            chunk_size: self.chunk_size,
            max_chunks: self.max_chunks,
            allocator,
            _marker: PhantomData,
            _not_send_sync: PhantomData,
        }
    }

    /// Builds the configured pool.
    ///
    /// # Panics
    /// Panics if the requested sizes cannot be represented by the pool.
    #[must_use]
    #[cold]
    pub fn build(self) -> LocalPool<T, A> {
        assert!(self.chunk_size >= 1, "chunk_size must be >= 1");
        assert!(
            self.chunk_size <= MAX_CHUNK_SIZE_SLOTS,
            "chunk_size exceeds the largest slot count with a representable next power of two"
        );
        let chunk_size = self.chunk_size.next_power_of_two();
        if let Some(max) = self.max_chunks {
            let total = u64::from(chunk_size) * u64::from(max);
            assert!(
                total <= MAX_POOL_SLOTS,
                "chunk_size * max_chunks exceeds the addressable slot/refcount ceiling"
            );
        }
        let chunk_layout = chunk_layout::<T, Cell<u32>>(chunk_size as usize).expect("chunk layout overflow");
        let geometry = TypedGeometry::<T, Cell<u32>>::new();
        let inner = PoolInner {
            core: PoolCore {
                ops: LocalCore::new(teardown_erased::<A, TypedGeometry<T, Cell<u32>>, LocalCore>),
                teardown: teardown_erased::<A, TypedGeometry<T, Cell<u32>>, LocalCore>,
            },
            me: NonNull::dangling(),
            chunk_size,
            shift: chunk_size.trailing_zeros(),
            mask: chunk_size - 1,
            max_chunks: self.max_chunks,
            chunk_layout,
            directory: UnsafeCell::new(Vec::new()),
            allocator: self.allocator,
            geometry,
        };
        let raw = AllocBox::into_raw(AllocBox::new(inner));
        let inner = NonNull::new(raw).expect("Box::into_raw never returns null");
        // SAFETY: the fresh pool has not escaped and this pointer owns its allocation.
        unsafe { publish_address(inner) };
        LocalPool {
            inner,
            _not_send_sync: PhantomData,
        }
    }
}

/// A single-threaded growable pool for values of one type.
///
/// The pool and all handles it creates are `!Send + !Sync`. Detached
/// [`LocalBox`] and [`LocalRc`] handles may outlive the pool on the same
/// thread. Lifetime-bound [`LocalAlloc`] handles cannot outlive it.
///
/// Production services should use [`builder`](Self::builder) to provide
/// application-owned resources. The convenience constructor and
/// [`Default`] are for examples and demos.
pub struct LocalPool<T, A: Allocator = Global> {
    inner: NonNull<PoolInner<A, TypedGeometry<T, Cell<u32>>, LocalCore>>,
    _not_send_sync: PhantomData<alloc::rc::Rc<()>>,
}

impl<T, A: Allocator + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for LocalPool<T, A> {}
impl<T, A: Allocator + core::panic::RefUnwindSafe> core::panic::UnwindSafe for LocalPool<T, A> {}

impl<T> LocalPool<T, Global> {
    /// Creates a pool with the default configuration.
    ///
    /// Production services should use [`builder`](Self::builder) to specify
    /// application-owned resources. This constructor suits examples and demos.
    #[must_use]
    pub fn new() -> Self {
        LocalPoolBuilder::new().build()
    }

    /// Starts a builder for a local pool.
    #[must_use]
    pub fn builder() -> LocalPoolBuilder<T, Global> {
        LocalPoolBuilder::new()
    }
}

impl<T> Default for LocalPool<T, Global> {
    /// Creates a pool for examples and demos.
    ///
    /// Production services should use [`LocalPool::builder`] to provide
    /// application-owned resources.
    fn default() -> Self {
        Self::new()
    }
}

impl<T, A: Allocator> fmt::Debug for LocalPool<T, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("chunk_size", &self.chunk_size())
            .field("max_chunks", &self.max_chunks())
            .field("chunks_allocated", &self.chunks_allocated())
            .field("len", &self.len())
            .finish()
    }
}

impl<T, A: Allocator> LocalPool<T, A> {
    #[inline]
    fn inner(&self) -> &PoolInner<A, TypedGeometry<T, Cell<u32>>, LocalCore> {
        // SAFETY: this pool owns one core reference.
        unsafe { self.inner.as_ref() }
    }

    /// Returns the slots per chunk.
    #[must_use]
    pub fn chunk_size(&self) -> u32 {
        self.inner().chunk_size
    }

    /// Returns the chunk cap.
    #[must_use]
    pub fn max_chunks(&self) -> Option<u32> {
        self.inner().max_chunks
    }

    /// Returns the allocated chunk count.
    #[must_use]
    pub fn chunks_allocated(&self) -> u32 {
        self.inner().core.ops.chunks_allocated()
    }

    /// Returns total capacity in allocated chunks.
    #[must_use]
    pub fn capacity(&self) -> u64 {
        u64::from(self.chunks_allocated()) * u64::from(self.chunk_size())
    }

    /// Returns the maximum capacity, if bounded.
    #[must_use]
    pub fn max_capacity(&self) -> Option<u64> {
        self.max_chunks().map(|max| u64::from(max) * u64::from(self.chunk_size()))
    }

    /// Returns the number of live detached allocations.
    ///
    /// Cloning a [`LocalRc`] does not change this count because it does not
    /// create an allocation. [`LocalAlloc`] handles are excluded.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.inner().core.ops.pool_refcount().saturating_sub(1) as u64
    }

    /// Returns whether no detached allocations are live.
    ///
    /// [`LocalAlloc`] handles are excluded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns capacity not occupied by detached allocations.
    ///
    /// [`LocalAlloc`] handles are excluded, so the value is an occupancy report
    /// rather than a count of slots available to a new allocation.
    #[must_use]
    pub fn available(&self) -> u64 {
        self.capacity().saturating_sub(self.len())
    }

    /// Returns cumulative chunk and byte allocation statistics.
    ///
    /// The totals include chunks grown for [`LocalAlloc`] handles. They are
    /// chunk statistics, unlike [`len`](Self::len), which reports live
    /// detached allocations.
    #[cfg(any(test, feature = "stats"))]
    #[must_use]
    pub fn stats(&self) -> PoolStats {
        PoolStats {
            total_chunks_allocated: u64::from(self.chunks_allocated()),
            total_bytes_allocated: self.inner().core.ops.bytes_allocated() as u64,
        }
    }

    /// Allocates a unique detached handle.
    #[inline]
    pub fn alloc_box(&self, value: T) -> LocalBox<T, A> {
        self.try_alloc_box(value).unwrap_or_else(|error| allocation_failed(error))
    }

    /// Allocates a unique detached handle from a constructor.
    #[inline]
    pub fn alloc_box_with<F: FnOnce() -> T>(&self, f: F) -> LocalBox<T, A> {
        self.try_alloc_box_with(f).unwrap_or_else(|error| allocation_failed(error))
    }

    /// Attempts to allocate a unique detached handle.
    ///
    /// # Errors
    /// Returns [`AllocError`] when allocation fails.
    #[inline]
    pub fn try_alloc_box(&self, value: T) -> Result<LocalBox<T, A>, AllocError> {
        let slot = self.alloc_slot()?;
        // SAFETY: the slot was just exclusively removed from the free list.
        unsafe { self.inner().core.occupy_box(slot, value) };
        Ok(LocalBox::from_slot(slot))
    }

    /// Attempts to allocate a unique detached handle from a constructor.
    ///
    /// # Errors
    /// Returns [`AllocError`] when allocation fails. The constructor is not called.
    #[inline]
    pub fn try_alloc_box_with<F: FnOnce() -> T>(&self, f: F) -> Result<LocalBox<T, A>, AllocError> {
        let mut uninit = self.try_alloc_uninit_box()?;
        uninit.write_value(f());
        // SAFETY: the constructor initialized the value immediately above.
        Ok(unsafe { uninit.assume_init() })
    }

    /// Allocates a shared detached handle.
    #[inline]
    pub fn alloc_rc(&self, value: T) -> LocalRc<T, A> {
        self.try_alloc_rc(value).unwrap_or_else(|error| allocation_failed(error))
    }

    /// Allocates a shared detached handle from a constructor.
    #[inline]
    pub fn alloc_rc_with<F: FnOnce() -> T>(&self, f: F) -> LocalRc<T, A> {
        self.try_alloc_rc_with(f).unwrap_or_else(|error| allocation_failed(error))
    }

    /// Attempts to allocate a shared detached handle.
    ///
    /// # Errors
    /// Returns [`AllocError`] when allocation fails.
    #[inline]
    pub fn try_alloc_rc(&self, value: T) -> Result<LocalRc<T, A>, AllocError> {
        let slot = self.alloc_slot()?;
        // SAFETY: the slot was just exclusively removed from the free list.
        unsafe { self.inner().core.occupy(slot, value) };
        Ok(LocalRc::from_slot(slot))
    }

    /// Attempts to allocate a shared detached handle from a constructor.
    ///
    /// # Errors
    /// Returns [`AllocError`] when allocation fails. The constructor is not called.
    #[inline]
    pub fn try_alloc_rc_with<F: FnOnce() -> T>(&self, f: F) -> Result<LocalRc<T, A>, AllocError> {
        let mut uninit = self.try_alloc_uninit_rc()?;
        uninit.write_value(f());
        // SAFETY: the constructor initialized the value immediately above.
        Ok(unsafe { uninit.assume_init() })
    }

    /// Allocates and pins a shared handle before returning it.
    #[inline]
    pub fn alloc_rc_pin(&self, value: T) -> Pin<LocalRc<T, A>>
    where
        A: 'static,
    {
        self.try_alloc_rc_pin(value).unwrap_or_else(|error| allocation_failed(error))
    }

    /// Allocates and pins a constructed shared handle.
    #[inline]
    pub fn alloc_rc_pin_with<F: FnOnce() -> T>(&self, f: F) -> Pin<LocalRc<T, A>>
    where
        A: 'static,
    {
        self.try_alloc_rc_pin_with(f).unwrap_or_else(|error| allocation_failed(error))
    }

    /// Attempts to allocate and pin a shared handle.
    ///
    /// # Errors
    /// Returns [`AllocError`] when allocation fails.
    #[inline]
    pub fn try_alloc_rc_pin(&self, value: T) -> Result<Pin<LocalRc<T, A>>, AllocError>
    where
        A: 'static,
    {
        // SAFETY: the fresh handle has no ordinary alias.
        unsafe { Ok(LocalRc::into_pin_fresh(self.try_alloc_rc(value)?)) }
    }

    /// Attempts to allocate and pin a constructed shared handle.
    ///
    /// # Errors
    /// Returns [`AllocError`] when allocation fails. The constructor is not called.
    #[inline]
    pub fn try_alloc_rc_pin_with<F: FnOnce() -> T>(&self, f: F) -> Result<Pin<LocalRc<T, A>>, AllocError>
    where
        A: 'static,
    {
        // SAFETY: the fresh handle has no ordinary alias.
        unsafe { Ok(LocalRc::into_pin_fresh(self.try_alloc_rc_with(f)?)) }
    }

    /// Allocates a lifetime-bound unique handle.
    #[inline]
    pub fn alloc(&self, value: T) -> LocalAlloc<'_, T, A> {
        self.try_alloc(value).unwrap_or_else(|error| allocation_failed(error))
    }

    /// Allocates a lifetime-bound unique handle from a constructor.
    #[inline]
    pub fn alloc_with<F: FnOnce() -> T>(&self, f: F) -> LocalAlloc<'_, T, A> {
        self.try_alloc_with(f).unwrap_or_else(|error| allocation_failed(error))
    }

    /// Attempts to allocate a lifetime-bound unique handle.
    ///
    /// # Errors
    /// Returns [`AllocError`] when allocation fails.
    #[inline]
    pub fn try_alloc(&self, value: T) -> Result<LocalAlloc<'_, T, A>, AllocError> {
        let slot = self.alloc_slot()?;
        // SAFETY: the slot is uniquely owned and will be dropped before the pool.
        unsafe { occupy_local(slot, value) };
        Ok(LocalAlloc::<T, A>::from_slot(slot))
    }

    /// Attempts to allocate a lifetime-bound unique handle from a constructor.
    ///
    /// # Errors
    /// Returns [`AllocError`] when allocation fails. The constructor is not called.
    #[inline]
    pub fn try_alloc_with<F: FnOnce() -> T>(&self, f: F) -> Result<LocalAlloc<'_, T, A>, AllocError> {
        let mut uninit = self.try_alloc_uninit()?;
        uninit.write(f());
        // SAFETY: the constructor initialized the value immediately above.
        Ok(unsafe { uninit.assume_init() })
    }

    /// Reserves an uninitialized detached unique handle.
    #[must_use]
    #[inline]
    pub fn alloc_uninit_box(&self) -> LocalBox<MaybeUninit<T>, A> {
        self.try_alloc_uninit_box().unwrap_or_else(|error| allocation_failed(error))
    }

    /// Attempts to reserve an uninitialized detached unique handle.
    ///
    /// # Errors
    /// Returns [`AllocError`] when allocation fails.
    #[inline]
    pub fn try_alloc_uninit_box(&self) -> Result<LocalBox<MaybeUninit<T>, A>, AllocError> {
        let slot = self.alloc_slot()?;
        self.inner().core.bump_pool_ref();
        Ok(LocalBox::from_slot(slot.cast()))
    }

    /// Reserves an uninitialized shared handle.
    #[must_use]
    #[inline]
    pub fn alloc_uninit_rc(&self) -> LocalRc<MaybeUninit<T>, A> {
        self.try_alloc_uninit_rc().unwrap_or_else(|error| allocation_failed(error))
    }

    /// Attempts to reserve an uninitialized shared handle.
    ///
    /// # Errors
    /// Returns [`AllocError`] when allocation fails.
    #[inline]
    pub fn try_alloc_uninit_rc(&self) -> Result<LocalRc<MaybeUninit<T>, A>, AllocError> {
        let slot = self.alloc_slot()?;
        // SAFETY: the slot is fresh and its shared count has not escaped.
        unsafe { self.inner().core.mark_occupied(slot) };
        Ok(LocalRc::from_slot(slot.cast()))
    }

    /// Reserves an uninitialized lifetime-bound handle.
    #[must_use]
    #[inline]
    pub fn alloc_uninit(&self) -> LocalAlloc<'_, MaybeUninit<T>, A> {
        self.try_alloc_uninit().unwrap_or_else(|error| allocation_failed(error))
    }

    /// Attempts to reserve an uninitialized lifetime-bound handle.
    ///
    /// # Errors
    /// Returns [`AllocError`] when allocation fails.
    #[inline]
    pub fn try_alloc_uninit(&self) -> Result<LocalAlloc<'_, MaybeUninit<T>, A>, AllocError> {
        Ok(LocalAlloc::<MaybeUninit<T>, A>::from_slot(self.alloc_slot()?.cast()))
    }

    #[inline]
    fn alloc_slot(&self) -> Result<NonNull<SlotCell<T, Cell<u32>>>, AllocError> {
        self.inner().alloc_slot().map(NonNull::cast)
    }
}

impl<T, A: Allocator> Drop for LocalPool<T, A> {
    fn drop(&mut self) {
        if self.inner().core.ops.release_pool_ref() {
            // SAFETY: the last core owner has exclusive teardown access.
            unsafe { teardown(self.inner) };
        }
    }
}
