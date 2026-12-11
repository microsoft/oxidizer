// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Commands and queued work sent to an asynchronous worker.

use performables::sync::channel;
use thread_aware::Thread;

use crate::runtime::hook::HookRegistration;
use crate::task::Context;
use crate::task::preparation::{RemoteFutureFactory, discard_panicking_drop};

pub(crate) type IoAccess = Box<dyn FnOnce(&Context) + Send>;

/// Owns a queued closure until the destination worker consumes it.
///
/// Dropping the wrapper contains a panic from disposing the closure. Successful
/// consumption transfers the closure out exactly once.
pub(crate) struct QueuedClosure<T> {
    inner: Option<T>,
}

impl<T> QueuedClosure<T> {
    pub(crate) fn new(inner: T) -> Self {
        Self { inner: Some(inner) }
    }

    pub(crate) fn into_inner(mut self) -> T {
        self.inner.take().expect("a queued closure is consumed exactly once")
    }
}

impl<T> Drop for QueuedClosure<T> {
    fn drop(&mut self) {
        if let Some(closure) = self.inner.take() {
            discard_panicking_drop(closure);
        }
    }
}

/// Owns a synchronous I/O access closure until the destination worker invokes it.
pub(crate) type QueuedIoAccess = QueuedClosure<IoAccess>;

/// Registers a task after the worker processes its system commands.
///
/// The factory registers the future with the worker task set for inline storage.
/// Shutdown discards queued submissions without invoking their factories.
#[derive(derive_more::Debug)]
pub(crate) struct SpawnCommand {
    #[debug(skip)]
    pub(crate) future_factory: RemoteFutureFactory,
}

/// System work processed before task submissions in each worker cycle.
#[derive(derive_more::Debug)]
pub(crate) enum SystemCommand {
    /// Executes synchronous I/O context access on this worker.
    #[debug("AccessIo")]
    AccessIo { access: QueuedIoAccess },

    /// Registers or executes one runtime hook on this worker.
    #[debug("RegisterHook")]
    RegisterHook { hook: HookRegistration, source: Option<Thread> },

    /// Starts shutdown on this worker.
    ///
    /// The worker stops accepting new tasks and discards all queued submissions,
    /// including submissions queued before this command. Duplicate commands have
    /// no effect.
    Shutdown,
}

#[derive(Clone, Debug)]
pub(crate) struct CommandSender {
    system: channel::Sender<SystemCommand>,
    spawn: channel::Sender<SpawnCommand>,
}

impl CommandSender {
    pub(crate) fn system_sender(&self) -> &channel::Sender<SystemCommand> {
        &self.system
    }

    pub(crate) fn spawn_sender(&self) -> &channel::Sender<SpawnCommand> {
        &self.spawn
    }
}

#[derive(Debug)]
pub(crate) struct CommandReceiver {
    system: channel::Receiver<SystemCommand>,
    spawn: channel::Receiver<SpawnCommand>,
}

impl CommandReceiver {
    pub(crate) fn system_receiver(&self) -> &channel::Receiver<SystemCommand> {
        &self.system
    }

    pub(crate) fn spawn_receiver(&self) -> &channel::Receiver<SpawnCommand> {
        &self.spawn
    }
}

pub(crate) fn command_channel() -> (CommandSender, CommandReceiver) {
    let (system_tx, system_rx) = channel::unbounded();
    let (spawn_tx, spawn_rx) = channel::unbounded();
    (
        CommandSender {
            system: system_tx,
            spawn: spawn_tx,
        },
        CommandReceiver {
            system: system_rx,
            spawn: spawn_rx,
        },
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public submission cannot separately close or drain the worker command queues.
mod tests {
    use std::pin::pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::task::{Context, Poll, Wake, Waker};

    use arty_executor::Executor;

    use super::*;

    #[test]
    fn private_commands_keep_distinct_debug_labels() {
        assert_eq!(format!("{:?}", SystemCommand::Shutdown), "Shutdown");
        assert_eq!(
            format!(
                "{:?}",
                SystemCommand::AccessIo {
                    access: QueuedClosure::new(Box::new(|_| {}))
                }
            ),
            "AccessIo"
        );
    }

    struct PanicWake(AtomicBool);

    impl Wake for PanicWake {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::Release);
            panic!("queued join cancellation notification");
        }
    }

    #[test]
    fn queued_closure_disposes_panicking_capture_payload_without_unwinding() {
        struct Payload(Arc<AtomicUsize>);
        impl Drop for Payload {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
                panic!("queued capture panic payload");
            }
        }
        struct Capture(Arc<AtomicUsize>);
        impl Drop for Capture {
            fn drop(&mut self) {
                std::panic::panic_any(Payload(Arc::clone(&self.0)));
            }
        }
        let drops = Arc::new(AtomicUsize::new(0));
        std::panic::catch_unwind(|| drop(QueuedClosure::new(Capture(Arc::clone(&drops))))).unwrap();
        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }

    struct PanicOnDrop(Arc<AtomicUsize>);

    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
            panic!("captured factory destructor panic");
        }
    }

    #[test]
    fn remote_factory_registers_on_the_worker() {
        let runtime = crate::runtime::Runtime::builder()
            .thread_pool(crate::runtime::ThreadPool::new().async_workers(1))
            .build()
            .unwrap();
        let context = runtime.scheduler().block_on(async |context| context).unwrap();
        let executor = Executor::builder().build();
        let invoked = Arc::new(AtomicBool::new(false));
        let factory_invoked = Arc::clone(&invoked);
        let factory = RemoteFutureFactory::new(move |_, _| {
            factory_invoked.store(true, Ordering::Release);
        });

        factory.register(&context, &executor.tasks());

        assert!(invoked.load(Ordering::Acquire));
        runtime.stop().unwrap();
    }

    #[test]
    fn remote_factory_disposal_contains_join_notification_panic() {
        let result_pool = crate::task::handle::JoinHandlePool::new(crate::runtime::shutdown::Shutdown::default());
        let (join, result_tx) = result_pool.handle::<i32>();
        let identity = seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller());
        let factory = RemoteFutureFactory::new(move |cx, tasks| {
            crate::task::preparation::register_remote_factory(
                identity,
                None,
                None,
                |_| std::future::ready(42),
                cx,
                tasks,
                result_tx,
            );
        });
        let mut join = pin!(join);
        let wake = Arc::new(PanicWake(AtomicBool::new(false)));
        let waker = Waker::from(Arc::clone(&wake));
        assert!(join.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());

        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(factory))).unwrap();

        let Poll::Ready(Err(error)) = join.as_mut().poll(&mut Context::from_waker(Waker::noop())) else {
            panic!("discarded queued task must report cancellation");
        };
        assert!(error.is_cancelled());
        assert!(wake.0.load(Ordering::Acquire));
    }

    #[test]
    fn remote_factory_disposal_contains_captured_destructor_panic() {
        let drops = Arc::new(AtomicUsize::new(0));
        let capture = PanicOnDrop(Arc::clone(&drops));
        let factory = RemoteFutureFactory::new(move |_, _| {
            let _ = &capture;
        });

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(factory);
        }));

        result.unwrap();
        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn queued_io_access_disposal_contains_captured_destructor_panic() {
        let drops = Arc::new(AtomicUsize::new(0));
        let capture = PanicOnDrop(Arc::clone(&drops));
        let access: IoAccess = Box::new(move |_| {
            let _ = &capture;
        });

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(QueuedIoAccess::new(access));
        }));

        result.unwrap();
        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }
}
