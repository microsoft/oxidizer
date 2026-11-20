// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared resources and memory access.

use std::sync::LazyLock;

use bytesbuf::mem::GlobalPool;
use compressors::Resources;

static RESOURCES: LazyLock<Resources> = LazyLock::new(|| Resources::new(GlobalPool::new()));

#[test]
fn resources_expose_usable_memory() {
    let resources = &RESOURCES;
    assert!(
        resources.memory().reserve(16).remaining_capacity() >= 16,
        "the memory provider must be reachable"
    );
    assert!(format!("{resources:?}").contains("Resources"));
}

#[test]
fn resources_require_an_application_provider() {
    let memory = GlobalPool::new();
    let resources = Resources::new(memory);
    assert!(resources.memory().reserve(16).remaining_capacity() >= 16);
}
