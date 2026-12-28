// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::any::type_name;
use core::fmt;
use core::marker::PhantomData;
use core::num::NonZeroUsize;

use allocator_api2::alloc::{Allocator, Global};

use crate::internal::constants::{MAX_NORMAL_ALLOC, MIN_CHUNK_BYTES, SizeClass};
use crate::{AllocError, Arena};

/// Minimum accepted cutover between normal and oversized chunks.
///
/// Builders use this common floor to apply the same allocation policy. Each
/// builder still derives its independent upper limit from its chunk header.
pub(crate) const MIN_MAX_NORMAL_ALLOC: usize = 4096;

/// Fluent builder for [`Arena`].
///
/// All knobs have sensible defaults. The defaults reproduce
/// `Arena::new()` exactly.
///
/// # Example
///
/// ```
/// let builder: multitude::ArenaBuilder = multitude::Arena::builder();
/// let arena = builder.build();
/// assert_eq!(*arena.alloc(1_u8), 1);
/// ```
pub struct ArenaBuilder<A: Allocator + Clone = Global> {
    allocator: A,
    max_normal_alloc: usize,
    byte_budget: Option<usize>,
    capacity: usize,
    _phantom: PhantomData<A>,
}

impl ArenaBuilder<Global> {
    /// Start a new builder with default knobs and the [`Global`] allocator.
    ///
    /// The public entry point is [`Arena::builder`](crate::Arena::builder).
    #[must_use]
    #[inline]
    pub(crate) fn new() -> Self {
        Self::new_in(Global)
    }
}

impl<A: Allocator + Clone> ArenaBuilder<A> {
    /// Start a default builder with a custom backing allocator.
    ///
    /// The public entry point is [`Arena::builder_in`](crate::Arena::builder_in).
    #[must_use]
    #[inline]
    pub(crate) fn new_in(allocator: A) -> Self {
        Self {
            allocator,
            max_normal_alloc: MAX_NORMAL_ALLOC,
            byte_budget: None,
            capacity: 0,
            _phantom: PhantomData,
        }
    }

    /// Set the oversized-allocation cutover threshold.
    ///
    /// Requests that need a fresh chunk and exceed this size get their own
    /// oversized chunk. Must be in `[4096, MAX_CHUNK_BYTES - chunk_header_size]`;
    /// out-of-range values cause [`Self::build`] / [`Self::try_build`] to panic
    /// with the resolved bounds in the panic message.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::builder()
    ///     .max_normal_alloc(8 * 1024)
    ///     .build();
    /// let values = arena.alloc_slice_fill_with_box(9 * 1024, |_| 0_u8);
    /// assert_eq!(values.len(), 9 * 1024);
    /// ```
    #[must_use]
    #[inline]
    pub const fn max_normal_alloc(mut self, bytes: usize) -> Self {
        self.max_normal_alloc = bytes;
        self
    }

    /// Set a cap on outstanding chunk-capacity bytes.
    ///
    /// Limits the total bytes of chunk capacity (live + cached) that may be
    /// outstanding at any one time.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::builder().byte_budget(64 * 1024).build();
    /// assert!(arena.try_alloc(1_u8).is_ok());
    /// ```
    #[must_use]
    #[inline]
    pub const fn byte_budget(mut self, bytes: usize) -> Self {
        self.byte_budget = Some(bytes);
        self
    }

    /// Sets the arena's preallocation target.
    ///
    /// The target counts total chunk bytes, including headers, and warms the
    /// chunk cache during construction. It must be `0` or at least 512 bytes.
    /// One capacity knob covers references and smart pointers alike.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::builder().with_capacity(4096).build();
    /// assert_eq!(*arena.alloc(7), 7);
    /// ```
    #[must_use]
    #[inline]
    pub const fn with_capacity(mut self, bytes: usize) -> Self {
        self.capacity = bytes;
        self
    }

