// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Call-site macros for shared `arty` integration test fixtures.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]
#![expect(missing_docs, reason = "private test utility macros")]

#[macro_export]
macro_rules! define_support {
    () => {
        mod support {
            use ::arty::runtime::thread::{self, BlockingTask, Pool, Registry, RemoteRequest, RemoteTask};
            use ::arty::runtime::{Runtime, RuntimeBuilder, RuntimeControl, ThreadPool};
            use ::arty::task::{Context, JoinError, JoinHandle};
            use ::std::sync::{Arc, OnceLock, mpsc};
            use ::testing::TEST_TIMEOUT;

            /// A thread pool that gives its registry to the attaching test thread.
            struct Attachable<P> {
                pool: P,
                registry: Arc<OnceLock<Registry>>,
            }

            impl<P: Pool> Pool for Attachable<P> {
                fn start(&self, registry: &Registry) -> Result<(), thread::Error> {
                    _ = self.registry.set(registry.clone());
                    self.pool.start(registry)
                }

                fn submit_remote(&self, task: RemoteTask) {
                    self.pool.submit_remote(task);
                }

                fn request_remote(&self, request: &RemoteRequest<'_>) -> Option<RemoteTask> {
                    self.pool.request_remote(request)
                }

                fn execute_blocking(&self, task: BlockingTask) {
                    self.pool.execute_blocking(task);
                }
            }

            /// Builds a runtime with `pool`, and returns it with its thread registry.
            pub(crate) fn build_attachable<P: Pool>(builder: RuntimeBuilder, pool: P) -> (Runtime, Registry) {
                let registry = Arc::new(OnceLock::new());
                let runtime = builder
                    .thread_pool(Attachable {
                        pool,
                        registry: Arc::clone(&registry),
                    })
                    .build()
                    .expect("the test runtime starts");
                let registry = registry.get().expect("build starts the pool").clone();
                (runtime, registry)
            }

            /// Builds a runtime with one `ThreadPool` worker and returns its registry.
            pub(crate) fn attachable_runtime() -> (Runtime, Registry) {
                build_attachable(Runtime::builder(), ThreadPool::new())
            }

            /// Adds a worker thread to `registry` and runs it until shutdown.
            pub(crate) fn spawn_worker(registry: &Registry) -> (Context, ::std::thread::JoinHandle<()>) {
                let registry = registry.clone();
                let (attached_tx, attached) = mpsc::channel();
                let thread = ::std::thread::spawn(move || {
                    let worker = registry.attach_worker().expect("the test runtime accepts workers");
                    attached_tx
                        .send(worker.context().clone())
                        .expect("the test waits for the worker");
                    worker.run();
                });
                let context = attached.recv_timeout(TEST_TIMEOUT).expect("the worker attaches");
                (context, thread)
            }

            const _: fn(RuntimeBuilder, ThreadPool) -> (Runtime, Registry) = build_attachable::<ThreadPool>;
            const _: fn() -> (Runtime, Registry) = attachable_runtime;
            const _: fn(&Registry) -> (Context, ::std::thread::JoinHandle<()>) = spawn_worker;

            /// Gets the runtime control through the scheduler while the runtime is active.
            pub(crate) fn runtime_control(runtime: &Runtime) -> RuntimeControl {
                runtime
                    .scheduler()
                    .block_on(async |cx| cx.control().clone())
                    .expect("runtime remains active while acquiring test control")
            }

            const _: fn(&Runtime) -> RuntimeControl = runtime_control;

            /// Runs async workers with the supplied blocking-task callback.
            pub(crate) struct WithBlocking<F> {
                pub(crate) workers: ThreadPool,
                pub(crate) execute: F,
            }

            impl<F: Fn(BlockingTask) + Send + Sync + 'static> Pool for WithBlocking<F> {
                fn start(&self, registry: &Registry) -> Result<(), thread::Error> {
                    self.workers.start(registry)
                }

                fn submit_remote(&self, task: RemoteTask) {
                    self.workers.submit_remote(task);
                }

                fn request_remote(&self, request: &RemoteRequest<'_>) -> Option<RemoteTask> {
                    self.workers.request_remote(request)
                }

                fn execute_blocking(&self, task: BlockingTask) {
                    (self.execute)(task);
                }
            }

            type RunsInline = WithBlocking<fn(BlockingTask)>;

            const _: fn(ThreadPool) -> RunsInline = |workers| WithBlocking {
                workers,
                execute: BlockingTask::run,
            };

            /// Adds synchronous joining to `JoinHandle` for test call sites.
            pub(crate) trait JoinHandleExt {
                type Output;

                fn join(self) -> Result<Self::Output, JoinError>;
            }

            impl<R> JoinHandleExt for JoinHandle<R>
            where
                R: Send + 'static,
            {
                type Output = R;

                fn join(self) -> Result<Self::Output, JoinError> {
                    ::futures::executor::block_on(self)
                }
            }

            const _: fn(JoinHandle<()>) -> Result<(), JoinError> = <JoinHandle<()> as JoinHandleExt>::join;
        }
    };
}

#[macro_export]
macro_rules! define_panic_support {
    () => {
        mod panic_support {
            #![cfg(test)]

            use ::arty::runtime::hook::TaskPanic;
            use ::arty::runtime::{Runtime, ThreadPool};

            pub(crate) fn runtime() -> Runtime {
                Runtime::builder()
                    .thread_pool(ThreadPool::new().async_workers(1).max_blocking_threads(1))
                    .on(TaskPanic::ignore())
                    .build()
                    .unwrap()
            }
        }
    };
}
