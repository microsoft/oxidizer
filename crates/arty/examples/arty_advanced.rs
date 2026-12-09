// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Builds a runtime with two async workers and spawns a child task.

use arty::runtime::{Runtime, ThreadPool};

fn main() -> Result<(), ohno::AppError> {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(2)).build()?;
    let answer = runtime.scheduler().block_on(async |cx| {
        // This scheduler runs the child on the same worker as its parent.
        cx.scheduler().spawn(async |_| 42).await
    })??;
    println!("{answer}");
    Ok(())
}
