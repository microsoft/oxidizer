// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Macro-dependent runtime behavior contracts.

#![cfg(not(miri))]

use std::thread;

use arty::task::Context;
use futures::future::join_all;

#[arty::test(workers = 2)]
async fn worker_services_are_ready_before_spawning(cx: Context) {
    let scheduler = cx.scheduler();
    let tasks: Vec<_> = (0..2)
        .map(|_| {
            scheduler.spawn_anywhere(cx.clone(), |worker: Context| async move {
                worker.thread().id() == thread::current().id()
            })
        })
        .collect();
    let expected = vec![true; tasks.len()];
    let actual = join_all(tasks).await.into_iter().map(Result::unwrap).collect::<Vec<_>>();

    assert_eq!(actual, expected);
}

#[arty::test]
async fn application_errors_remain_results_for_async_and_blocking_tasks(cx: Context) {
    assert_eq!(
        cx.scheduler().spawn(async |_| Err::<(), _>("application")).await.unwrap(),
        Err("application")
    );
    assert_eq!(
        cx.scheduler().spawn_blocking(|| Err::<(), _>("application")).await.unwrap(),
        Err("application")
    );
}

mod entry_points {
    #[arty::main(workers = 1)]
    async fn application_error() -> Result<(), &'static str> {
        Err("application")
    }

    #[test]
    fn main_preserves_application_errors_as_return_values() {
        assert_eq!(application_error(), Err("application"));
    }
}
