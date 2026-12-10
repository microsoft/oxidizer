// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.
//! `&str` allocation API on [`LocalArena`].
//!
//! `LocalBox<str, A>`, `LocalRc<str, A>`, and `LocalRc<str, A>` use a length-prefixed
//! payload (`[usize len][utf8 bytes]`, prefix unaligned — see
//! [`super::alloc_prefixed`]) and have thin 8-byte handles on 64-bit targets.
//! `LocalRc` and `LocalRc` additionally place a shared strong count before the length.

use core::ptr::NonNull;

use allocator_api2::alloc::Allocator;

use super::{ExpectAlloc, LocalArena};
use crate::internal::thin_dst::{LocalStrong, Strong};
use crate::{Alloc, AllocError, LocalBox, LocalRc};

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

    /// Copy `s` into an arena-backed [`LocalRc<str, A>`](crate::LocalRc).
    ///
    /// `LocalRc<str, A>` is a thin 8-byte refcounted smart pointer to the UTF-8
    /// data in the arena. Clone is **O(1)**.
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
    /// let s = arena.alloc_str_rc("hello");
    /// assert_eq!(&*s, "hello");
    /// ```

    /// Copy `s` into the arena and return a [`LocalBox<str, A>`](crate::LocalBox) smart pointer.
    ///
    /// `LocalBox<str, A>` is a thin 8-byte owned, mutable string. Compared
    /// to [`Self::alloc_str_rc`]: the box is `!Clone` (single-owner)
    /// but supports `&mut str` access and releases its chunk hold the
    /// moment it is dropped.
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
    /// let Ok(value) = arena.try_alloc_str_rc("shared") else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, "shared");
    /// ```

    /// Copy `s` into an arena-backed [`LocalRc<str, A>`](crate::LocalRc).
    ///
    /// Like [`Self::alloc_str_rc`] but `LocalRc<str>` is `!Send`/`!Sync`, with
    /// cheaper (non-atomic) clone/drop and slightly tighter packing.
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
        self.impl_alloc_str_smart::<LocalStrong>(s.as_ref())
    }

    /// Copy `s` (UTF-8 bytes) into a strong-prefixed chunk allocation and adopt
    /// the payload into `S`'s thin string smart pointer ([`LocalRc<str>`] or
    /// [`LocalRc<str>`]). The payload is laid out exactly like an `[u8]` slice
    /// (length prefix + bytes); the smart pointer reinterprets it as `str`.
    fn impl_alloc_str_smart<S: Strong>(&self, s: &str) -> Result<LocalRc<str, A>, AllocError> {
        let thin = self.impl_alloc_prefixed_shared_arc::<S, u8>(s.as_bytes())?;
        // SAFETY: `impl_alloc_prefixed_shared_arc` returns a thin pointer to a
        // `len`-prefixed UTF-8 byte payload whose chunk prefix holds a strong
        // count of 1 and whose chunk it took a `+1` on, all within the chunk's
        // first tile. `str` and `[u8]` share that storage layout, so adopting it
        // as `LocalRc<str, A>` (which reads the byte length as the `str`
        // metadata) is sound — exactly `S::adopt`'s contract.
        Ok(unsafe { LocalRc::from_raw(thin.cast::<u8>()) })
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

    // Forced inlining removes this adapter from every arena-backed string
    // field; the ECS refresh benchmark measures 506,550 fewer instructions
    // (1.33%) than leaving it out of line.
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
            if self.is_oversized(len) {
                let ptr = self.alloc_oversized_local_with(len, |mutator| {
                    let ticket = mutator.try_alloc_bytes(len).expect("dedicated oversized chunk sized to fit string");
                    // `init_copy_from_str` returns `&mut str` bound to the
                    // mutator's borrow; we hand back a raw pointer + len so
                    // the lifetime can be re-attached to `&LocalArena` once the
                    // mutator is parked in `retired_local`.
                    let r: &mut str = ticket.init_copy_from_str(s);
                    NonNull::from(r)
                })?;
                // SAFETY: chunk retained in `retired_local` for `&self`;
                // the bytes are valid UTF-8 (copied from `s`).
                return Ok(unsafe { &mut *ptr.as_ptr() });
            }
            self.refill(len)?;
        }
    }
}
