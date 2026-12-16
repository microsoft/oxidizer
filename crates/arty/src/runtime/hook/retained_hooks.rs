// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;

use super::{ErasedHookFn, Error, HookRegistration, TaskObservers, TaskSpawn, WorkerRun};

pub(crate) struct ClearedHooks {
    _task_spawn: Arc<Vec<Arc<ErasedHookFn<TaskSpawn>>>>,
    _worker_run: Vec<ErasedHookFn<WorkerRun<'static>>>,
}

#[derive(derive_more::Debug)]
pub(crate) struct RetainedHooks {
    registration: Mutex<()>,
    closed: AtomicBool,
    has_task_spawn: AtomicBool,
    task_spawn: ArcSwap<Vec<Arc<ErasedHookFn<TaskSpawn>>>>,
    worker_run: Mutex<Vec<ErasedHookFn<WorkerRun<'static>>>>,
}

impl RetainedHooks {
    pub(crate) fn new(hooks: Vec<HookRegistration>) -> Self {
        let mut task_spawn = Vec::new();
        let mut worker_run = Vec::new();
        for hook in hooks {
            match hook {
                HookRegistration::TaskSpawn(hook) => task_spawn.push(Arc::new(hook)),
                HookRegistration::WorkerRun(hook) => worker_run.push(hook),
                HookRegistration::TaskPanic(_) => {}
            }
        }
        let has_task_spawn = !task_spawn.is_empty();
        Self {
            registration: Mutex::new(()),
            closed: AtomicBool::new(false),
            has_task_spawn: AtomicBool::new(has_task_spawn),
            task_spawn: ArcSwap::from_pointee(task_spawn),
            worker_run: Mutex::new(worker_run),
        }
    }

    pub(crate) fn push(&self, hook: HookRegistration) -> bool {
        let _registration = self.registration.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        match hook {
            HookRegistration::TaskSpawn(hook) => {
                Self::push_to(&self.task_spawn, hook);
                self.has_task_spawn.store(true, Ordering::Release);
            }
            HookRegistration::WorkerRun(hook) => self.worker_run.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(hook),
            HookRegistration::TaskPanic(_) => {}
        }
        true
    }

    fn push_to<T>(hooks: &ArcSwap<Vec<Arc<T>>>, hook: T) {
        let hook = Arc::new(hook);
        hooks.rcu(move |current| {
            let mut updated = current.as_ref().clone();
            updated.push(Arc::clone(&hook));
            Arc::new(updated)
        });
    }

    pub(crate) fn has_task_spawn(&self) -> bool {
        self.has_task_spawn.load(Ordering::Acquire)
    }

    /// Runs the `TaskSpawn` hooks until one of them returns an error.
    pub(crate) fn execute_task_spawn(&self, create_event: impl FnOnce() -> TaskSpawn) -> Result<Option<TaskObservers>, Error> {
        let hooks = self.task_spawn.load();
        if hooks.is_empty() {
            return Ok(None);
        }
        let mut event = create_event();
        for hook in hooks.iter() {
            hook.execute(&mut event)?;
        }
        Ok(event.into_observers())
    }

