// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use thread_aware::ThreadAware;

use super::{Hook, TaskPanic, TaskSpawn, WorkerRun};
use crate::runtime::threads::ThreadError;

/// The callback of a [`HookFn`].
type Callback<H, D> = for<'a> fn(&mut <H as Hook>::Event<'a>, &D) -> Result<(), ThreadError>;

/// A runtime hook callback and its relocatable data.
///
/// The callback receives the [event](Hook::Event) of the hook and the data. It is
/// a function pointer, so it cannot capture data that bypasses relocation. The
/// worker-neutral instance of a [`TaskSpawn`] hook can run concurrently, so
/// registering one requires `D: Sync`. Other hooks accept data that is not `Sync`.
/// See [`WorkerRun`] for an example.
///
/// If the callback returns an error, the runtime stops, and
/// [`Runtime::stop`](crate::runtime::Runtime::stop) returns that error.
#[derive(Debug)]
pub struct HookFn<H, D>
where
    H: Hook,
    D: ThreadAware + Clone + 'static,
{
    data: D,
    callback: Callback<H, D>,
}

impl<H, D> HookFn<H, D>
where
    H: Hook,
    D: ThreadAware + Clone + 'static,
{
    /// Creates a hook from relocatable data and a callback.
    ///
    /// The compiler does not infer the hook type from the callback. If the code
    /// around the call does not determine it, name it, as in `HookFn::<TaskSpawn, _>::new`.
    pub const fn new(data: D, callback: for<'a> fn(&mut H::Event<'a>, &D) -> Result<(), ThreadError>) -> Self {
        Self { data, callback }
    }
}

impl<H, D> Clone for HookFn<H, D>
where
    H: Hook,
    D: ThreadAware + Clone + 'static,
{
    fn clone(&self) -> Self {
        Self {
            data: self.data.clone(),
            callback: self.callback,
        }
    }
}

impl<H, D> ThreadAware for HookFn<H, D>
where
    H: Hook,
    D: ThreadAware + Clone + 'static,
{
    fn relocate(&mut self, source: Option<&thread_aware::Thread>, destination: &thread_aware::Thread) {
        self.data.relocate(source, destination);
    }
}

trait ErasedCallback<H: Hook>: Send + ThreadAware {
    fn clone_box(&self) -> Box<dyn ErasedCallback<H>>;
    fn execute(&self, event: &mut H::Event<'_>) -> Result<(), ThreadError>;
}

impl<H, D> ErasedCallback<H> for HookFn<H, D>
where
    H: Hook,
    D: ThreadAware + Clone + 'static,
{
    fn clone_box(&self) -> Box<dyn ErasedCallback<H>> {
        Box::new(self.clone())
    }

    fn execute(&self, event: &mut H::Event<'_>) -> Result<(), ThreadError> {
        (self.callback)(event, &self.data)
    }
}

#[derive(derive_more::Debug, ThreadAware)]
pub(crate) struct ErasedHookFn<H: Hook> {
    #[debug(ignore)]
    callback: Box<dyn ErasedCallback<H>>,
}

impl<H: Hook> ErasedHookFn<H> {
    fn new<D>(hook: HookFn<H, D>) -> Self
    where
        D: ThreadAware + Clone + 'static,
    {
        Self { callback: Box::new(hook) }
    }

    pub(crate) fn execute(&self, event: &mut H::Event<'_>) -> Result<(), ThreadError> {
        self.callback.execute(event)
    }
}

impl<D> From<HookFn<TaskPanic, D>> for ErasedHookFn<TaskPanic>
where
    D: ThreadAware + Clone + 'static,
{
    fn from(hook: HookFn<TaskPanic, D>) -> Self {
        Self::new(hook)
    }
}

impl<D> From<HookFn<WorkerRun<'static>, D>> for ErasedHookFn<WorkerRun<'static>>
where
    D: ThreadAware + Clone + 'static,
{
    fn from(hook: HookFn<WorkerRun<'static>, D>) -> Self {
        Self::new(hook)
    }
}

impl<D> From<HookFn<TaskSpawn, D>> for ErasedHookFn<TaskSpawn>
where
    D: ThreadAware + Clone + Sync + 'static,
{
    fn from(hook: HookFn<TaskSpawn, D>) -> Self {
        Self::new(hook)
    }
}

// SAFETY: TaskSpawn is the only hook retained as a worker-neutral shared
// instance. Its conversion requires D: Sync, and ErasedHookFn has no other
// constructors.
unsafe impl Sync for ErasedHookFn<TaskSpawn> {}

impl<H: Hook> Clone for ErasedHookFn<H> {
    fn clone(&self) -> Self {
        Self {
            callback: self.callback.clone_box(),
        }
    }
}
