// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg(test)]

use arty::runtime::hook::TaskPanic;
use arty::runtime::{Runtime, ThreadPool};

pub(crate) fn runtime() -> Runtime {
    Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1).max_blocking_threads(1))
        .on(TaskPanic::ignore())
        .build()
        .unwrap()
}
