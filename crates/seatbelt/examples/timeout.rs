// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.
#![expect(clippy::unwrap_used, reason = "sample code")]

//! This example uses timeout middleware.
//!
//! It cancels operations that take too long.

use std::future::pending;
use std::time::Duration;

use layered::{Execute, Service, Stack};
use ohno::{AppError, app_err};
use seatbelt::ResilienceContext;
use seatbelt::timeout::Timeout;
use tick::Clock;

#[path = "support/print.rs"]
mod print;

const TIMEOUT_DURATION: Duration = Duration::from_millis(100);

#[tokio::main]
async fn main() {
    let clock = Clock::new_tokio();

    // Create shared configuration.
    let context = ResilienceContext::new(&clock).observed(print::print_sink());

    // Define a stack with a timeout layer.
    let stack = (
        Timeout::layer("my_timeout", &context)
            // Set the timeout duration.
            .timeout(TIMEOUT_DURATION)
            // Create the error output for a timeout.
            .timeout_error(|args| app_err!("timeout occurred, timeout: {}ms", args.timeout().as_millis())),
        Execute::new(move |_input| pending::<Result<(), AppError>>()),
    );

    // Create the service from the stack.
    let service = stack.into_service();

    for i in 0..10 {
        // Execute the service. The call returns a timeout error.
        let timeout_error = service.execute(i.to_string()).await.unwrap_err();
        println!("{i} attempt, error: {timeout_error}");
    }
}
