// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for HTTP timeout handling.

use std::time::Duration;

use futures::executor::block_on;
use http::StatusCode;
use http_extensions::{FakeHandler, HttpError, HttpRequestBuilder};
use layered::{Service, Stack};
use ohno::Labeled;
use seatbelt::{Recovery, RecoveryKind};
use seatbelt_http::HttpResilienceContext;
use seatbelt_http::timeout::{HttpTimeout, HttpTimeoutLayerExt};
use tick::ClockControl;

#[test]
fn timeout_fires_on_slow_handler() {
    let handler = FakeHandler::never_completes();
    let clock = ClockControl::default().auto_advance_timers(true).to_clock();
    let context = HttpResilienceContext::new(&clock);
    let timeout = Duration::from_secs(5);

    let service = (HttpTimeout::layer("test", &context).http_timeout_error().timeout(timeout), handler).into_service();

    let request = HttpRequestBuilder::new_fake().uri("https://example.com").build().unwrap();

    let error = block_on(service.execute(request)).unwrap_err();
    assert_eq!(error.recovery().kind(), RecoveryKind::Retry);
    assert_eq!(error.label(), "response_timeout");
    assert_eq!(error.to_string(), HttpError::timeout(timeout).to_string());
}

#[test]
fn fast_handler_succeeds_within_timeout() {
    let handler = FakeHandler::from(StatusCode::OK);
    let clock = ClockControl::default().auto_advance_timers(true).to_clock();
    let context = HttpResilienceContext::new(&clock);

    let service = (
        HttpTimeout::layer("test", &context)
            .http_timeout_error()
            .timeout(Duration::from_secs(30)),
        handler,
    )
        .into_service();

    let request = HttpRequestBuilder::new_fake().uri("https://example.com").build().unwrap();

    let response = block_on(service.execute(request)).unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}
