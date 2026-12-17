// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(missing_docs, reason = "test code")]

//! Tests for `Spawner` implementations.

use anyspawn::Spawner;
use thread_aware::ThreadAware;

static_assertions::assert_impl_all!(Spawner: Send, Sync, ThreadAware, std::fmt::Debug);
static_assertions::assert_impl_all!(anyspawn::SpawnerBuilder: std::fmt::Debug);

#[test]
fn tokio_spawn_and_await() {
    // Avoid enabling Tokio I/O, which would initialize Windows IOCP under Miri.
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    runtime.block_on(async {
        let spawner = Spawner::new_tokio(None);
        let result = spawner.spawn(async { 42 }).await.unwrap();
        assert_eq!(result, 42);
    });
}

#[test]
fn tokio_spawn_fire_and_forget() {
    // Avoid enabling Tokio I/O, which would initialize Windows IOCP under Miri.
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    runtime.block_on(async {
        let spawner = Spawner::new_tokio(None);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let () = spawner
            .spawn(async move {
                tx.send(42).unwrap();
            })
            .await
            .unwrap();

        assert_eq!(rx.await.unwrap(), 42);
    });
}

#[test]
fn tokio_with_handle_spawn_and_await() {
    // Use an I/O-free multi-thread runtime because Tokio runtime selection is the subject under test.
    let rt = tokio::runtime::Builder::new_multi_thread().build().unwrap();
    let spawner = Spawner::new_tokio(rt.handle().clone());

    // Spawning with an explicit handle works even outside a Tokio runtime context.
    let result = rt.block_on(spawner.spawn(async { 42 })).unwrap();
    assert_eq!(result, 42);
}

#[test]
fn tokio_with_handle_spawner_has_debug_output() {
    // Use an I/O-free multi-thread runtime because Tokio runtime selection is the subject under test.
    let rt = tokio::runtime::Builder::new_multi_thread().build().unwrap();
    let spawner = Spawner::new_tokio(rt.handle().clone());
    assert!(!format!("{spawner:?}").is_empty());
}

#[test]
fn tokio_spawn_anywhere() {
    // Avoid enabling Tokio I/O, which would initialize Windows IOCP under Miri.
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    runtime.block_on(async {
        let spawner = Spawner::new_tokio(None);
        let result = spawner.spawn_anywhere(42_i32, |x| async move { x + 1 }).await.unwrap();
        assert_eq!(result, 43);
    });
}

#[test]
fn tokio_with_handle_spawn_anywhere() {
    // Use an I/O-free multi-thread runtime because Tokio runtime selection is the subject under test.
    let rt = tokio::runtime::Builder::new_multi_thread().build().unwrap();
    let spawner = Spawner::new_tokio(Some(rt.handle().clone()));
    let result = rt.block_on(spawner.spawn_anywhere(10_i32, |x| async move { x * 2 })).unwrap();
    assert_eq!(result, 20);
}

#[test]
fn tokio_spawner_has_debug_output() {
    // Avoid enabling Tokio I/O, which would initialize Windows IOCP under Miri.
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    runtime.block_on(async {
        let spawner = Spawner::new_tokio(None);
        assert!(!format!("{spawner:?}").is_empty());
    });
}

#[test]
fn tokio_spawn_blocking() {
    // Avoid enabling Tokio I/O, which would initialize Windows IOCP under Miri.
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    runtime.block_on(async {
        let spawner = Spawner::new_tokio(None);
        let result = spawner.spawn_blocking(|| 21 * 2).await.unwrap();
        assert_eq!(result, 42);
    });
}

#[test]
fn tokio_with_handle_spawn_blocking() {
    // Use an I/O-free multi-thread runtime because Tokio runtime selection is the subject under test.
    let rt = tokio::runtime::Builder::new_multi_thread().build().unwrap();
    let spawner = Spawner::new_tokio(rt.handle().clone());
    let result = rt.block_on(spawner.spawn_blocking(|| 7 * 6)).unwrap();
    assert_eq!(result, 42);
}

#[test]
fn tokio_handle_spawner_preserves_its_runtime_after_relocation() {
    // Use an I/O-free multi-thread runtime because Tokio runtime selection is the subject under test.
    let runtime = tokio::runtime::Builder::new_multi_thread().build().unwrap();
    let original = Spawner::new_tokio(runtime.handle().clone());
    let mut relocated = original.clone();
    _ = thread_aware::Relocator::between_threads().relocate(&mut relocated);

    assert_eq!(futures::executor::block_on(original.spawn(async { 41 })).unwrap(), 41);
    assert_eq!(futures::executor::block_on(relocated.spawn(async { 42 })).unwrap(), 42);
}

#[test]
fn tokio_builder_selects_the_runtime_at_each_spawn() {
    let builder = Spawner::builder_tokio(None);
    assert!(!format!("{builder:?}").is_empty());
    let spawner = builder.clone().build();
    let clone = builder.build();
    for _ in 0..2 {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let expected = runtime.handle().id().to_string();
        runtime.block_on(async {
            for spawner in [&spawner, &clone] {
                assert_eq!(
                    spawner
                        .spawn(async { tokio::runtime::Handle::current().id().to_string() })
                        .await
                        .unwrap(),
                    expected
                );
                assert_eq!(
                    spawner
                        .spawn_anywhere((), |()| async { tokio::runtime::Handle::current().id().to_string() })
                        .await
                        .unwrap(),
                    expected
                );
                assert_eq!(
                    spawner
                        .spawn_blocking(|| tokio::runtime::Handle::current().id().to_string())
                        .await
                        .unwrap(),
                    expected
                );
            }
        });
    }
}

#[test]
fn tokio_builder_preserves_an_explicit_runtime() {
    // Use I/O-free multi-thread runtimes because runtime selection is the subject under test.
    let runtime = tokio::runtime::Builder::new_multi_thread().build().unwrap();
    let other = tokio::runtime::Builder::new_multi_thread().build().unwrap();
    for spawner in [
        Spawner::builder_tokio(runtime.handle().clone()).build(),
        Spawner::builder_tokio(Some(runtime.handle().clone())).build(),
    ] {
        let expected = runtime.handle().id().to_string();
        other.block_on(async {
            assert_eq!(
                spawner
                    .spawn(async { tokio::runtime::Handle::current().id().to_string() })
                    .await
                    .unwrap(),
                expected
            );
            assert_eq!(
                spawner
                    .spawn_anywhere((), |()| async { tokio::runtime::Handle::current().id().to_string() })
                    .await
                    .unwrap(),
                expected
            );
            assert_eq!(
                spawner
                    .spawn_blocking(|| tokio::runtime::Handle::current().id().to_string())
                    .await
                    .unwrap(),
                expected
            );
        });
    }
}
