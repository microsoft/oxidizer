// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Parallel family: keep this wrapper in parity with `pool.rs` using the
// checklist in `docs/IMPLEMENTATION.md`, "Parallel-family parity matrix &
// maintenance checklist".

use core::any::type_name;
use core::cell::Cell;
use core::fmt;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::pin::Pin;
use core::ptr::NonNull;

use allocator_api2::alloc::{Allocator, Global};

#[cfg(any(test, feature = "stats"))]
use crate::PoolStats;
use crate::builder::{DEFAULT_CHUNK_SIZE, build_typed_pool_inner};
use crate::geometry::TypedGeometry;
use crate::pool::{LocalCore, PoolCoreOps, PoolInner, allocation_failed, occupy_borrowed, teardown};
use crate::slot::{MAX_POOL_SLOTS, SlotCell};
use crate::{AllocError, LocalAlloc, LocalBox, LocalRc};

/// A single-threaded growable pool for values of one type.
///
/// The pool and all handles it creates are `!Send + !Sync`. Detached
/// [`LocalBox`] and [`LocalRc`] handles may outlive the pool on the same
/// thread. Lifetime-bound [`LocalAlloc`] handles cannot outlive it.
///
/// Production services should use [`builder`](Self::builder) to provide
/// application-owned resources. The convenience constructor and
/// [`Default`] are for examples and demos.
///
/// # Examples
///
/// ```
/// # extern crate alloc;
/// use alloc::rc::Rc;
/// use core::cell::RefCell;
///
/// use plurality::LocalPool;
///
/// let pool = LocalPool::new();
/// let shared = pool.alloc_rc(Rc::new(RefCell::new(7)));
/// drop(pool);
/// *shared.borrow_mut() += 1;
/// assert_eq!(*shared.borrow(), 8);
/// ```
pub struct LocalPool<T, A: Allocator = Global> {
    inner: NonNull<PoolInner<A, TypedGeometry<T, Cell<u32>>, LocalCore>>,
    _not_send_sync: PhantomData<alloc::rc::Rc<()>>,
    /// Test-only slot ceiling used to exercise this pool's growth policy.
    #[cfg(all(test, not(loom)))]
    growth_slot_limit: u64,
}

