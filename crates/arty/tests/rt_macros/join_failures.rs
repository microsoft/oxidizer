// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime task failures at the macro boundary.

use std::future::pending;

use arty::task::{Context, JoinHandle};

#[arty::test(workers = 1, panic = ignore)]
async fn async_and_blocking_panics_are_join_errors(cx: Context) {
    let scheduler = cx.scheduler();
    let handles: [JoinHandle<()>; 3] = [
        scheduler.spawn(|_| -> std::future::Ready<()> { panic!("factory panic") }),
        scheduler.spawn(async |_| panic!("poll panic")),
        scheduler.spawn_blocking(|| panic!("blocking panic")),
    ];
    for handle in handles {
        let error = handle.await.unwrap_err();
        assert!(error.is_panic());
        assert!(!error.is_shutdown());
        assert_eq!(error.shutdown_cause(), None);
        assert!(std::error::Error::source(&error).is_none());
    }
    assert_eq!(scheduler.spawn(async |_| 42).await.unwrap(), 42);
}

#[arty::test]
#[should_panic(expected = "runtime is shutting down")]
async fn macro_boundary_reports_root_cancellation(cx: Context) {
    cx.control().shutdown();
    pending::<()>().await;
}
