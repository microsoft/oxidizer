// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::UnsafeCell;
use std::fmt;
use std::ops::Deref;
use std::sync::OnceLock as StdOnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::telemetry::{self, EventKind};

/// A cell that can be initialized exactly once.
pub struct OnceLock<T> {
    inner: StdOnceLock<T>,
    initializing: AtomicBool,
}

impl<T> OnceLock<T> {
    /// Creates an empty cell.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            inner: StdOnceLock::new(),
            initializing: AtomicBool::new(false),
        }
    }

    /// Returns the stored value, if initialized.
    #[track_caller]
    pub fn get(&self) -> Option<&T> {
        let value = self.inner.get();
        if value.is_some() {
            self.record(EventKind::OnceAccess);
        }
        value
    }

    /// Returns mutable access to the stored value, if initialized.
    pub fn get_mut(&mut self) -> Option<&mut T> {
        self.inner.get_mut()
    }

    /// Stores `value` if the cell is empty.
    ///
    /// # Errors
    ///
    /// Returns `value` when the cell has already been initialized.
    #[track_caller]
    pub fn set(&self, value: T) -> Result<(), T> {
        let result = self.inner.set(value);
        if result.is_ok() {
            self.record(EventKind::OnceInitialize);
        }
        result
    }

    /// Returns the stored value, initializing it with `initialize` if needed.
    #[track_caller]
    pub fn get_or_init<F>(&self, initialize: F) -> &T
    where
        F: FnOnce() -> T,
    {
        if let Some(value) = self.inner.get() {
            // Match std's unused-initializer drop before the access event.
            drop(initialize);
            self.record(EventKind::OnceAccess);
            return value;
        }
        self.initialize(initialize)
    }

    #[cold]
    #[track_caller]
    fn initialize<F>(&self, initialize: F) -> &T
    where
        F: FnOnce() -> T,
    {
        let location = std::panic::Location::caller();
        if self.initializing.load(Ordering::Acquire) {
            self.record_at(EventKind::OnceContention, location);
        }

        let value = self.inner.get_or_init(|| {
            self.initializing.store(true, Ordering::Release);
            let reset = InitializingReset(&self.initializing);
            let value = initialize();
            self.record_at(EventKind::OnceInitialize, location);
            drop(reset);
            value
        });
        self.record_at(EventKind::OnceAccess, location);
        value
    }

    /// Blocks until the cell is initialized and returns the stored value.
    #[track_caller]
    pub fn wait(&self) -> &T {
        if self.inner.get().is_none() {
            self.record(EventKind::OnceContention);
        }
        let value = self.inner.wait();
        self.record(EventKind::OnceAccess);
        value
    }

    /// Takes the stored value, leaving the cell empty.
    pub fn take(&mut self) -> Option<T> {
        self.inner.take()
    }

    /// Consumes the cell and returns its stored value.
    pub fn into_inner(self) -> Option<T> {
        self.inner.into_inner()
    }

    fn peek(&self) -> Option<&T> {
        self.inner.get()
    }

    #[track_caller]
    fn record(&self, kind: EventKind) {
        telemetry::record(kind, std::ptr::from_ref(self).cast::<()>());
    }

    fn record_at(&self, kind: EventKind, location: &'static std::panic::Location<'static>) {
        telemetry::record_at(kind, std::ptr::from_ref(self).cast::<()>(), location);
    }
}

impl<T> Default for OnceLock<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Clone> Clone for OnceLock<T> {
    fn clone(&self) -> Self {
        self.inner.get().cloned().map_or_else(Self::new, Self::from)
    }
}

impl<T: fmt::Debug> fmt::Debug for OnceLock<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("OnceLock").field(&self.inner).finish()
    }
}

impl<T: PartialEq> PartialEq for OnceLock<T> {
    fn eq(&self, other: &Self) -> bool {
        self.inner == other.inner
    }
}

impl<T: Eq> Eq for OnceLock<T> {}

impl<T> From<T> for OnceLock<T> {
    fn from(value: T) -> Self {
        Self {
            inner: StdOnceLock::from(value),
            initializing: AtomicBool::new(false),
        }
    }
}

