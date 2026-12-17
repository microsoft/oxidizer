// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Spawner diagnostics and explicit runtime selection without an ambient runtime.

#![cfg(feature = "tokio")]

use anyspawn::Spawner;
use thread_aware::{Thread, ThreadAware};

struct RelocationSeen(bool);

impl ThreadAware for RelocationSeen {
    fn relocate(&mut self, _: Option<&Thread>, _: &Thread) {
        self.0 = true;
    }
}

#[test]
fn default_tokio_spawner_is_debuggable_and_executes_tasks() {
    // Avoid enabling Tokio I/O, which would initialize Windows IOCP under Miri.
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    runtime.block_on(async {
        let spawner = Spawner::new_tokio(None);
        assert!(!format!("{spawner:?}").is_empty());
        assert_eq!(spawner.spawn(async { 42 }).await.unwrap(), 42);
    });
}

#[test]
fn explicit_tokio_handle_spawns_outside_entered_runtime() {
    // Leave Tokio I/O disabled: Miri on Windows does not support the I/O driver's initialization.
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let builder = Spawner::builder_tokio(runtime.handle().clone());
    assert!(!format!("{builder:?}").is_empty());
    let spawner = builder.build();
    let task = spawner.spawn(async { 42 });
    assert_eq!(runtime.block_on(task).unwrap(), 42);
}

#[test]
fn tokio_spawn_anywhere_preserves_payload_without_relocation() {
    // Leave Tokio I/O disabled: Miri on Windows does not support the I/O driver's initialization.
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let spawner = Spawner::new_tokio(runtime.handle().clone());
    assert!(
        !runtime
            .block_on(spawner.spawn_anywhere(RelocationSeen(false), |data| async move { data.0 }))
            .unwrap()
    );
    assert_eq!(runtime.block_on(spawner.spawn_blocking(|| 11)).unwrap(), 11);
}
