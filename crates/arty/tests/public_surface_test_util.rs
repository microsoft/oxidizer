// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Verifies test-utility exports from the public facade.

#[test]
fn clock_control_is_reexported_with_test_util() {
    let _ = std::mem::size_of::<arty::time::ClockControl>();
}
