// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use thread_aware::{Thread, ThreadAware};

use super::{ErasedHookFn, Error, Hook};

pub(crate) type HookList<H> = Rc<Vec<Rc<ErasedHookFn<H>>>>;

#[derive(Debug)]
pub(crate) struct LocalHooks<H: Hook> {
    has_hooks: Cell<bool>,
    hooks: RefCell<Option<HookList<H>>>,
}

impl<H: Hook> LocalHooks<H> {
    pub(crate) const fn new() -> Self {
        Self {
            has_hooks: Cell::new(false),
            hooks: RefCell::new(None),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        !self.has_hooks.get()
    }

    pub(crate) fn install(&self, mut hook: ErasedHookFn<H>, source: Option<&Thread>, destination: &Thread) {
        hook.relocate(source, destination);
        let mut hooks = self.hooks.borrow_mut();
        let list = hooks.get_or_insert_with(|| Rc::new(Vec::new()));
        Rc::make_mut(list).push(Rc::new(hook));
        self.has_hooks.set(true);
    }

    pub(crate) fn snapshot(&self) -> Option<HookList<H>> {
        if !self.has_hooks.get() {
            return None;
        }
        self.hooks.borrow().as_ref().map(Rc::clone)
    }

    /// Runs the hooks in installation order, until one of them returns an error.
    pub(crate) fn execute(&self, event: &mut H::Event<'_>) -> Result<(), Error> {
        let Some(hooks) = self.snapshot() else {
            return Ok(());
        };
        hooks.iter().try_for_each(|hook| hook.execute(event))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public APIs cannot construct or drive `LocalHooks` directly outside a running worker.
mod tests {
    use std::sync::{Arc, Mutex};

    use thread_aware::ThreadBuilder;

    use super::*;
    use crate::runtime::hook::{HookFn, TaskPanic};

    type HookLog = Arc<Mutex<Vec<(&'static str, Option<std::thread::ThreadId>)>>>;

    #[derive(Clone)]
    struct OrderProbe {
        label: &'static str,
        relocated_to: Option<std::thread::ThreadId>,
        log: HookLog,
        fail: bool,
    }

    impl ThreadAware for OrderProbe {
        fn relocate(&mut self, _source: Option<&Thread>, destination: &Thread) {
            self.relocated_to = Some(destination.id());
        }
    }

    #[test]
    fn empty_hooks_skip_snapshot_and_succeed() {
        let hooks = LocalHooks::<TaskPanic>::new();
        assert!(hooks.is_empty());
        assert!(hooks.snapshot().is_none());

        let mut event = TaskPanic::new(Box::new(1_u32));
        hooks.execute(&mut event).unwrap();
    }

    #[test]
    fn installed_hooks_relocate_run_in_order_and_stop_on_error() {
        let hooks = LocalHooks::<TaskPanic>::new();
        let destination = ThreadBuilder::default().build(std::thread::current().id());
        let log = Arc::new(Mutex::new(Vec::new()));

        hooks.install(
            ErasedHookFn::from(HookFn::<TaskPanic, _>::new(
                OrderProbe {
                    label: "first",
                    relocated_to: None,
                    log: Arc::clone(&log),
                    fail: false,
                },
                |_event, probe| {
                    probe.log.lock().unwrap().push((probe.label, probe.relocated_to));
                    Ok(())
                },
            )),
            None,
            &destination,
        );
        hooks.install(
            ErasedHookFn::from(HookFn::<TaskPanic, _>::new(
                OrderProbe {
                    label: "second",
                    relocated_to: None,
                    log: Arc::clone(&log),
                    fail: true,
                },
                |_event, probe| {
                    probe.log.lock().unwrap().push((probe.label, probe.relocated_to));
                    if probe.fail { Err(Error::new("hook failed")) } else { Ok(()) }
                },
            )),
            None,
            &destination,
        );
        hooks.install(
            ErasedHookFn::from(HookFn::<TaskPanic, _>::new(
                OrderProbe {
                    label: "third",
                    relocated_to: None,
                    log: Arc::clone(&log),
                    fail: false,
                },
                |_event, probe| {
                    probe.log.lock().unwrap().push((probe.label, probe.relocated_to));
                    Ok(())
                },
            )),
            None,
            &destination,
        );

        assert!(!hooks.is_empty());
        assert_eq!(hooks.snapshot().unwrap().len(), 3);

        let mut event = TaskPanic::new(Box::new(2_u32));
        let error = hooks.execute(&mut event).unwrap_err();
        assert_eq!(error.to_string(), "hook failed");
        assert_eq!(
            *log.lock().unwrap(),
            vec![("first", Some(destination.id())), ("second", Some(destination.id()))]
        );
    }
}