// Pool state is mutated through a directory and allocator sequence that
// preserves publication and cleanup invariants on unwind. Only allocator state
// can be observed after a caught panic, so the allocator must be unwind safe.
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
    /// Overrides this pool's growth ceiling for focused unit tests.
    #[cfg(all(test, not(loom)))]
    fn set_growth_slot_limit(&mut self, slots: u64) {
        self.growth_slot_limit = slots;
    }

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
    /// detached allocations. Available under the `stats` crate feature.
    #[cfg(any(test, feature = "stats"))]
    #[cfg_attr(docsrs, doc(cfg(feature = "stats")))]
    #[must_use]
    pub fn stats(&self) -> PoolStats {
        PoolStats {
            total_chunks_allocated: u64::from(self.chunks_allocated()),
            total_bytes_allocated: self.inner().core.ops.bytes_allocated() as u64,
        }
    }

    /// Allocates a unique detached handle.
    ///
    /// # Panics
    ///
    /// Panics if allocation fails. Use [`try_alloc_box`](Self::try_alloc_box)
    /// to handle capacity exhaustion and allocator failure.
    #[inline]
    pub fn alloc_box(&self, value: T) -> LocalBox<T, A> {
        self.try_alloc_box(value).unwrap_or_else(|error| allocation_failed(error))
    }

    /// Allocates a unique detached handle from a constructor.
    ///
    /// # Panics
    ///
    /// Panics if allocation fails. Use
    /// [`try_alloc_box_with`](Self::try_alloc_box_with) to handle capacity
    /// exhaustion and allocator failure.
    #[inline]
    pub fn alloc_box_with<F: FnOnce() -> T>(&self, f: F) -> LocalBox<T, A> {
        self.try_alloc_box_with(f).unwrap_or_else(|error| allocation_failed(error))
    }

    /// Attempts to allocate a unique detached handle.
    ///
    /// # Errors
    ///
    /// Returns an error if the pool reaches a capacity limit or cannot obtain
    /// required memory. See [`AllocError`] for the distinction.
    #[inline]
    pub fn try_alloc_box(&self, value: T) -> Result<LocalBox<T, A>, AllocError> {
        let slot = self.alloc_slot()?;
        // SAFETY: the slot was just exclusively removed from the free list.
        unsafe { self.inner().core.occupy_box(slot, value) };
        // SAFETY: the slot is freshly claimed, initialized, and carries the
        // detached claim installed above.
        Ok(unsafe { LocalBox::from_slot(slot) })
    }

    /// Attempts to allocate a unique detached handle from a constructor.
    ///
    /// # Errors
    ///
    /// Returns an error if the pool reaches a capacity limit or cannot obtain
    /// required memory. The constructor is not called. See [`AllocError`].
    #[inline]
    pub fn try_alloc_box_with<F: FnOnce() -> T>(&self, f: F) -> Result<LocalBox<T, A>, AllocError> {
        let mut uninit = self.try_alloc_uninit_box()?;
        uninit.write_value(f());
        // SAFETY: the constructor initialized the value immediately above.
        Ok(unsafe { uninit.assume_init() })
    }

    /// Allocates a shared detached handle.
    ///
    /// # Panics
    ///
    /// Panics if allocation fails. Use [`try_alloc_rc`](Self::try_alloc_rc) to
    /// handle capacity exhaustion and allocator failure.
    #[inline]
    pub fn alloc_rc(&self, value: T) -> LocalRc<T, A> {
        self.try_alloc_rc(value).unwrap_or_else(|error| allocation_failed(error))
    }

    /// Allocates a shared detached handle from a constructor.
    ///
    /// # Panics
    ///
    /// Panics if allocation fails. Use
    /// [`try_alloc_rc_with`](Self::try_alloc_rc_with) to handle capacity
    /// exhaustion and allocator failure.
    #[inline]
    pub fn alloc_rc_with<F: FnOnce() -> T>(&self, f: F) -> LocalRc<T, A> {
        self.try_alloc_rc_with(f).unwrap_or_else(|error| allocation_failed(error))
    }

    /// Attempts to allocate a shared detached handle.
    ///
    /// # Errors
    ///
    /// Returns an error if the pool reaches a capacity limit or cannot obtain
    /// required memory. See [`AllocError`] for the distinction.
    #[inline]
    pub fn try_alloc_rc(&self, value: T) -> Result<LocalRc<T, A>, AllocError> {
        let slot = self.alloc_slot()?;
        // SAFETY: the slot was just exclusively removed from the free list.
        unsafe { self.inner().core.occupy(slot, value) };
        // SAFETY: the slot is freshly claimed and initialized with a count of
        // one and one detached pool claim.
        Ok(unsafe { LocalRc::from_slot(slot) })
    }

    /// Attempts to allocate a shared detached handle from a constructor.
    ///
    /// # Errors
    ///
    /// Returns an error if the pool reaches a capacity limit or cannot obtain
    /// required memory. The constructor is not called. See [`AllocError`].
    #[inline]
    pub fn try_alloc_rc_with<F: FnOnce() -> T>(&self, f: F) -> Result<LocalRc<T, A>, AllocError> {
        let mut uninit = self.try_alloc_uninit_rc()?;
        // SAFETY: the freshly allocated `LocalRc` has reference count one and
        // has neither escaped nor been cloned.
        unsafe { uninit.write_value(f()) };
        // SAFETY: the constructor initialized the value immediately above.
        // This freshly reserved handle never escaped or was cloned, so it is
        // the sole owner, including any type-erased alias.
        Ok(unsafe { uninit.assume_init() })
    }

    /// Allocates and pins a shared handle before returning it.
    ///
    /// Pinning requires `A: 'static`; see [crate#pinning](crate#pinning).
    ///
    /// # Panics
    ///
    /// Panics if allocation fails. Use
    /// [`try_alloc_rc_pin`](Self::try_alloc_rc_pin) to handle capacity
    /// exhaustion and allocator failure.
    #[inline]
    pub fn alloc_rc_pin(&self, value: T) -> Pin<LocalRc<T, A>>
    where
        A: 'static,
    {
        self.try_alloc_rc_pin(value).unwrap_or_else(|error| allocation_failed(error))
    }

    /// Allocates and pins a constructed shared handle.
    ///
    /// Pinning requires `A: 'static`; see [crate#pinning](crate#pinning).
    ///
    /// # Panics
    ///
    /// Panics if allocation fails. Use
    /// [`try_alloc_rc_pin_with`](Self::try_alloc_rc_pin_with) to handle
    /// capacity exhaustion and allocator failure.
    #[inline]
    pub fn alloc_rc_pin_with<F: FnOnce() -> T>(&self, f: F) -> Pin<LocalRc<T, A>>
    where
        A: 'static,
    {
        self.try_alloc_rc_pin_with(f).unwrap_or_else(|error| allocation_failed(error))
    }

    /// Attempts to allocate and pin a shared handle.
    ///
    /// Pinning requires `A: 'static`; see [crate#pinning](crate#pinning).
    ///
    /// # Errors
    ///
    /// Returns an error if the pool reaches a capacity limit or cannot obtain
    /// required memory. See [`AllocError`] for the distinction.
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
    /// Pinning requires `A: 'static`; see [crate#pinning](crate#pinning).
    ///
    /// # Errors
    ///
    /// Returns an error if the pool reaches a capacity limit or cannot obtain
    /// required memory. The constructor is not called. See [`AllocError`].
    #[inline]
    pub fn try_alloc_rc_pin_with<F: FnOnce() -> T>(&self, f: F) -> Result<Pin<LocalRc<T, A>>, AllocError>
    where
        A: 'static,
    {
        // SAFETY: the fresh handle has no ordinary alias.
        unsafe { Ok(LocalRc::into_pin_fresh(self.try_alloc_rc_with(f)?)) }
    }

    /// Allocates a lifetime-bound unique handle.
    ///
    /// # Panics
    ///
    /// Panics if allocation fails. Use [`try_alloc`](Self::try_alloc) to
    /// handle capacity exhaustion and allocator failure.
    #[inline]
    pub fn alloc(&self, value: T) -> LocalAlloc<'_, T, A> {
        self.try_alloc(value).unwrap_or_else(|error| allocation_failed(error))
    }

    /// Allocates a lifetime-bound unique handle from a constructor.
    ///
    /// # Panics
    ///
    /// Panics if allocation fails. Use
    /// [`try_alloc_with`](Self::try_alloc_with) to handle capacity exhaustion
    /// and allocator failure.
    #[inline]
    pub fn alloc_with<F: FnOnce() -> T>(&self, f: F) -> LocalAlloc<'_, T, A> {
        self.try_alloc_with(f).unwrap_or_else(|error| allocation_failed(error))
    }

    /// Attempts to allocate a lifetime-bound unique handle.
    ///
    /// # Errors
    ///
    /// Returns an error if the pool reaches a capacity limit or cannot obtain
    /// required memory. See [`AllocError`] for the distinction.
    #[inline]
    pub fn try_alloc(&self, value: T) -> Result<LocalAlloc<'_, T, A>, AllocError> {
        let slot = self.alloc_slot()?;
        // SAFETY: the slot is uniquely owned and will be dropped before the pool.
        unsafe { occupy_borrowed(slot, value) };
        // SAFETY: the initialized slot is exclusively owned and transferred
        // under this pool's borrow.
        Ok(unsafe { LocalAlloc::<T, A>::from_slot(slot) })
    }

    /// Attempts to allocate a lifetime-bound unique handle from a constructor.
    ///
    /// # Errors
    ///
    /// Returns an error if the pool reaches a capacity limit or cannot obtain
    /// required memory. The constructor is not called. See [`AllocError`].
    #[inline]
    pub fn try_alloc_with<F: FnOnce() -> T>(&self, f: F) -> Result<LocalAlloc<'_, T, A>, AllocError> {
        let mut uninit = self.try_alloc_uninit()?;
        uninit.write(f());
        // SAFETY: the constructor initialized the value immediately above.
        Ok(unsafe { uninit.assume_init() })
    }

    /// Reserves an uninitialized detached unique handle.
    ///
    /// # Panics
    ///
    /// Panics if allocation fails. Use
    /// [`try_alloc_uninit_box`](Self::try_alloc_uninit_box) to handle capacity
    /// exhaustion and allocator failure.
    #[must_use]
    #[inline]
    pub fn alloc_uninit_box(&self) -> LocalBox<MaybeUninit<T>, A> {
        self.try_alloc_uninit_box().unwrap_or_else(|error| allocation_failed(error))
    }

    /// Attempts to reserve an uninitialized detached unique handle.
    ///
    /// # Errors
    ///
    /// Returns an error if the pool reaches a capacity limit or cannot obtain
    /// required memory. See [`AllocError`] for the distinction.
    #[inline]
    pub fn try_alloc_uninit_box(&self) -> Result<LocalBox<MaybeUninit<T>, A>, AllocError> {
        let slot = self.alloc_slot()?;
        self.inner().core.bump_pool_ref();
        // SAFETY: the freshly popped slot has a valid `MaybeUninit` payload
        // and one detached pool claim.
        Ok(unsafe { LocalBox::from_slot(slot.cast()) })
    }

    /// Reserves an uninitialized shared handle.
    ///
    /// # Panics
    ///
    /// Panics if allocation fails. Use
    /// [`try_alloc_uninit_rc`](Self::try_alloc_uninit_rc) to handle capacity
    /// exhaustion and allocator failure.
    #[must_use]
    #[inline]
    pub fn alloc_uninit_rc(&self) -> LocalRc<MaybeUninit<T>, A> {
        self.try_alloc_uninit_rc().unwrap_or_else(|error| allocation_failed(error))
    }

    /// Attempts to reserve an uninitialized shared handle.
    ///
    /// # Errors
    ///
    /// Returns an error if the pool reaches a capacity limit or cannot obtain
    /// required memory. See [`AllocError`] for the distinction.
    #[inline]
    pub fn try_alloc_uninit_rc(&self) -> Result<LocalRc<MaybeUninit<T>, A>, AllocError> {
        let slot = self.alloc_slot()?;
        // SAFETY: the slot is fresh and its shared count has not escaped.
        unsafe { self.inner().core.mark_occupied(slot) };
        // SAFETY: the freshly popped slot is marked occupied with count one
        // and carries one detached pool claim.
        Ok(unsafe { LocalRc::from_slot(slot.cast()) })
    }

    /// Reserves an uninitialized lifetime-bound handle.
    ///
    /// # Panics
    ///
    /// Panics if allocation fails. Use
    /// [`try_alloc_uninit`](Self::try_alloc_uninit) to handle capacity
    /// exhaustion and allocator failure.
    #[must_use]
    #[inline]
    pub fn alloc_uninit(&self) -> LocalAlloc<'_, MaybeUninit<T>, A> {
        self.try_alloc_uninit().unwrap_or_else(|error| allocation_failed(error))
    }

    /// Attempts to reserve an uninitialized lifetime-bound handle.
    ///
    /// # Errors
    ///
    /// Returns an error if the pool reaches a capacity limit or cannot obtain
    /// required memory. See [`AllocError`] for the distinction.
    #[inline]
    pub fn try_alloc_uninit(&self) -> Result<LocalAlloc<'_, MaybeUninit<T>, A>, AllocError> {
        // SAFETY: the freshly popped slot is exclusively claimed and transferred
        // under this pool's borrow.
        Ok(unsafe { LocalAlloc::<MaybeUninit<T>, A>::from_slot(self.alloc_slot()?.cast()) })
    }

    #[inline]
    fn alloc_slot(&self) -> Result<NonNull<SlotCell<T, Cell<u32>>>, AllocError> {
        #[cfg(all(test, not(loom)))]
        let slot_limit = self.growth_slot_limit;
        #[cfg(not(all(test, not(loom))))]
        let slot_limit = MAX_POOL_SLOTS;

        self.inner().alloc_slot_with_limit(slot_limit).map(NonNull::cast)
    }
}

