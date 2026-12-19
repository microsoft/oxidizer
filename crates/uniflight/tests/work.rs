// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for [`Merger::execute()`].

use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::{AcqRel, Acquire};
use std::task::{Context, Poll, Wake, Waker};

use future_assert::FutureTestExt;
use uniflight::Merger;

fn unreachable_future() -> std::future::Pending<String> {
    std::future::pending()
}

/// Counts wake requests for an individual follower future.
struct CountingWaker(AtomicUsize);

impl Wake for CountingWaker {
    fn wake(self: Arc<Self>) {
        // AcqRel pairs with the test's Acquire load so wake completion is observable.
        self.0.fetch_add(1, AcqRel);
    }

    fn wake_by_ref(self: &Arc<Self>) {
        // AcqRel pairs with the test's Acquire load so wake completion is observable.
        self.0.fetch_add(1, AcqRel);
    }
}

#[cfg_attr(miri, ignore)]
#[test]
fn direct_call() {
    let group = Merger::<String, String, _>::new_per_process();
    let result = group.execute("key", || async { "Result".to_string() }).unwrap_ready();
    assert_eq!(result, Ok("Result".to_string()));
}

#[cfg_attr(miri, ignore)]
#[test]
fn parallel_call() {
    let call_counter = Arc::new(AtomicUsize::default());
    let group = Merger::<String, String, _>::new_per_process();
    let (release, gate) = tokio::sync::oneshot::channel();
    let mut leader = pin!(group.execute("key", {
        let call_counter = Arc::clone(&call_counter);
        move || async move {
            gate.await.unwrap();
            call_counter.fetch_add(1, AcqRel);
            "Result".to_string()
        }
    }));
    let mut followers: Vec<_> = (0..9)
        .map(|_| Box::pin(group.execute("key", || async { "Unreachable".to_string() })))
        .collect();
    let wake_counts: Vec<_> = (0..9).map(|_| Arc::new(CountingWaker(AtomicUsize::new(0)))).collect();

    leader.as_mut().unwrap_pending();
    for (follower, wake_count) in followers.iter_mut().zip(&wake_counts) {
        let waker = Waker::from(Arc::clone(wake_count));
        assert!(matches!(follower.as_mut().poll(&mut Context::from_waker(&waker)), Poll::Pending));
        assert_eq!(wake_count.0.load(Acquire), 0);
    }
    release.send(()).unwrap();

    assert_eq!(leader.as_mut().unwrap_ready(), Ok("Result".to_string()));
    for (mut follower, wake_count) in followers.into_iter().zip(wake_counts) {
        assert!(wake_count.0.load(Acquire) >= 1);
        let waker = Waker::from(wake_count);
        assert_eq!(
            follower.as_mut().poll(&mut Context::from_waker(&waker)),
            Poll::Ready(Ok("Result".to_string()))
        );
    }
    assert_eq!(call_counter.load(Acquire), 1);
}

#[cfg_attr(miri, ignore)]
#[test]
fn parallel_call_seq_await() {
    let call_counter = Arc::new(AtomicUsize::default());
    let group = Merger::<String, String, _>::new_per_process();
    let (release, gate) = tokio::sync::oneshot::channel();
    let mut leader = pin!(group.execute("key", {
        let call_counter = Arc::clone(&call_counter);
        move || async move {
            gate.await.unwrap();
            call_counter.fetch_add(1, AcqRel);
            "Result".to_string()
        }
    }));
    let mut follower = pin!(group.execute("key", || async { "Unreachable".to_string() }));

    leader.as_mut().unwrap_pending();
    follower.as_mut().unwrap_pending();
    release.send(()).unwrap();

    assert_eq!(leader.as_mut().unwrap_ready(), Ok("Result".to_string()));
    assert_eq!(follower.as_mut().unwrap_ready(), Ok("Result".to_string()));
    assert_eq!(call_counter.load(Acquire), 1);
}

#[cfg_attr(miri, ignore)]
#[test]
fn call_with_static_str_key() {
    let group = Merger::<String, String, _>::new_per_process();
    let result = group.execute("key", || async { "Result".to_string() }).unwrap_ready();
    assert_eq!(result, Ok("Result".to_string()));
}

#[cfg_attr(miri, ignore)]
#[test]
fn call_with_static_string_key() {
    let group = Merger::<String, String, _>::new_per_process();
    let result = group.execute("key", || async { "Result".to_string() }).unwrap_ready();
    assert_eq!(result, Ok("Result".to_string()));
}

#[cfg_attr(miri, ignore)]
#[test]
fn call_with_custom_key() {
    #[derive(Clone, PartialEq, Eq, Hash)]
    struct K(i32);
    let group = Merger::<K, String, _>::new_per_process();
    let result = group.execute(&K(1), || async { "Result".to_string() }).unwrap_ready();
    assert_eq!(result, Ok("Result".to_string()));
}

