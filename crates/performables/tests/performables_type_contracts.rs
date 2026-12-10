// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests public synchronization and affinity type-system contracts.

use std::cell::Cell;
use std::panic::{RefUnwindSafe, UnwindSafe};

use performables::arc::{Arc, PerNuma, PerProcess, PerThread};
use performables::sync::barrier::Barrier;
use performables::sync::channel::{OneshotReceiver, OneshotSender};
use performables::sync::condition::Condvar;
use performables::sync::lock::{RwLock, RwLockReadGuard, RwLockWriteGuard};
use performables::sync::mutex::{Mutex, MutexGuard};
use performables::sync::notify::{Notify, NotifyWait};
use performables::sync::{Async, Mode, Sync};
use static_assertions::{assert_impl_all, assert_not_impl_any};
use thread_aware_core::ThreadAware;

assert_not_impl_any!(MutexGuard<'static, u64>: Send);
assert_not_impl_any!(RwLockReadGuard<'static, u64>: Send);
assert_not_impl_any!(RwLockWriteGuard<'static, u64>: Send);

assert_impl_all!(Arc<u64, PerThread>: ThreadAware);
assert_impl_all!(Arc<u64, PerNuma>: ThreadAware);
assert_not_impl_any!(Arc<u64, PerProcess>: ThreadAware);
assert_not_impl_any!(Arc<Cell<u64>, PerThread>: ThreadAware);
assert_not_impl_any!(Arc<Cell<u64>, PerNuma>: ThreadAware);

assert_impl_all!(Notify<Sync>: UnwindSafe, RefUnwindSafe);
assert_impl_all!(Notify<Async>: UnwindSafe, RefUnwindSafe);
assert_impl_all!(NotifyWait<'static>: UnwindSafe, RefUnwindSafe);
assert_impl_all!(OneshotSender<Cell<u64>>: UnwindSafe, RefUnwindSafe);
assert_impl_all!(OneshotReceiver<Cell<u64>>: UnwindSafe, RefUnwindSafe);

struct MissingAsyncMethod;

/// Provides methods only when the library type has no inherent async method.
///
/// An inherent method would take precedence in method lookup and make the
/// `MissingAsyncMethod` type assertion fail.
trait LockFallback {
    fn lock_async(&self) -> MissingAsyncMethod {
        MissingAsyncMethod
    }

    fn read_async(&self) -> MissingAsyncMethod {
        MissingAsyncMethod
    }

    fn write_async(&self) -> MissingAsyncMethod {
        MissingAsyncMethod
    }
}

impl LockFallback for Mutex<u64, Sync> {}
impl LockFallback for RwLock<u64, Sync> {}

trait CondvarFallback {
    fn wait_async(&self, _guard: MutexGuard<'_, u64, Sync>) -> MissingAsyncMethod {
        MissingAsyncMethod
    }
}

impl CondvarFallback for Condvar<Sync> {}

trait BarrierFallback {
    fn wait_async(&self) -> MissingAsyncMethod {
        MissingAsyncMethod
    }
}

impl BarrierFallback for Barrier<Sync> {}

/// Requires each release method to keep its inferred capability parameter.
///
/// `_` infers the private capability type from `Mode::mutex_release` and the
/// related functions. The assignment asserts that each signature has that
/// second parameter.
fn require_release_capability_parameter<M: Mode>() {
    let _: fn(&mut MutexGuard<'_, u64, M>, _) = M::mutex_release::<u64>;
    let _: fn(&mut RwLockReadGuard<'_, u64, M>, _) = M::rwlock_release_read::<u64>;
    let _: fn(&mut RwLockWriteGuard<'_, u64, M>, _) = M::rwlock_release_write::<u64>;
}

#[test]
fn sync_types_do_not_expose_async_wait_methods() {
    let mutex = Mutex::<u64, Sync>::new(0);
    let _: MissingAsyncMethod = mutex.lock_async();

    let lock = RwLock::<u64, Sync>::new(0);
    let _: MissingAsyncMethod = lock.read_async();
    let _: MissingAsyncMethod = lock.write_async();

    let condition = Condvar::<Sync>::new();
    let check_wait = || {
        let _: MissingAsyncMethod = condition.wait_async(mutex.lock());
    };
    _ = check_wait;

    let barrier = Barrier::<Sync>::new(1);
    let _: MissingAsyncMethod = barrier.wait_async();
}

#[test]
fn async_types_expose_async_wait_methods() {
    let mutex = Mutex::<u64, Async>::new(0);
    drop(mutex.lock_async());

    let lock = RwLock::<u64, Async>::new(0);
    drop(lock.read_async());
    drop(lock.write_async());

    let condition = Condvar::<Async>::new();
    let check_wait = || {
        drop(condition.wait_async(mutex.lock()));
    };
    _ = check_wait;

    let barrier = Barrier::<Async>::new(1);
    drop(barrier.wait_async());
}

#[test]
fn release_functions_require_the_private_capability() {
    require_release_capability_parameter::<Sync>();
    require_release_capability_parameter::<Async>();
}

#[test]
fn per_numa_arc_constructs_non_sync_values_for_local_use() {
    let value = Arc::<Cell<u64>, PerNuma>::new_with(|| Cell::new(42));

    assert_eq!(value.get(), 42);
}
