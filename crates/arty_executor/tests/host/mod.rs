// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::thread::LocalKey;

use arty_executor::{ExecutorContext, ExecutorSlot};

/// A standalone host needs only the executor's share of the thread context.
#[derive(Debug)]
pub(crate) struct ThreadContext(ExecutorSlot);

impl ExecutorContext for ThreadContext {
    fn key() -> &'static LocalKey<Self> {
        thread_local! {
            static CURRENT: ThreadContext = const { ThreadContext(ExecutorSlot::new()) };
        }
        &CURRENT
    }

    fn executor_slot(&self) -> &ExecutorSlot {
        &self.0
    }
}

pub(crate) type Executor = arty_executor::Executor<ThreadContext>;