    pub(crate) fn clear(&self) -> ClearedHooks {
        let _registration = self.registration.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.closed.store(true, Ordering::Release);
        let cleared = ClearedHooks {
            _task_spawn: self.task_spawn.swap(Arc::new(Vec::new())),
            _worker_run: std::mem::take(&mut *self.worker_run.lock().unwrap_or_else(std::sync::PoisonError::into_inner)),
        };
        self.has_task_spawn.store(false, Ordering::Release);
        cleared
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.task_spawn
            .load()
            .len()
            .saturating_add(self.worker_run.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::atomic::AtomicUsize;

    use thread_aware::{Thread, ThreadAware};

    use super::*;
    use crate::runtime::hook::{HookFn, TaskPanic, registration};

    #[derive(Clone)]
    struct Calls(Arc<AtomicUsize>);

    impl ThreadAware for Calls {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    #[test]
    fn initial_task_spawn_hooks_enable_the_global_check() {
        let task_spawn = registration(HookFn::<TaskSpawn, _>::new(
            Calls(Arc::new(AtomicUsize::new(0))),
            |_event, _calls| Ok(()),
        ));
        let worker_run = registration(HookFn::<WorkerRun, _>::new(
            Calls(Arc::new(AtomicUsize::new(0))),
            |_event, _calls| Ok(()),
        ));

        assert!(RetainedHooks::new(vec![task_spawn]).has_task_spawn());
        assert!(!RetainedHooks::new(vec![worker_run]).has_task_spawn());
    }

    #[test]
    fn publishes_executes_and_clears_snapshots() {
        let spawn_calls = Arc::new(AtomicUsize::new(0));
        let worker_run_calls = Arc::new(AtomicUsize::new(0));
        let hooks = RetainedHooks::new(Vec::new());
        assert!(!hooks.has_task_spawn());
        let created = Cell::new(false);
        drop(hooks.execute_task_spawn(|| {
            created.set(true);
            TaskSpawn::new(
                None,
                seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
            )
        }));
        assert!(!created.get());

        hooks.has_task_spawn.store(true, Ordering::Release);
        assert!(
            hooks
                .execute_task_spawn(|| {
                    created.set(true);
                    TaskSpawn::new(
                        None,
                        seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
                    )
                })
                .unwrap()
                .is_none()
        );
        assert!(!created.get());
        hooks.has_task_spawn.store(false, Ordering::Release);

        let panic_calls = Arc::new(AtomicUsize::new(0));
        let panic_hook = registration(HookFn::<TaskPanic, _>::new(Calls(Arc::clone(&panic_calls)), |_event, calls| {
            calls.0.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }));
        let panic_only = RetainedHooks::new(vec![panic_hook.clone()]);
        assert_eq!(panic_only.len(), 0);
        assert!(hooks.push(panic_hook));
        assert_eq!(hooks.len(), 0);

        assert!(hooks.push(registration(HookFn::<TaskSpawn, _>::new(
            Calls(Arc::clone(&spawn_calls)),
            |_event, calls| {
                calls.0.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
        ))));
        assert!(hooks.has_task_spawn());
        assert!(hooks.push(registration(HookFn::<WorkerRun, _>::new(
            Calls(Arc::clone(&worker_run_calls)),
            |_event, calls| {
                calls.0.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
        ))));
        drop(hooks.execute_task_spawn(|| {
            TaskSpawn::new(
                None,
                seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
            )
        }));
        drop(hooks.execute_task_spawn(|| {
            TaskSpawn::new(
                None,
                seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
            )
        }));
        assert_eq!(hooks.len(), 2);
        drop(hooks.clear());
        assert!(!hooks.has_task_spawn());
        assert!(!hooks.push(registration(HookFn::<WorkerRun, _>::new(
            Calls(Arc::clone(&worker_run_calls)),
            |_event, _calls| Ok(()),
        ))));
        assert_eq!(hooks.len(), 0);
        drop(hooks.execute_task_spawn(|| {
            created.set(true);
            TaskSpawn::new(
                None,
                seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
            )
        }));

        assert_eq!(spawn_calls.load(Ordering::Relaxed), 2);
        assert_eq!(worker_run_calls.load(Ordering::Relaxed), 0);
        assert_eq!(panic_calls.load(Ordering::Relaxed), 0);
        assert!(!created.get());
    }

    #[test]
    fn executes_task_spawn_hooks_concurrently_with_push_and_clear() {
        #[derive(Clone)]
        struct HookSync {
            calls: Arc<AtomicUsize>,
            entered: Arc<std::sync::Barrier>,
            release: Arc<std::sync::Barrier>,
        }

        impl ThreadAware for HookSync {
            fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
        }

        let calls = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        let hooks = Arc::new(RetainedHooks::new(vec![registration(HookFn::<TaskSpawn, _>::new(
            HookSync {
                calls: Arc::clone(&calls),
                entered: Arc::clone(&entered),
                release: Arc::clone(&release),
            },
            |_event, sync| {
                sync.calls.fetch_add(1, Ordering::Relaxed);
                sync.entered.wait();
                sync.release.wait();
                Ok(())
            },
        ))]));

        let reader_hooks = Arc::clone(&hooks);
        let reader = std::thread::spawn(move || {
            let result = reader_hooks.execute_task_spawn(|| {
                TaskSpawn::new(
                    None,
                    seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
                )
            });
            assert!(result.unwrap().is_none());
        });

        entered.wait();
        assert!(hooks.push(registration(HookFn::<TaskSpawn, _>::new(
            Calls(Arc::clone(&calls)),
            |_event, calls| {
                calls.0.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
        ))));
        let cleared = hooks.clear();
        release.wait();
        reader.join().unwrap();
        drop(cleared);

        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }
}