#[cfg_attr(miri, ignore)]
#[test]
fn late_wait() {
    let group = Merger::<String, String, _>::new_per_process();
    let (release, gate) = tokio::sync::oneshot::channel();
    let mut early = pin!(group.execute("key", || async move {
        gate.await.unwrap();
        "Result".to_string()
    }));
    let mut late = pin!(group.execute("key", unreachable_future));

    early.as_mut().unwrap_pending();
    release.send(()).unwrap();

    assert_eq!(early.as_mut().unwrap_ready(), Ok("Result".to_string()));
    // Keep this follower unpolled until completion to exercise the late-wait result path.
    assert_eq!(late.as_mut().unwrap_ready(), Ok("Result".to_string()));
}

#[cfg_attr(miri, ignore)]
#[test]
fn cancel() {
    let group = Merger::<String, String, _>::new_per_process();

    {
        let mut fut_cancel = pin!(group.execute(&"key".to_string(), unreachable_future));
        fut_cancel.as_mut().unwrap_pending();
    }

    let fut_late = group.execute("key", || async { "Result2".to_string() });
    assert_eq!(fut_late.unwrap_ready(), Ok("Result2".to_string()));
}

#[cfg_attr(miri, ignore)]
#[test]
fn pending_leader_is_not_cancelled() {
    let group = Merger::<String, String, _>::new_per_process();
    let (complete, completion) = tokio::sync::oneshot::channel();
    let mut leader = pin!(group.execute("key", || async { completion.await.unwrap() }));
    let mut follower = pin!(group.execute(&"key".to_string(), unreachable_future));

    leader.as_mut().unwrap_pending();
    follower.as_mut().unwrap_pending();

    complete.send("Result1".to_string()).unwrap();

    assert_eq!(leader.as_mut().unwrap_ready(), Ok("Result1".to_string()));
    assert_eq!(follower.as_mut().unwrap_ready(), Ok("Result1".to_string()));
}

#[cfg_attr(miri, ignore)]
#[test]
fn leader_panic_returns_error_to_all() {
    let group: Merger<String, String> = Merger::new();
    let (release, gate) = tokio::sync::oneshot::channel();
    let mut leader = pin!(group.execute("key", || async move {
        gate.await.unwrap();
        panic!("leader panicked")
    }));
    let mut follower = pin!(group.execute("key", || async { "follower result".to_string() }));

    leader.as_mut().unwrap_pending();
    follower.as_mut().unwrap_pending();
    release.send(()).unwrap();

    let leader_err = leader.as_mut().unwrap_ready().unwrap_err();
    assert_eq!(leader_err.message(), "leader panicked");
    let follower_err = follower.as_mut().unwrap_ready().unwrap_err();
    assert_eq!(follower_err.message(), "leader panicked");
}

#[cfg_attr(miri, ignore)]
#[test]
fn debug_impl() {
    let group: Merger<String, String> = Merger::new();
    assert!(format!("{group:?}").contains("Merger"));

    let (release, gate) = tokio::sync::oneshot::channel();
    let mut future = pin!(group.execute("key", || async move {
        gate.await.unwrap();
        "Result".to_string()
    }));
    future.as_mut().unwrap_pending();

    assert!(format!("{group:?}").contains("DashMap"));
    release.send(()).unwrap();
    assert_eq!(future.as_mut().unwrap_ready(), Ok("Result".to_string()));
}

#[cfg_attr(miri, ignore)]
#[tokio::test]
async fn per_process_strategy() {
    let group = Merger::<String, String, _>::new_per_process();
    let result = group.execute("key", || async { "Result".to_string() }).await;
    assert_eq!(result, Ok("Result".to_string()));
}

#[cfg_attr(miri, ignore)]
#[tokio::test]
async fn per_numa_strategy() {
    let group = Merger::<String, String, _>::new_per_numa();
    let result = group.execute("key", || async { "Result".to_string() }).await;
    assert_eq!(result, Ok("Result".to_string()));
}

#[cfg_attr(miri, ignore)]
#[tokio::test]
async fn per_thread_strategy() {
    let group = Merger::<String, String, _>::new_per_thread();
    let result = group.execute("key", || async { "Result".to_string() }).await;
    assert_eq!(result, Ok("Result".to_string()));
}

