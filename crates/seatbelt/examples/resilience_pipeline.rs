// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! This example combines retry and timeout middleware in one pipeline.

use std::time::Duration;

use layered::{Execute, Service, Stack};
use seatbelt::retry::Retry;
use seatbelt::timeout::Timeout;
use seatbelt::{RecoveryInfo, ResilienceContext};
use tick::Clock;

#[path = "support/print.rs"]
mod print;

#[tokio::main]
async fn main() {
    let clock = Clock::new_tokio();

    // Create shared configuration for the middleware.
    let context = ResilienceContext::new(&clock).observed(print::print_sink()).name("my_pipeline");

    // Define a stack with retry and timeout middleware.
    let stack = (
        Retry::layer("my_retry", &context)
            // Clone the input for each retry.
            .clone_input()
            // Classify the output.
            .recovery_with(|output: &String, _args| match output.as_str() {
                "error" | "timeout" => RecoveryInfo::retry(),
                _ => RecoveryInfo::never(),
            }),
        Timeout::layer("my_timeout", &context)
            .timeout(Duration::from_secs(1))
            .timeout_output(|_args| "timeout".to_string()),
        Execute::new(execute_operation),
    );

    // Build the service.
    let service = stack.into_service();

    // Execute the service with an input.
    let output = service.execute("value".to_string()).await;

    println!("execution finished, output: {output}");
}

async fn execute_operation(input: String) -> String {
    if fastrand::i16(0..10) > 4 { "error".to_string() } else { input }
}
