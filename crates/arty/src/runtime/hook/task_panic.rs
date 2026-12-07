// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::marker::PhantomData;

use arty_executor::{PanicAction, TaskPanicPayload};

use super::hook_fn::HookFn;

/// Reports that Arty contained a panic from an async task factory or task poll.
///
/// The event runs on the worker of the task, before Arty notifies its join handle.
/// A panic in a blocking function returns through its join handle without this
/// event, and does not stop the runtime.
///
/// Each event starts with shutdown selected. The worker passes the event to its
/// task-panic hooks in installation order, then applies the final response. A
/// callback that only reads the event keeps the response. Register
/// [`ignore`](Self::ignore) to keep the runtime running, or call
/// [`set_ignore`](Self::set_ignore) or [`set_shutdown`](Self::set_shutdown) in a
/// custom callback. With either response, the failed task returns
/// [`JoinError`](crate::task::JoinError). Arty cannot repair application data that
/// the task panic left in an invalid state. If a callback returns an error, the
/// later hooks do not run, and the runtime stops with that error.
#[derive(derive_more::Debug)]
pub struct TaskPanic {
    pub(super) action: PanicAction,
    #[debug(ignore)]
    pub(super) payload: TaskPanicPayload,
    #[debug(ignore)]
    _not_send_sync: PhantomData<*const ()>,
}

impl TaskPanic {
    /// Creates a hook that selects runtime shutdown for each contained task panic.
    ///
    /// Shutdown is the default. Register this hook to override an earlier ignore response.
    #[must_use]
    pub const fn shutdown() -> HookFn<Self, ()> {
        HookFn::new((), |event, ()| {
            event.set_shutdown();
            Ok(())
        })
    }

    /// Creates a hook that asks Arty to keep running after a contained task panic.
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
