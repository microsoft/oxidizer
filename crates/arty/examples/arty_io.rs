// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Creates an I/O driver on every runtime worker.

use std::task::Waker;

use arty::io::{ContextHandle, Io};
use arty::runtime::Error;
use arty::task::Context;
use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, IoContext};
use thread_aware::ThreadAware;

#[derive(Clone, ThreadAware)]
struct ExampleContext;

/// An application-facing endpoint that keeps the Arty context internal.
#[derive(Clone, ThreadAware)]
struct ExampleEndpoint {
    context: ContextHandle<ExampleContext>,
}

impl ExampleEndpoint {
    /// Builds the endpoint from the runtime's I/O access.
    fn new(io: &Io) -> Result<Self, Error> {
        Ok(Self {
            context: io.context::<ExampleContext>(|| Ok(()))?,
        })
    }

    /// Submits work through the endpoint without exposing its context.
    fn submit(&self, request: &str) {
        println!("submitted {request}");
        _ = &self.context;
    }
}

impl IoContext for ExampleContext {
    type ContextOptions = ();
    type Driver = ExampleDriver;

    fn new((): Self::ContextOptions) -> Self {
        Self
    }

    fn driver(&mut self, options: DriverOptions) -> Result<Self::Driver, DriverError> {
        println!("created a driver on {:?}", options.thread().id());
        Ok(ExampleDriver)
    }
}

struct ExampleDriver;

impl Driver for ExampleDriver {
    fn waker(&self) -> Waker {
        Waker::noop().clone()
    }

    fn execute_cycle(&mut self, _cycle: &mut Cycle) -> Result<(), DriverError> {
        Ok(())
    }

    fn shutdown(self) -> Result<(), DriverError> {
        Ok(())
    }
}

#[arty::main(workers = 2)]
async fn main(cx: Context) -> Result<(), ohno::AppError> {
    let tasks: Vec<_> = cx
        .control()
        .workers()
        .map(|worker| {
            cx.scheduler().spawn_at(&worker, cx.clone(), |worker| async move {
                ExampleEndpoint::new(worker.io())?.submit("request");
                Ok::<_, Error>(())
            })
        })
        .collect();

    for task in tasks {
        task.await??;
    }
    Ok(())
}
