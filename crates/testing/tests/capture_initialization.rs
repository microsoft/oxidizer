// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! This target deliberately has no initializer: helpers must reject capture before initialization.

#[test]
#[should_panic(expected = "tracing capture was used before the shared test subscriber was initialized")]
fn thread_local_capture_requires_initialization() {
    let capture = testing::tracing_logs::Capture::new();
    drop(capture.subscriber());
}

#[test]
#[should_panic(expected = "tracing capture was used before the shared test subscriber was initialized")]
fn process_buffer_requires_initialization() {
    drop(testing::tracing_logs::write_to_stdout_and_buffer());
}
