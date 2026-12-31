// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::OnceCell;
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::pin::Pin;
use std::ptr::{self, NonNull};
use std::rc::Rc;

use plurality::{Arc as PoolArc, coerce};

use crate::TypeErasedTask;

/// Stores an immutable, uncounted handle template inside its pinned task.
///
/// Counted handles and owned raw pointers keep the task alive. The template is never dropped.
/// This keeps raw ownership private without a detached allocation or new plurality APIs.
/// Only the owner accesses the cell, initializing it before publishing any task pointer.
/// Remote owners read the immutable template directly through that published pointer.
pub(crate) type TaskHandleSlot = OnceCell<ManuallyDrop<TaskHandleTemplate>>;

#[derive(derive_more::Debug)]
pub(crate) struct TaskHandleTemplate {
    #[debug(skip)]
    inner: Pin<PoolArc<dyn TypeErasedTask>>,
}

/// A counted owner of a pinned, type-erased task allocation.
///
/// Clones retain the pinned pooled task allocation. Task methods remain owner-thread-only even
/// when a waker or remote notification carries a strong reference across threads.
/// Each handle directly owns a pinned pooled Arc. Raw owners use the embedded handle template.
#[derive(Clone)]
pub(crate) struct TaskHandle {
    inner: Pin<PoolArc<dyn TypeErasedTask>>,
    _owner_thread: PhantomData<Rc<()>>,
}

impl TaskHandle {
    pub(crate) fn new<T: TypeErasedTask + 'static>(inner: Pin<PoolArc<T>>) -> Self {
        let handle = Self {
            inner: PoolArc::unsize_pin(inner, coerce!(dyn TypeErasedTask)),
            _owner_thread: PhantomData,
        };
        // SAFETY: This uncounted copy is immutable and never dropped. Only raw ownership
        // transitions can copy it into an owner and transfer an already counted reference.
        // The handle contains only a pinned Global-allocator pooled Arc, not per-handle resources.
        let template = ManuallyDrop::new(TaskHandleTemplate {
            // SAFETY: The immutable template is never dropped and represents no additional owner.
            inner: unsafe { ptr::read(&raw const handle.inner) },
        });
        let initialized = handle.inner.as_ref().get_ref().handle_slot().set(template);
        assert!(initialized.is_ok(), "task ownership must be initialized exactly once");
        handle
    }

    pub(crate) fn as_ptr(&self) -> TaskPtr {
        let template = self
            .inner
            .as_ref()
            .get_ref()
            .handle_slot()
            .get()
            .expect("task ownership is initialized before publishing task pointers");
        TaskPtr {
            template: NonNull::from(&**template),
        }
    }

    pub(crate) fn into_raw(self) -> TaskPtr {
        let pointer = self.as_ptr();
        std::mem::forget(self);
        pointer
    }

    /// # Safety
    ///
    /// The caller must access the task only on its creating thread and must not poll or abort
    /// it reentrantly while its payload is borrowed. This owner keeps the task alive for the borrow.
    #[must_use]
    pub(crate) unsafe fn as_task(&self) -> Pin<&dyn TypeErasedTask> {
        self.inner.as_ref()
    }
}

/// Non-owning identity for a task's immutable handle template.
///
/// Copying a pointer never acquires ownership. A counted strong reference must protect every
/// dereference. Raw wakers and the intrusive list separately account for their owned references.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct TaskPtr {
    template: NonNull<TaskHandleTemplate>,
}

impl TaskPtr {
    /// # Safety
    ///
    /// An existing strong reference must keep the initialized task alive throughout this call.
    pub(crate) unsafe fn increment_strong(self) {
        // SAFETY: The caller keeps the initialized task alive while acquiring the new reference.
        // Forgetting this owner transfers its counted reference to the caller.
        std::mem::forget(unsafe { self.retain_remote() });
    }

    /// # Safety
    ///
    /// The caller must transfer exactly one owned strong reference to a live, pinned task.
    pub(crate) unsafe fn into_handle(self) -> TaskHandle {
        // SAFETY: The transferred strong reference keeps the immutable template alive for this
        // read.
        let template = unsafe { self.template.as_ref() };
        // SAFETY: The copy receives the transferred reference, not an additional reference, and
        // no borrow into the allocation exists before the returned owner can reclaim it.
        let inner = unsafe { ptr::read(&raw const template.inner) };
        TaskHandle {
            inner,
            _owner_thread: PhantomData,
        }
    }

    /// # Safety
    ///
    /// The caller must keep the initialized task alive for the borrow and access it only on
    /// its creating thread, without violating the task's payload and intrusive-link aliasing rules.
    #[must_use]
    pub(crate) unsafe fn as_task(&self) -> Pin<&dyn TypeErasedTask> {
        // SAFETY: The caller keeps the immutable template and task alive for the returned borrow
        // and guarantees owner-thread-only payload and link access.
        unsafe { self.template.as_ref() }.inner.as_ref()
    }

