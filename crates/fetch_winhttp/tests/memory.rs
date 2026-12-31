// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! WinHTTP facade wiring without operating-system resources.

#![cfg(windows)]

use bytesbuf::alloc::BufferAllocator;
use fetch::HttpClient;
use fetch_winhttp::{HttpClientWinHttpExt as _, WinHttpDeps};
use observed::Sink;
use tick::Clock;

#[test]
fn facade_accepts_default_global_allocator_without_building_a_client() {
    let deps = WinHttpDeps::builder(Clock::new_frozen(), Sink::noop()).build();
    let _builder = HttpClient::builder_winhttp(deps).minimal_pipeline();
}

/// Makes sure that the facade accepts caller-selected allocators without opening a session.
#[test]
fn facade_accepts_custom_allocator_dependencies_without_building_a_client() {
    let deps = WinHttpDeps::builder(Clock::new_frozen(), Sink::noop())
        .allocator(BufferAllocator::new(std::alloc::Global))
        .build();
    let _builder = HttpClient::builder_winhttp(deps).minimal_pipeline();
}
