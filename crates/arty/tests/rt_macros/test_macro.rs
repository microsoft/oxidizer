// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime test attributes preserve async bodies and return values.

#![cfg(not(miri))] // proc-macro expansion tests are pure safe code covered natively and under cargo careful; arty's runtime tests cover Miri.
#![expect(clippy::panic, reason = "these tests inject task panics to test macro panic-policy wiring")]

use arty::task::Context;
use arty::test;

#[::core::prelude::v1::test]
fn argumentless_main_runs_on_a_worker_and_returns_its_value() {
    #[arty::main]
    async fn worker() -> std::thread::ThreadId {
        std::future::ready(std::thread::current().id()).await
    }

    assert_ne!(worker(), std::thread::current().id());
}

#[test]
async fn argumentless_test_awaits_and_returns_a_result() -> Result<(), &'static str> {
    assert_eq!(std::future::ready(42).await, 42);
    Ok(())
}

#[test]
#[should_panic(expected = "argumentless test panic")]
async fn argumentless_test_preserves_panic_payload() {
    std::future::ready(()).await;
    panic!("argumentless test panic");
}

/// This compile-pass fixture selects the enabled monitoring policy.
#[arty::main(monitor = enabled)]
pub async fn main_with_monitoring_enabled(cx: Context) -> Result<(), arty::task::JoinError> {
    assert_eq!(cx.scheduler().spawn(async |_| 42).await?, 42);
    Ok(())
}

/// This compile-pass fixture selects the disabled monitoring policy and sets
/// the worker count.
#[arty::main(workers = 1, monitor = disabled)]
pub async fn main_with_monitoring_disabled(cx: Context) -> Result<(), arty::task::JoinError> {
    assert_eq!(cx.scheduler().spawn(async |_| 42).await?, 42);
    Ok(())
}

/// This compile-pass fixture sets the shutdown panic policy.
#[arty::main(panic = shutdown)]
pub async fn main_with_panic_shutdown(cx: Context) -> Result<(), arty::task::JoinError> {
    assert_eq!(cx.scheduler().spawn(async |_| 42).await?, 42);
    Ok(())
}

/// This compile-pass fixture sets the ignore panic policy and other options.
#[arty::main(panic = ignore, workers = 1)]
pub async fn main_with_panic_ignore(cx: Context) -> Result<(), arty::task::JoinError> {
    assert!(
        cx.scheduler()
            .spawn(async |_| std::panic::panic_any("contained"))
            .await
            .unwrap_err()
            .is_panic()
    );
    assert_eq!(cx.scheduler().spawn(async |_| 42).await?, 42);
    Ok(())
}

#[test]
async fn simple_main(cx: Context) {
    println!("Hello, world!");
    cx.scheduler()
        .spawn(async move |_| {
            println!("Hello again!");
        })
        .await
        .unwrap();
}

#[test]
async fn simple_main_returning(cx: Context) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
    println!("Hello, world!");
    cx.scheduler()
        .spawn(async move |_| {
            println!("Hello again!");
        })
        .await
        .unwrap();
    Ok(())
}

#[test(panic = shutdown)]
async fn explicit_shutdown_policy_compiles() {}

#[test(panic = ignore)]
async fn ignore_policy_keeps_the_test_runtime_operational(cx: Context) {
    assert!(
        cx.scheduler()
            .spawn(async |_| std::panic::panic_any("contained"))
            .await
            .unwrap_err()
            .is_panic()
    );
    assert_eq!(cx.scheduler().spawn(async |_| 42).await.unwrap(), 42);
}

#[test]
async fn root_and_children_keep_their_worker_affinity(cx: Context) {
    let worker = std::thread::current().id();
    assert_eq!(cx.thread().id(), worker);
    let child = cx.scheduler().spawn(async |child| child.thread().id()).await.unwrap();
    assert_eq!(child, worker);
}

#[test]
async fn default_test_runtime_has_exactly_one_worker(cx: Context) {
    let home = cx.thread().id();
    let tasks: Vec<_> = cx
        .control()
        .workers()
        .map(|worker| cx.scheduler().spawn_at(&worker, (), |()| async { std::thread::current().id() }))
        .collect();
    assert_eq!(tasks.len(), 1);
    for task in tasks {
        assert_eq!(task.await.unwrap(), home);
    }
}

#[test(monitor = disabled, workers = 1)]
async fn test_can_disable_monitoring_explicitly(cx: Context) {
    assert_eq!(cx.scheduler().spawn(async |_| 42).await.unwrap(), 42);
}

#[test(workers = 3)]
async fn worker_count_is_exact_even_when_processors_are_shared(cx: Context) {
    let tasks: Vec<_> = cx
        .control()
        .workers()
        .map(|worker| cx.scheduler().spawn_at(&worker, (), |()| async { std::thread::current().id() }))
        .collect();
    assert_eq!(tasks.len(), 3);
    let workers: std::collections::HashSet<_> = futures::future::join_all(tasks).await.into_iter().map(Result::unwrap).collect();
    assert_eq!(workers.len(), 3);
}

#[arty::main]
#[::core::prelude::v1::test]
async fn default_main_runtime_has_exactly_one_worker(cx: Context) {
    let tasks: Vec<_> = cx
        .control()
        .workers()
        .map(|worker| cx.scheduler().spawn_at(&worker, (), |()| async { std::thread::current().id() }))
        .collect();
    assert_eq!(tasks.len(), 1);
    for task in tasks {
        assert_eq!(task.await.unwrap(), cx.thread().id());
    }
}

#[test(workers = 1)]
async fn worker_configuration_keeps_owned_context(cx: Context) {
    assert_eq!(cx.scheduler().spawn(async |_| 42).await.unwrap(), 42);
}