#[cfg_attr(miri, ignore)]
#[test]
fn clone_shares_state() {
    let group1 = Merger::<String, String, _>::new_per_process();
    let group2 = group1.clone();

    let call_counter = Arc::new(AtomicUsize::default());

    let (release, gate) = tokio::sync::oneshot::channel();
    let mut first = pin!(group1.execute("key", {
        let call_counter = Arc::clone(&call_counter);
        move || async move {
            gate.await.unwrap();
            call_counter.fetch_add(1, AcqRel);
            "Result".to_string()
        }
    }));

    let mut second = pin!(group2.execute("key", {
        let call_counter = Arc::clone(&call_counter);
        move || async move {
            call_counter.fetch_add(1, AcqRel);
            "Unreachable".to_string()
        }
    }));

    first.as_mut().unwrap_pending();
    second.as_mut().unwrap_pending();
    release.send(()).unwrap();
    assert_eq!(first.as_mut().unwrap_ready(), Ok("Result".to_string()));
    assert_eq!(second.as_mut().unwrap_ready(), Ok("Result".to_string()));
    assert_eq!(call_counter.load(Acquire), 1);
}

#[cfg_attr(miri, ignore)]
#[tokio::test]
async fn leader_panicked_error_traits() {
    // Create an error by triggering a panic
    let group: Merger<String, String> = Merger::new();
    let result = group.execute("key", || async { panic!("test message") }).await;
    let Err(error) = result else {
        panic!("expected Err");
    };

    // Test message()
    assert_eq!(error.message(), "test message");

    // Test Display - includes the panic message
    let display = format!("{error}");
    assert!(display.contains("leader task panicked"));
    assert!(display.contains("test message"));

    // Test Debug
    let debug_str = format!("{error:?}");
    assert!(debug_str.contains("LeaderPanicked"));

    // Test Clone
    let cloned = error.clone();
    assert_eq!(cloned.message(), error.message());

    // Test PartialEq and Eq
    assert_eq!(error, cloned);

    // Test Error trait (can be used as a source error)
    let std_error: &dyn std::error::Error = &error;
    assert!(std_error.source().is_none());
}

#[cfg_attr(miri, ignore)]
#[tokio::test]
async fn retry_after_panic_succeeds() {
    let group: Merger<String, String> = Merger::new();

    // First call panics
    let result = group.execute("key", || async { panic!("intentional panic") }).await;
    let Err(err) = result else {
        panic!("expected Err");
    };
    assert_eq!(err.message(), "intentional panic");

    // Retry with the same key should succeed
    let result = group.execute("key", || async { "success".to_string() }).await;
    assert_eq!(result, Ok("success".to_string()));
}

#[cfg_attr(miri, ignore)]
#[tokio::test]
async fn default_impl() {
    // Test that Default::default() works the same as new()
    let group1: Merger<String, String> = Merger::default();
    let group2: Merger<String, String> = Merger::new();

    let result1 = group1.execute("key", || async { "value".to_string() }).await;
    let result2 = group2.execute("key", || async { "value".to_string() }).await;

    assert_eq!(result1, Ok("value".to_string()));
    assert_eq!(result2, Ok("value".to_string()));
}

#[cfg_attr(miri, ignore)]
#[tokio::test]
async fn mixed_panic_and_success() {
    let group: Merger<String, String> = Merger::new();

    // Start multiple keys concurrently - some panic, some succeed
    let panic_fut = group.execute("panic_key", || async { panic!("intentional panic") });

    let success_fut = group.execute("success_key", || async { "success".to_string() });

    let (panic_result, success_result) = tokio::join!(panic_fut, success_fut);

    // Panic key returns error with message
    let Err(err) = panic_result else {
        panic!("expected Err");
    };
    assert_eq!(err.message(), "intentional panic");

    // Success key returns value
    assert_eq!(success_result, Ok("success".to_string()));
}

#[cfg_attr(miri, ignore)]
#[test]
fn follower_closure_not_called_on_panic() {
    let group: Merger<String, String> = Merger::new();
    let follower_called = Arc::new(AtomicUsize::new(0));
    let (release, gate) = tokio::sync::oneshot::channel();
    let mut leader = pin!(group.execute("key", || async move {
        gate.await.unwrap();
        panic!("leader panic")
    }));
    let mut follower = pin!(group.execute("key", {
        let follower_called = Arc::clone(&follower_called);
        move || async move {
            follower_called.fetch_add(1, AcqRel);
            "follower result".to_string()
        }
    }));

    leader.as_mut().unwrap_pending();
    follower.as_mut().unwrap_pending();
    release.send(()).unwrap();
    let leader_err = leader.as_mut().unwrap_ready().unwrap_err();
    assert_eq!(leader_err.message(), "leader panic");
    let follower_err = follower.as_mut().unwrap_ready().unwrap_err();
    assert_eq!(follower_err.message(), "leader panic");
    assert_eq!(follower_called.load(Acquire), 0);
}
