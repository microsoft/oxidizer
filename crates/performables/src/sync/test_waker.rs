// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Test wakers that count how often primitives clone and wake them.

use std::marker::PhantomData;
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{RawWaker, RawWakerVTable, Waker};

/// Clone and wake counts that a test waker shares with all of its clones.
#[derive(Debug, Default)]
pub(crate) struct WakerCounts {
    clones: AtomicUsize,
    wakes: AtomicUsize,
}

impl WakerCounts {
    pub(crate) fn clones(&self) -> usize {
        self.clones.load(Ordering::Relaxed)
    }

    pub(crate) fn wakes(&self) -> usize {
        self.wakes.load(Ordering::Relaxed)
    }
}

/// Returns a waker whose clones all `will_wake` each other, like a task waker.
pub(crate) fn counting_waker(counts: &Arc<WakerCounts>) -> Waker {
    let data = Arc::into_raw(Arc::clone(counts)).cast::<()>();
    // SAFETY: COUNTING keeps exactly one strong reference for each raw waker.
    unsafe { Waker::from_raw(RawWaker::new(data, &COUNTING)) }
}

unsafe fn counting_clone(data: *const ()) -> RawWaker {
    // SAFETY: `data` came from `Arc::into_raw`, and the source waker keeps it alive.
    let counts = unsafe { &*data.cast::<WakerCounts>() };
    counts.clones.fetch_add(1, Ordering::Relaxed);
    // SAFETY: the new raw waker takes ownership of the added strong reference.
    unsafe { Arc::increment_strong_count(data.cast::<WakerCounts>()) };
    RawWaker::new(data, &COUNTING)
}

unsafe fn counting_wake(data: *const ()) {
    // SAFETY: a consuming wake owns one strong reference.
    let counts = unsafe { Arc::from_raw(data.cast::<WakerCounts>()) };
    counts.wakes.fetch_add(1, Ordering::Relaxed);
}

unsafe fn counting_wake_by_ref(data: *const ()) {
    // SAFETY: the waker owns a strong reference for the duration of this call.
    unsafe { &*data.cast::<WakerCounts>() }.wakes.fetch_add(1, Ordering::Relaxed);
}

unsafe fn counting_drop(data: *const ()) {
    // SAFETY: dropping a raw waker releases its strong reference.
    drop(unsafe { Arc::from_raw(data.cast::<WakerCounts>()) });
}

static COUNTING: RawWakerVTable = RawWakerVTable::new(counting_clone, counting_wake, counting_wake_by_ref, counting_drop);

/// The number of clones after which a [`distinct_waker`] clone panics.
const DISTINCT_CLONE_LIMIT: usize = 16;

/// Returns a waker whose clones never `will_wake` each other.
///
/// Each clone owns a separate allocation. Cloning panics after
/// `DISTINCT_CLONE_LIMIT` clones, so a poll that keeps replacing its stored
/// waker fails instead of looping.
pub(crate) fn distinct_waker(counts: &Arc<WakerCounts>) -> Waker {
    let data = Box::into_raw(Box::new(Arc::clone(counts))).cast::<()>();
    // SAFETY: DISTINCT frees each allocation exactly once.
    unsafe { Waker::from_raw(RawWaker::new(data, &DISTINCT)) }
}

unsafe fn distinct_clone(data: *const ()) -> RawWaker {
    // SAFETY: `data` is a live `Box<Arc<WakerCounts>>` owned by the source waker.
    let counts = unsafe { &*data.cast::<Arc<WakerCounts>>() };
    let clones = counts.clones.fetch_add(1, Ordering::Relaxed) + 1;
    assert!(
        clones <= DISTINCT_CLONE_LIMIT,
        "a poll must replace its stored waker a bounded number of times"
    );
    RawWaker::new(Box::into_raw(Box::new(Arc::clone(counts))).cast(), &DISTINCT)
}

unsafe fn distinct_wake(data: *const ()) {
    // SAFETY: a consuming wake owns the allocation.
    let counts = unsafe { Box::from_raw(data.cast_mut().cast::<Arc<WakerCounts>>()) };
    counts.wakes.fetch_add(1, Ordering::Relaxed);
}

unsafe fn distinct_wake_by_ref(data: *const ()) {
    // SAFETY: the waker owns the live allocation for the duration of this call.
    unsafe { &*data.cast::<Arc<WakerCounts>>() }.wakes.fetch_add(1, Ordering::Relaxed);
}

