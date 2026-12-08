// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::marker::PhantomData;

use arty_executor::{PanicAction, TaskPanicPayload};

use super::hook_fn::HookFn;

/// A hook event reported when Arty catches a panic in an async task.
///
/// Each event starts with shutdown selected. Hooks run in installation order on the task's worker,
/// and the final selection decides whether the runtime stops. Use [`ignore`](Self::ignore),
/// [`shutdown`](Self::shutdown), [`set_ignore`](Self::set_ignore), or
/// [`set_shutdown`](Self::set_shutdown) to choose the response. Blocking task panics do not trigger
/// this hook.
#[derive(derive_more::Debug)]
pub struct TaskPanic {
    pub(super) action: PanicAction,
    #[debug(ignore)]
    pub(super) payload: TaskPanicPayload,
    #[debug(ignore)]
    _not_send_sync: PhantomData<*const ()>,
}

impl TaskPanic {
    /// Creates a hook that selects runtime shutdown for each caught task panic.
    #[must_use]
    pub const fn shutdown() -> HookFn<Self, ()> {
        HookFn::new((), |event, ()| {
            event.set_shutdown();
            Ok(())
        })
    }

    /// Creates a hook that keeps the runtime running after a caught task panic.
    #[must_use]
    pub const fn ignore() -> HookFn<Self, ()> {
        HookFn::new((), |event, ()| {
            event.set_ignore();
            Ok(())
        })
    }

    pub(crate) const fn new(payload: TaskPanicPayload) -> Self {
        Self {
            action: PanicAction::Shutdown,
            payload,
            _not_send_sync: PhantomData,
        }
    }

    pub(crate) fn into_parts(self) -> (PanicAction, TaskPanicPayload) {
        (self.action, self.payload)
    }

    /// Returns the contained panic payload.
    #[must_use]
    pub fn payload(&self) -> &(dyn std::any::Any + Send + 'static) {
        self.payload.as_ref()
    }

    /// Selects continued operation for this panic.
    pub fn set_ignore(&mut self) {
        self.action = PanicAction::Ignore;
    }

    /// Selects runtime shutdown for this panic.
    pub fn set_shutdown(&mut self) {
        self.action = PanicAction::Shutdown;
    }
}

impl super::Hook for TaskPanic {
    type Event<'a> = Self;
}

impl super::private::Sealed for TaskPanic {}