    /// Replaces the backing allocator without changing the other settings.
    ///
    /// # Example
    ///
    /// ```
    /// use allocator_api2::alloc::Global;
    /// let arena = multitude::Arena::builder().allocator_in(Global).build();
    /// let _: &Global = arena.allocator();
    /// ```
    #[must_use]
    #[inline]
    pub fn allocator_in<A2: Allocator + Clone>(self, allocator: A2) -> ArenaBuilder<A2> {
        ArenaBuilder {
            allocator,
            max_normal_alloc: self.max_normal_alloc,
            byte_budget: self.byte_budget,
            capacity: self.capacity,
            _phantom: PhantomData,
        }
    }

    /// Validates settings owned by the builder. The arena validates its
    /// allocator-specific normal-allocation cutoff during construction.
    #[cold]
    fn validate(&self) {
        assert!(
            self.capacity == 0 || self.capacity >= MIN_CHUNK_BYTES,
            "with_capacity(bytes) must be either 0 or at least {MIN_CHUNK_BYTES}, got {}",
            self.capacity,
        );
    }

    /// Consume this builder and produce a configured [`Arena`].
    ///
    /// # Panics
    ///
    /// Panics if any builder knob is out of range, or if the backing
    /// allocator fails while preallocating chunks.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::builder().with_capacity(4096).build();
    /// assert_eq!(*arena.alloc(1), 1);
    /// ```
    #[must_use]
    #[cold]
    pub fn build(self) -> Arena<A>
    where
        A: 'static,
    {
        match self.try_build() {
            Ok(a) => a,
            Err(_) => panic_build(),
        }
    }

    /// Fallible variant of [`Self::build`].
    ///
    /// # Panics
    ///
    /// Panics if any builder knob is out of range. Allocator failures during
    /// preallocation are returned as [`AllocError`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails while
    /// preallocating chunks.
    ///
    /// # Example
    ///
    /// ```
    /// fn example() -> Result<(), multitude::AllocError> {
    ///     let arena = multitude::Arena::builder()
    ///         .with_capacity(4096)
    ///         .try_build()?;
    ///     assert_eq!(*arena.try_alloc(2)?, 2);
    ///     Ok(())
    /// }
    /// example().unwrap();
    /// ```
    #[cold]
    pub fn try_build(self) -> Result<Arena<A>, AllocError>
    where
        A: 'static,
    {
        self.validate();
        let capacity = resolve_preallocation(self.capacity);
        // #[gamma::skip(try.propagate_to_unwrap, reason = "try_from_config only constructs provider and empty state and unconditionally returns Ok; preallocation errors below still propagate")]
        let arena = Arena::try_from_config(self.allocator, self.max_normal_alloc, self.byte_budget)?;
        if let Some((class, count)) = capacity {
            for _ in 0..count.get() {
                arena.preallocate_one(class)?;
            }
        }
        Ok(arena)
    }
}

/// Resolves shared arena preallocation bytes into a class and positive count.
pub(crate) fn resolve_preallocation(capacity: usize) -> Option<(SizeClass, NonZeroUsize)> {
    if capacity == 0 {
        return None;
    }

    let target_class = SizeClass::min_for_bytes(capacity).min(SizeClass::MAX);
    let count = capacity.div_ceil(target_class.bytes());
    let count = NonZeroUsize::new(count).expect("a nonzero capacity divided by a positive chunk class cannot yield zero");
    Some((target_class, count))
}

#[expect(
    clippy::missing_fields_in_debug,
    reason = "Allocator and PhantomData fields are not useful in debug output"
)]
impl<A: Allocator + Clone> fmt::Debug for ArenaBuilder<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let full_name = type_name::<Self>();
        let name = full_name
            .split('<')
            .next()
            .expect("type names are nonempty")
            .rsplit("::")
            .next()
            .expect("type names contain a final identifier");
        f.debug_struct(name)
            .field("max_normal_alloc", &self.max_normal_alloc)
            .field("byte_budget", &self.byte_budget)
            .field("capacity", &self.capacity)
            .finish()
    }
}

#[cold]
#[inline(never)]
#[expect(clippy::panic, reason = "panicking constructor matches Arena's allocation panic style")]
fn panic_build() -> ! {
    panic!("multitude::ArenaBuilder::build: backing allocator failed");
}
