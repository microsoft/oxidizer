// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! I/O initialization failures at the macro boundary.

use std::task::Waker;

use arty::core::{Thread, ThreadAware};
use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, IoContext};

#[derive(Clone, Debug)]
struct FailingContext;

impl ThreadAware for FailingContext {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl IoContext for FailingContext {
    type ContextOptions = ();
    type Driver = FailingDriver;

    fn new((): Self::ContextOptions) -> Self {
        Self
    }

    fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
        Err(DriverError::from_message("driver construction failed"))
    }
}

struct FailingDriver;

impl Driver for FailingDriver {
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

#[arty::test]
#[should_panic(expected = "runtime is shutting down: driver construction failed")]
async fn macro_panic_includes_the_runtime_shutdown_cause(cx: arty::task::Context) {
    let error = cx.io().context::<FailingContext>(|| Ok(())).unwrap_err();
    assert_eq!(error.to_string(), "driver construction failed");
    std::future::pending::<()>().await;
}
