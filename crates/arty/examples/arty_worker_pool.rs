// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Supplies the threads of a runtime with a custom pool.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::task::Waker;
use std::thread;

use arty::runtime::Runtime;
use arty::runtime::threads::{BlockingTask, Pool, RemoteTask, ThreadError, ThreadRegistry, WorkRequest};

/// Runs all placed tasks on one async worker, and each blocking function on a new thread.
#[derive(Default)]
struct OneWorker(Mutex<(VecDeque<RemoteTask>, Option<Waker>)>);

impl Pool for OneWorker {
    fn start(&self, registry: &ThreadRegistry) -> Result<(), ThreadError> {
        let registry = registry.clone();
        thread::spawn(move || {
            // A runtime that stops before the thread attaches rejects the thread.
            if let Ok(worker) = registry.attach_worker() {
                worker.run();
            }
        });
        Ok(())
    }

    fn submit_remote(&self, task: RemoteTask) {
        let (tasks, waker) = &mut *self.0.lock().expect("no thread panics while it holds the lock");
        tasks.push_back(task);
        if let Some(waker) = waker {
            waker.wake_by_ref();
        }
    }

    fn request_remote(&self, request: &WorkRequest<'_>) -> Option<RemoteTask> {
        let (tasks, waker) = &mut *self.0.lock().expect("no thread panics while it holds the lock");
        *waker = Some(request.waker().clone());
        tasks.pop_front()
    }

    fn execute_blocking(&self, task: BlockingTask) {
        thread::spawn(move || task.run());
    }
}

fn main() -> Result<(), ohno::AppError> {
    let runtime = Runtime::builder().thread_pool(OneWorker::default()).build()?;
    let answer = runtime
        .scheduler()
        .block_on(async |cx| cx.scheduler().spawn_blocking(|| 6 * 7).await)??;
    println!("answer: {answer}");
    Ok(())
}
