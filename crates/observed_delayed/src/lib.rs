// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/observed_delayed/logo.png")]
#![doc(
    html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/observed_delayed/favicon.ico"
)]

//! Delayed (deferred-initialization) event processor.
//!
//! Useful for scenarios where the application needs to emit events before the
//! full configuration is loaded and the real processors are available.
//! The delayed processor buffers events in memory until it is initialized
//! with the real processors, at which point it drains the buffer and forwards
//! subsequent events directly.
//!
//! [`DelayedEventProcessor::new`] returns a `(processor, sender)` pair.
//! The processor buffers events in memory until the sender's
//! [`initialize`](DelayedInitSender::initialize) is called, then drains
//! the buffer through the supplied inner processors and forwards every
//! subsequent event directly.
//!
//! Classified field values are redacted at capture time using the
//! [`data_privacy::RedactionEngine`] passed to
//! [`DelayedEventProcessor::new`]; on replay they are emitted as plain
//! unredacted values.
//!
//! Buffer is limited by capacity and drops oldest events on overflow.
//!
//! # Examples
//!
//! The following example buffers startup events, then uses
//! `observed_otel::processor_builder` to initialize the delayed processor with
//! log and metric destinations.
//!
//! ```
//! # use data_privacy::RedactionEngine;
//! # use observed::processing::EventProcessor;
//! # use observed::{Sink, SinkId, emit, event};
//! # use observed_delayed::{DEFAULT_BUFFER_CAPACITY, DelayedEventProcessor};
//! # use observed_otel::processor_builder;
//! # use observed_destination_file::rolling_file_logs;
//! # use observed_destination_stdout::{stdout_metrics, stdout_logs};
//! # use observed_destination_core::LogFormatConfig;
//! # use opentelemetry_sdk::Resource;
//! # use std::sync::Arc;
//!
//! fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
//!     // ...
//!
//! #     #[event("app.starting")]
//! #     #[info("Application is starting")]
//! #     struct AppStarting;
//! #
//! #     const APP: SinkId = SinkId::new("app");
//! #
//! #     let resource = Resource::builder().build();
//! #     let log_level = log::LevelFilter::Info;
//! #     let log_directory = tempfile::tempdir()?;
//! #     let log_file = log_directory.path().join("app.log");
//! #
//! #
//!     // Set up a Sink from observed crate with a delayed processor.
//!     // It will buffer events until the real processors are ready.
//!     let engine = RedactionEngine::builder().build();
//!     let (processor, init_sender) = DelayedEventProcessor::new(DEFAULT_BUFFER_CAPACITY, engine);
//!     let sink = Sink::builder(APP)
//!         .processors(vec![Arc::new(processor) as Arc<dyn EventProcessor>])
//!         .clock(tick::SimpleClock::new_system())
//!         .build();
//!
//!     // Start emitting events; they will be buffered.
//!     emit!(sink, AppStarting);
//!
//!     // Build the real processors from log and metric destinations.
//!     let processors = processor_builder()
//!         .resource(resource)
//!         .log(rolling_file_logs(&log_file).level(log_level))
//!         .log(
//!             stdout_logs()
//!                 .level(log_level)
//!                 .format_config(LogFormatConfig::default()),
//!         )
//!         .metric(stdout_metrics())
//!         .build()?;
//!
//!     // Use the init_sender to initialize the delayed processor with the real processors;
//!     // This will flush the buffered events and forward subsequent events to the real processors.
//!     let report = init_sender.initialize(processors);
//!
//!     assert_eq!(report.replayed, 1);
//!     assert_eq!(report.dropped, 0);
//!
//!     emit!(sink, AppStarting);
//!     sink.flush().unwrap();
//!
//!     // ...
//! #
//! #    Ok(())
//! }
//! ```

mod delayed;

mod capture;

pub use delayed::{DEFAULT_BUFFER_CAPACITY, DelayedEventProcessor, DelayedInitSender, InitializeReport};