    /// # Safety
    ///
    /// An existing strong reference must keep the initialized task alive throughout this call.
    pub(crate) unsafe fn retain(self) -> TaskHandle {
        // SAFETY: The caller keeps the immutable template alive while cloning its handle.
        let template = unsafe { self.template.as_ref() };
        TaskHandle {
            inner: template.inner.clone(),
            _owner_thread: PhantomData,
        }
    }

    /// # Safety
    ///
    /// An existing strong reference must keep the initialized task alive throughout this call.
    pub(crate) unsafe fn retain_remote(self) -> RemoteTaskHandle {
        // SAFETY: The caller keeps the immutable template alive while cloning its handle.
        let template = unsafe { self.template.as_ref() };
        RemoteTaskHandle {
            inner: template.inner.clone(),
        }
    }

    /// # Safety
    ///
    /// The caller must transfer exactly one owned strong reference to a live, pinned task.
    pub(crate) unsafe fn into_remote(self) -> RemoteTaskHandle {
        // SAFETY: The transferred reference keeps the immutable template live for this read.
        let template = unsafe { self.template.as_ref() };
        // SAFETY: The copy receives the transferred reference rather than adding a reference.
        let inner = unsafe { ptr::read(&raw const template.inner) };
        RemoteTaskHandle { inner }
    }
}

#[derive(Clone)]
pub(crate) struct RemoteTaskHandle {
    inner: Pin<PoolArc<dyn TypeErasedTask>>,
}

impl RemoteTaskHandle {
    /// # Safety
    ///
    /// The caller must be the task's owner thread and must not violate payload aliasing rules.
    pub(crate) unsafe fn as_task(&self) -> Pin<&dyn TypeErasedTask> {
        self.inner.as_ref()
    }

    /// # Safety
    ///
    /// The caller must be the task's owner thread.
    pub(crate) unsafe fn into_owner(self) -> TaskHandle {
        TaskHandle {
            inner: self.inner,
            _owner_thread: PhantomData,
        }
    }
}

// SAFETY: Remote threads can read the immutable template for reference-count operations while
// a counted owner keeps it live. Task payload and link access remains an unsafe owner-thread operation.
unsafe impl Send for TaskPtr {}
// SAFETY: Same invariant as `Send`.
unsafe impl Sync for TaskPtr {}

impl std::fmt::Debug for TaskHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("TaskHandle").field(&self.as_ptr()).finish()
    }
}

#[cfg(test)]
// Public task handles do not expose raw ownership, reference counts, or internal formatting.
mod tests {
    use plurality::MultiPool;
    use static_assertions::assert_not_impl_any;

    use super::*;

    #[test]
    fn owner_handle_is_thread_affine() {
        assert_not_impl_any!(TaskHandle: Send, Sync);
    }

    #[test]
    fn raw_ownership_preserves_identity_and_debug_formats() {
        let pool = MultiPool::new();
        let handle = crate::allocate_test_task_in(&pool);
        let pointer = handle.as_ptr();
        assert_eq!(format!("{handle:?}"), format!("TaskHandle({pointer:?})"));
        let template = handle.inner.as_ref().get_ref().handle_slot().get().unwrap();
        assert!(!format!("{:?}", **template).is_empty());

        let owned = handle.into_raw();
        assert_eq!(owned, pointer);
        // SAFETY: `into_raw` transferred exactly one strong reference.
        drop(unsafe { owned.into_handle() });
        assert!(pool.is_empty());
    }

    #[test]
    #[cfg_attr(miri, ignore = "Debug snapshots run natively and under cargo careful")]
    fn task_handle_template_debug_snapshot() {
        let pool = MultiPool::new();
        let handle = crate::allocate_test_task_in(&pool);
        let template = handle.inner.as_ref().get_ref().handle_slot().get().unwrap();
        insta::assert_debug_snapshot!(**template);
    }

    #[test]
    fn different_task_pointers_are_not_equal() {
        let pool = MultiPool::new();
        let first = crate::allocate_test_task_in(&pool);
        let second = crate::allocate_test_task_in(&pool);

        assert_ne!(first.as_ptr(), second.as_ptr());

        drop((first, second));
        assert!(pool.is_empty());
    }

    #[test]
    fn mixed_owners_release_the_allocation_exactly_once() {
        let pool = MultiPool::new();
        let original = crate::allocate_test_task_in(&pool);
        let cloned = original.clone();
        let owned = cloned.into_raw();
        // SAFETY: `original` keeps the initialized template alive while acquiring another owner.
        let retained = unsafe { owned.retain() };

        drop(original);
        assert_eq!(pool.len(), 1);
        // SAFETY: `owned` carries the one reference transferred from `cloned`.
        drop(unsafe { owned.into_handle() });
        assert_eq!(pool.len(), 1);
        assert_eq!(retained.as_ptr(), owned);
        drop(retained);

        assert!(pool.is_empty());
    }
}