impl<T, A: Allocator> Drop for LocalPool<T, A> {
    fn drop(&mut self) {
        if self.inner().core.ops.release_pool_ref().is_break() {
            // SAFETY: the last core owner has exclusive teardown access.
            unsafe { teardown(self.inner) };
        }
    }
}

/// Exercises the private local-growth ceiling without changing other pools.
#[cfg(all(test, not(loom)))]
mod local_growth_tests {
    use alloc::vec::Vec;

    use super::*;

    #[test]
    fn explicit_growth_limit_applies_only_to_the_selected_pool() {
        let mut limited = LocalPool::<u32>::builder().chunk_size(4).build();
        limited.set_growth_slot_limit(12);
        let ordinary = LocalPool::<u32>::builder().chunk_size(4).build();

        let values: Vec<_> = (0..12).map(|value| limited.try_alloc_box(value).unwrap()).collect();
        assert_eq!(limited.chunks_allocated(), 3);
        assert!(limited.try_alloc_box(12).unwrap_err().is_capacity_exhausted());
        assert_eq!(*ordinary.alloc_box(13), 13);
        assert_eq!(values.iter().map(|value| **value).collect::<Vec<_>>(), (0..12).collect::<Vec<_>>());
    }
}

/// Preserves the allocator lifetime requirement for pinned local pool
/// allocations.
///
/// ```compile_fail
/// use allocator_api2::alloc::Global;
/// use plurality::LocalPool;
///
/// let allocator = Global;
/// let pool = LocalPool::<u32>::builder().allocator(&allocator).build();
/// _ = pool.alloc_rc_pin(1);
/// ```
///
/// ```compile_fail
/// use allocator_api2::alloc::Global;
/// use plurality::LocalPool;
///
/// let allocator = Global;
/// let pool = LocalPool::<u32>::builder().allocator(&allocator).build();
/// _ = pool.try_alloc_rc_pin(1);
/// ```
///
/// ```compile_fail
/// use allocator_api2::alloc::Global;
/// use plurality::LocalPool;
///
/// let allocator = Global;
/// let pool = LocalPool::<u32>::builder().allocator(&allocator).build();
/// _ = pool.alloc_rc_pin_with(|| 1);
/// ```
///
/// ```compile_fail
/// use allocator_api2::alloc::Global;
/// use plurality::LocalPool;
///
/// let allocator = Global;
/// let pool = LocalPool::<u32>::builder().allocator(&allocator).build();
/// _ = pool.try_alloc_rc_pin_with(|| 1);
/// ```
#[cfg(doctest)]
#[doc(hidden)]
struct LocalPoolPinRequiresStaticAllocator;

