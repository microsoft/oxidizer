// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Statistics contracts for the single-threaded pool API.

use plurality::LocalPool;

#[test]
fn local_stats_count_chunks_and_bytes_only() {
    let pool = LocalPool::<u32>::builder().chunk_size(2).build();
    let held = pool.alloc(1);
    assert_eq!(pool.len(), 0);
    assert_eq!(pool.available(), 2);
    assert_eq!(pool.stats().total_chunks_allocated, 1);
    assert!(pool.stats().total_bytes_allocated > 0);
    drop(held);
}