unsafe fn distinct_drop(data: *const ()) {
    // SAFETY: dropping a raw waker releases its allocation.
    drop(unsafe { Box::from_raw(data.cast_mut().cast::<Arc<WakerCounts>>()) });
}

static DISTINCT: RawWakerVTable = RawWakerVTable::new(distinct_clone, distinct_wake, distinct_wake_by_ref, distinct_drop);

/// The task whose counts the clones of a [`SharedPollingWaker`] use.
pub(crate) type CurrentTask = std::sync::Mutex<Arc<WakerCounts>>;

/// A waker with one address for every task, like the waker of an executor that
/// points at the task that it polls.
///
/// A clone is a [`counting_waker`] of the task in the borrowed `CurrentTask`
/// when the clone is made, so clones do not `will_wake` this waker. Wakes of
/// this waker itself do nothing. The waker points at the borrowed task cell, so
/// the wrapper only lends `&Waker` while it borrows that cell.
pub(crate) struct SharedPollingWaker<'a> {
    waker: Waker,
    _current: PhantomData<&'a CurrentTask>,
}

impl Deref for SharedPollingWaker<'_> {
    type Target = Waker;

    fn deref(&self) -> &Waker {
        &self.waker
    }
}

/// Returns a [`SharedPollingWaker`] that points at `current`.
pub(crate) fn shared_polling_waker(current: &CurrentTask) -> SharedPollingWaker<'_> {
    let data = std::ptr::from_ref(current).cast::<()>();
    SharedPollingWaker {
        // SAFETY: SHARED_POLLING only reads `current` through `data`, and the
        // wrapper borrows `current` for as long as it lends the waker.
        waker: unsafe { Waker::from_raw(RawWaker::new(data, &SHARED_POLLING)) },
        _current: PhantomData,
    }
}

unsafe fn shared_polling_clone(data: *const ()) -> RawWaker {
    // SAFETY: `data` points at the `CurrentTask` that the `SharedPollingWaker` borrows.
    let current = unsafe { &*data.cast::<CurrentTask>() };
    let counts = Arc::clone(&current.lock().expect("a test does not panic while it holds the current task"));
    counts.clones.fetch_add(1, Ordering::Relaxed);
    RawWaker::new(Arc::into_raw(counts).cast(), &COUNTING)
}

unsafe fn shared_polling_ignore(_data: *const ()) {}

static SHARED_POLLING: RawWakerVTable = RawWakerVTable::new(
    shared_polling_clone,
    shared_polling_ignore,
    shared_polling_ignore,
    shared_polling_ignore,
);

type DropHook = std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>;

/// Returns a waker whose clones share `on_drop`, which runs when the first of
/// them drops. Its wakes do nothing.
///
/// A test uses it to change a primitive at the moment the primitive drops a
/// replaced waker, which it does outside its lock.
pub(crate) fn drop_hook_waker(on_drop: impl FnOnce() + Send + 'static) -> Waker {
    let hook: Arc<DropHook> = Arc::new(std::sync::Mutex::new(Some(Box::new(on_drop))));
    // SAFETY: DROP_HOOK keeps exactly one strong reference for each raw waker.
    unsafe { Waker::from_raw(RawWaker::new(Arc::into_raw(hook).cast(), &DROP_HOOK)) }
}

unsafe fn drop_hook_clone(data: *const ()) -> RawWaker {
    // SAFETY: `data` came from `Arc::into_raw`, and the source waker keeps it alive.
    unsafe { Arc::increment_strong_count(data.cast::<DropHook>()) };
    RawWaker::new(data, &DROP_HOOK)
}

unsafe fn drop_hook_drop(data: *const ()) {
    // SAFETY: dropping a raw waker releases its strong reference.
    let hook = unsafe { Arc::from_raw(data.cast::<DropHook>()) };
    let on_drop = hook
        .lock()
        .expect("a drop hook runs once and does not panic while it holds the lock")
        .take();
    if let Some(on_drop) = on_drop {
        on_drop();
    }
}

unsafe fn drop_hook_wake_by_ref(_data: *const ()) {}

static DROP_HOOK: RawWakerVTable = RawWakerVTable::new(drop_hook_clone, drop_hook_drop, drop_hook_wake_by_ref, drop_hook_drop);
