// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for request timeout behavior.

use std::time::Duration;

use fetch::fake::FakeDeps;
use fetch::{HttpClient, Recovery, RecoveryInfo};
use http_extensions::FakeHandler;
use observed::Sink;
use ohno::Labeled;
use tick::ClockControl;

#[test]
fn borrowed_fake_clock_tracks_manual_advances() {
    let control = ClockControl::new();
    let clock = control.to_clock();
    let deps = FakeDeps::from(&clock);
    let start = deps.clock.instant();
    let advance = Duration::from_secs(2);

    control.advance(advance);

    assert_eq!(deps.clock.instant().duration_since(start), advance);
}

#[test]
fn response_timeout() {
    futures::executor::block_on(async {
        let handler = FakeHandler::never_completes();
        let clock = ClockControl::new().auto_advance_timers(true).to_clock();
        let client = HttpClient::builder_fake(
            handler,
            FakeDeps::new(&clock, http_extensions::HttpBodyBuilder::new_fake(), Sink::noop()),
        )
        .minimal_pipeline()
        .build();

        let err = client
            .get("https://example.com")
            .response_timeout(Duration::from_secs(10))
            .fetch()
            .await
            .unwrap_err();

        assert_eq!(err.recovery(), RecoveryInfo::retry());
        assert_eq!(err.label(), "response_timeout");
    });
}

testing::init_tracing!();
