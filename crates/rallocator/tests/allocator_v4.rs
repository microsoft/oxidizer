// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Whole-process contracts for the Rust snmalloc backend.

rallocator::rallocator!(backend = snmalloc);

const _: &rallocator::Rallocator<rallocator::backend::Snmalloc> = &GLOBAL;

#[test]
fn caught_worker_panics_allow_allocation_during_cleanup_and_afterward() {
    rallocator_testing::caught_worker_panics_allow_allocation_during_cleanup_and_afterward(&GLOBAL);
}

#[test]
fn sizes_alignments_and_payloads() {
    rallocator_testing::sizes_alignments_and_payloads(&GLOBAL);
}

#[test]
fn all_small_sizes_and_class_reuse() {
    rallocator_testing::all_small_sizes_and_class_reuse(&GLOBAL);
}

#[test]
fn zero_realloc_and_oom_preserve_input() {
    rallocator_testing::zero_realloc_and_oom_preserve_input(&GLOBAL);
}

#[test]
fn zeroed_large_allocations_clear_dirty_backend_ranges() {
    rallocator_testing::zeroed_large_allocations_clear_dirty_backend_ranges(&GLOBAL);
}

#[test]
fn zeroed_allocations_clear_dirty_reused_size_classes() {
    rallocator_testing::zeroed_allocations_clear_dirty_reused_size_classes(&GLOBAL);
}

#[test]
fn many_live_objects_survive_shuffled_returns() {
    rallocator_testing::many_live_objects_survive_shuffled_returns(&GLOBAL);
}

#[test]
fn randomized_allocate_resize_and_free_trace_preserves_payloads() {
    rallocator_testing::randomized_allocate_resize_and_free_trace_preserves_payloads(&GLOBAL);
}

#[test]
fn relaxed_pointer_handoffs_support_concurrent_free_only_ownership_transfer() {
    rallocator_testing::relaxed_pointer_handoffs_support_concurrent_free_only_ownership_transfer(&GLOBAL);
}

#[test]
fn many_exited_owners_feed_concurrent_remote_consumers() {
    rallocator_testing::many_exited_owners_feed_concurrent_remote_consumers(&GLOBAL);
}

#[test]
fn owner_exit_remote_free_and_address_reuse_soak() {
    rallocator_testing::owner_exit_remote_free_and_address_reuse_soak(&GLOBAL);
}

#[test]
fn repeated_oversized_failures_leave_allocator_operational() {
    rallocator_testing::repeated_oversized_failures_leave_allocator_operational(&GLOBAL);
}

#[test]
fn owner_exits_before_remote_free() {
    rallocator_testing::owner_exits_before_remote_free(&GLOBAL);
}

#[test]
fn concurrent_publishers_while_owner_drains() {
    rallocator_testing::concurrent_publishers_while_owner_drains(&GLOBAL);
}

#[test]
fn allocations_during_late_tls_teardown() {
    rallocator_testing::allocations_during_late_tls_teardown(&GLOBAL);
}