/// Configures a [`LocalPool`].
///
/// The builder is `!Send + !Sync`, like the pool it creates.
///
/// # Examples
///
/// ```
/// # extern crate alloc;
/// use alloc::rc::Rc;
/// use core::cell::RefCell;
///
/// let pool = plurality::LocalPool::builder()
///     .chunk_size(8)
///     .max_chunks(2)
///     .build();
/// let value = pool.alloc_box(Rc::new(RefCell::new(41)));
/// *value.borrow_mut() += 1;
/// assert_eq!(*value.borrow(), 42);
/// ```
pub struct LocalPoolBuilder<T, A: Allocator = Global> {
    chunk_size: u32,
    max_chunks: Option<u32>,
    allocator: A,
    _marker: PhantomData<fn() -> T>,
    _not_send_sync: PhantomData<alloc::rc::Rc<()>>,
}

impl<T, A: Allocator> fmt::Debug for LocalPoolBuilder<T, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(core::any::type_name::<Self>())
            .field("chunk_size", &self.chunk_size)
            .field("max_chunks", &self.max_chunks)
            .finish_non_exhaustive()
    }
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
    ///
    /// The request must be in `1..=2^31`. The pool rounds it up to a power of
    /// two when it builds the configuration. Read
    /// [`LocalPool::chunk_size`](crate::LocalPool::chunk_size) for the
    /// effective value.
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
    ///
    /// Panics if the requested chunk size is outside `1..=2^31`, if the
    /// rounded chunk size cannot form a chunk layout for `T`, or if
    /// `max_chunks` is set and the rounded chunk size times that cap exceeds
    /// the supported pool slot ceiling.
    #[must_use]
    #[cold]
    pub fn build(self) -> LocalPool<T, A> {
        let inner = build_typed_pool_inner::<T, A, LocalCore>(self.chunk_size, self.max_chunks, self.allocator);
        LocalPool {
            inner,
            _not_send_sync: PhantomData,
            #[cfg(all(test, not(loom)))]
            growth_slot_limit: MAX_POOL_SLOTS,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::LocalPool;
    use crate::slot::MAX_POOL_SLOTS;

    #[test]
    fn builder_accepts_the_exact_pool_slot_ceiling() {
        let max_chunks = u32::try_from(MAX_POOL_SLOTS).unwrap();
        let pool = LocalPool::<u8>::builder().chunk_size(1).max_chunks(max_chunks).build();

        assert_eq!(pool.chunk_size(), 1);
        assert_eq!(pool.max_chunks(), Some(max_chunks));
    }
}
