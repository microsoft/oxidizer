// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.
//! `&str` allocation API on [`LocalArena`].
//!
//! `LocalBox<str, A>` and `LocalRc<str, A>` use a length-prefixed payload.
//!
//! The layout stores `[usize len][utf8 bytes]`; `LocalRc` also places its
//! strong count before the length. See [`super::alloc_prefixed`].

use core::ptr::NonNull;

use allocator_api2::alloc::Allocator;

use crate::local_arena::ExpectAlloc;
use crate::{Alloc, AllocError, LocalArena, LocalBox, LocalRc};

impl<A: Allocator + Clone> LocalArena<A> {
    /// Bump-allocate a copy of `s` and return an owning string handle.
    ///
    /// The returned [`Alloc<str>`](Alloc)'s lifetime is tied to `&self`. Like
    /// [`Self::alloc`] but for `&str`.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails.
    /// Use [`Self::try_alloc_str`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let mut s = arena.alloc_str("hello");
    /// s.make_ascii_uppercase();
    /// assert_eq!(&*s, "HELLO");
    /// ```
    pub fn alloc_str(&self, s: impl AsRef<str>) -> Alloc<'_, str> {
        self.impl_alloc_str(s.as_ref()).expect_alloc()
    }

    /// Copy `s` into the arena and return a [`LocalBox<str, A>`](crate::LocalBox) smart pointer.
    ///
    /// The box uniquely owns the string, supports exclusive string access, and
    /// releases its chunk hold when dropped. It cannot be cloned like
    /// [`Self::alloc_str_rc`].
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails.
    /// Use [`Self::try_alloc_str_box`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let mut s = arena.alloc_str_box("hello");
    /// s.make_ascii_uppercase();
    /// assert_eq!(&*s, "HELLO");
    /// ```
    pub fn alloc_str_box(&self, s: impl AsRef<str>) -> LocalBox<str, A> {
        self.try_alloc_str_box(s).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_str`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_str("fallible") else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, "fallible");
    /// ```
    pub fn try_alloc_str(&self, s: impl AsRef<str>) -> Result<Alloc<'_, str>, AllocError> {
        self.impl_alloc_str(s.as_ref())
    }

    /// Copy `s` into an arena-backed [`LocalRc<str, A>`](crate::LocalRc).
    ///
    /// `LocalRc<str>` is `!Send` and `!Sync`, with non-atomic clone and drop
    /// operations.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails.
    /// Use [`Self::try_alloc_str_rc`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_str_rc("local");
    /// assert_eq!(&*value, "local");
    /// ```
    pub fn alloc_str_rc(&self, s: impl AsRef<str>) -> LocalRc<str, A> {
        self.try_alloc_str_rc(s).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_str_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_str_rc("local") else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, "local");
    /// ```
    pub fn try_alloc_str_rc(&self, s: impl AsRef<str>) -> Result<LocalRc<str, A>, AllocError> {
        self.impl_alloc_str_smart(s.as_ref())
    }

    /// Copy `s` into a strong-prefixed chunk allocation and adopt the payload
    /// into a [`LocalRc<str>`]. The payload is laid out exactly like an
    /// `[u8]` slice (length prefix and bytes), then reinterpreted as `str`.
    #[inline]
    fn impl_alloc_str_smart(&self, s: &str) -> Result<LocalRc<str, A>, AllocError> {
        let payload = self.alloc_strong_prefixed_copy(s.as_bytes())?;
        // SAFETY: `alloc_strong_prefixed_copy` returns a pointer to a fully
        // initialized length-prefixed UTF-8 byte payload. Its allocation prefix
        // holds an initial strong count of one, and a separate reference keeps
        // the hosting local chunk alive. `str` and `[u8]` use the same payload
        // layout, so `LocalRc::from_raw` may reconstruct the string owner.
        Ok(unsafe { LocalRc::from_raw(payload) })
    }

    /// Fallible variant of [`Self::alloc_str_box`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_str_box("mutable") else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, "mutable");
    /// ```
    pub fn try_alloc_str_box(&self, s: impl AsRef<str>) -> Result<LocalBox<str, A>, AllocError> {
        self.try_alloc_str_box_ref(s.as_ref())
    }

    #[inline]
    pub(crate) fn try_alloc_str_box_ref(&self, s: &str) -> Result<LocalBox<str, A>, AllocError> {
        self.impl_alloc_prefixed_shared_bytes(s.as_bytes()).map(|ptr|
            // SAFETY: `impl_alloc_prefixed_shared_bytes` returns a thin payload
            // pointer to UTF-8 bytes copied into the arena, with the byte length
            // written into the metadata prefix and a fresh chunk `+1` adopted.
            // `str` and `[u8]` share that length-prefixed layout, so
            // `LocalBox::from_raw` reconstructs an owning `LocalBox<str>`.
            unsafe { LocalBox::from_raw(ptr) })
    }

    /// Adopting wrapper over [`Self::alloc_str_raw`]: copies `s` into a fresh
    /// arena slot and takes ownership of it in an [`Alloc`].
    fn impl_alloc_str(&self, s: &str) -> Result<Alloc<'_, str>, AllocError> {
        let slot = self.alloc_str_raw(s)?;
        // SAFETY: `alloc_str_raw` returns the unique `&mut str` for a
        // freshly-written arena slot that the arena hands out exactly once and
        // never drops itself, so `Alloc` may adopt it and own its destructor.
        Ok(unsafe { Alloc::from_mut(slot) })
    }

    /// Closure-free fast path for `alloc_str` / `try_alloc_str`. Mirrors
    /// `impl_alloc_value`: a `const PANIC: bool` parameter monomorphizes
    /// the error arm to either `panic_alloc!()` or `?`. Because `u8` has
    /// no drop, there is no `needs_drop` branch — the body is the
    /// minimal bump + memcpy + UTF-8 retag.
    fn alloc_str_raw(&self, s: &str) -> Result<&mut str, AllocError> {
        let len = s.len();
        if let Some(u) = self.try_reserve_local_bytes(len) {
            return Ok(u.init_copy_from_str(s));
        }
        self.alloc_str_refill(s)
    }

    /// Cold refill path for [`Self::alloc_str_raw`].
    #[cold]
    #[allow(
        clippy::mut_from_ref,
        reason = "internal helper hands out a fresh, disjoint arena slot per call; the returned &mut is wrapped in an owning Alloc by impl_alloc_str"
    )]
    fn alloc_str_refill(&self, s: &str) -> Result<&mut str, AllocError> {
        let len = s.len();
        loop {
            if let Some(u) = self.try_reserve_local_bytes(len) {
                return Ok(u.init_copy_from_str(s));
            }
            // #[gamma::skip(cond.always_true, reason = "A dedicated oversized chunk and a normal chunk preserve the same string bytes and arena lifetime")]
            if self.is_oversized(len) {
                let ptr = self.alloc_oversized_local_with(len, |mutator| {
                    let ticket = mutator.try_alloc_bytes(len).expect("dedicated oversized chunk sized to fit string");
                    // `init_copy_from_str` returns a reference bound to the
                    // mutator. Retain its pointer until the mutator is parked
                    // in `retired_local`, then reattach the arena lifetime.
                    NonNull::from(ticket.init_copy_from_str(s))
                })?;
                // SAFETY: chunk retained in `retired_local` for `&self`;
                // the bytes are valid UTF-8 (copied from `s`).
                return Ok(unsafe { &mut *ptr.as_ptr() });
            }
            self.refill(len)?;
        }
    }
}