struct InitializingReset<'a>(&'a AtomicBool);

impl Drop for InitializingReset<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// A lazily initialized value.
pub struct LazyLock<T, F = fn() -> T> {
    value: OnceLock<T>,
    initialize: UnsafeCell<Option<F>>,
}

// SAFETY: ownership of the initializer and initialized value can move between threads.
unsafe impl<T: Send, F: Send> Send for LazyLock<T, F> {}
// SAFETY: `OnceLock` serializes initialization and only the initializer accesses `initialize`.
unsafe impl<T: Send + Sync, F: Send> Sync for LazyLock<T, F> {}

impl<T, F> LazyLock<T, F>
where
    F: FnOnce() -> T,
{
    /// Creates a lazily initialized value.
    #[must_use]
    pub const fn new(initialize: F) -> Self {
        Self {
            value: OnceLock::new(),
            initialize: UnsafeCell::new(Some(initialize)),
        }
    }

    /// Forces initialization and returns the value.
    ///
    /// # Panics
    ///
    /// Panics if an earlier initialization attempt panicked.
    #[track_caller]
    pub fn force(this: &Self) -> &T {
        this.value.get_or_init(|| {
            // SAFETY: `OnceLock` invokes this closure exclusively.
            let initialize = unsafe { &mut *this.initialize.get() }
                .take()
                .expect("a panicking LazyLock initializer permanently consumes the initializer");
            initialize()
        })
    }
}

impl<T, F> Deref for LazyLock<T, F>
where
    F: FnOnce() -> T,
{
    type Target = T;

    #[track_caller]
    fn deref(&self) -> &Self::Target {
        Self::force(self)
    }
}

impl<T: fmt::Debug, F> fmt::Debug for LazyLock<T, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.value.peek() {
            Some(value) => f.debug_tuple("LazyLock").field(value).finish(),
            None => f.write_str("LazyLock(<uninitialized>)"),
        }
    }
}

impl<T: Default> Default for LazyLock<T> {
    fn default() -> Self {
        Self::new(T::default)
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::Ordering;

    use super::OnceLock;

    #[cfg(any(test, feature = "seismograph"))]
    #[test]
    fn initializing_private_flag_records_exactly_one_contention_event() {
        use seismograph::recorder::event::EventKind;

        crate::telemetry_test_util::enable_recording();
        let count = || crate::telemetry_test_util::recorded_test_events(EventKind::OnceContention);
        let before = count();
        let cell = OnceLock::new();
        cell.initializing.store(true, Ordering::Release);
        assert_eq!(cell.get_or_init(|| 7), &7);
        assert!(!cell.initializing.load(Ordering::Acquire));
        assert_eq!(count() - before, 1);
        assert_eq!(cell.get_or_init(|| panic!("the initialized value must be reused")), &7);
        assert_eq!(count() - before, 1);
    }

    #[test]
    fn once_initializing_flag_is_true_only_during_initializer() {
        let cell = OnceLock::new();
        assert!(!cell.initializing.load(Ordering::Acquire));
        assert_eq!(
            *cell.get_or_init(|| {
                assert!(cell.initializing.load(Ordering::Acquire));
                7
            }),
            7
        );
        assert!(!cell.initializing.load(Ordering::Acquire));
    }

    #[test]
    fn successful_set_stores_the_value_and_rejects_replacement() {
        let once = OnceLock::new();

        assert_eq!(once.set(7), Ok(()));
        assert_eq!(once.get(), Some(&7));
        assert_eq!(once.set(9), Err(9));
    }

    #[test]
    fn equality_distinguishes_different_values() {
        assert_ne!(OnceLock::from(7), OnceLock::from(9));
    }

    #[test]
    fn panicking_initializer_clears_the_initializing_marker() {
        let once = OnceLock::<usize>::new();

        let panic = catch_unwind(AssertUnwindSafe(|| {
            once.get_or_init(|| panic!("initializer panic"));
        }));

        assert!(panic.is_err());
        assert!(!once.initializing.load(Ordering::Acquire));
    }
}
