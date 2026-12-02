// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! File logging across registration, processing, and worker lifetime using fake writers.

use std::time::Duration;

use observed_destination_core::{LogFormatConfig, LoggerProviderBuilderExt};
use observed_destination_file::fakes::FakeFileWriterOpener;
use observed_destination_file::rolling_file_logs;
use opentelemetry::logs::{AnyValue, LogRecord as _, Logger as _, LoggerProvider as _, Severity};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::logs::SdkLoggerProvider;

#[test]
#[cfg_attr(
    miri,
    ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn force_flush_writes_records_with_resource_configured_after_registration() {
    let factory = FakeFileWriterOpener::new("");

    let provider = SdkLoggerProvider::builder()
        .register(
            rolling_file_logs("application.log")
                .format_config(LogFormatConfig::minimal())
                .flush_ack_timeout(Duration::from_secs(12))
                .build()
                .writer_opener(factory.clone()),
        )
        .unwrap()
        .with_resource(Resource::builder_empty().with_service_name("example").build())
        .build();

    // Emit right after `build()`. The first record must still use the configured resource.
    let logger = provider.logger("test");
    let mut record = logger.create_log_record();
    record.set_severity_number(Severity::Warn);
    record.set_body(AnyValue::String("request".into()));

    logger.emit(record);
    provider.force_flush().unwrap();

    let output = factory.output();
    assert!(output.contains("WARN: request\n"));
    assert!(output.contains("service.name=example"));
    assert_eq!(output.matches("<Resource:").count(), 1);

    provider.shutdown().unwrap();
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn shutdown_flushes_pending_records() {
    let factory = FakeFileWriterOpener::new("");

    let provider = SdkLoggerProvider::builder()
        .register(
            rolling_file_logs("application.log")
                .format_config(LogFormatConfig::minimal())
                .build()
                .writer_opener(factory.clone()),
        )
        .unwrap()
        .build();
    let logger = provider.logger("test");
    let mut record = logger.create_log_record();
    record.set_severity_number(Severity::Error);
    record.set_body(AnyValue::String("last record".into()));

    logger.emit(record);
    // Deliberately omit force_flush: shutdown must drain and join the writer.
    provider.shutdown().unwrap();

    assert!(factory.output().ends_with("ERROR: last record\n"));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn custom_buffer_sizes_preserve_records_across_flush_and_shutdown() {
    let body = "x".repeat(1024);
    // Cover bypass, a record larger than capacity, and buffers larger than both records.
    for buffer_size in [0, 64, 256 * 1024, 1024 * 1024] {
        let factory = FakeFileWriterOpener::new("");
        let provider = SdkLoggerProvider::builder()
            .register(
                rolling_file_logs("application.log")
                    .buffer_size(buffer_size)
                    .format_config(LogFormatConfig::minimal())
                    .build()
                    .writer_opener(factory.clone()),
            )
            .unwrap()
            .build();
        let logger = provider.logger("test");
        for severity in [Severity::Warn, Severity::Error] {
            let mut record = logger.create_log_record();
            record.set_severity_number(severity);
            record.set_body(AnyValue::String(body.clone().into()));
            logger.emit(record);
            if severity == Severity::Warn {
                provider.force_flush().unwrap();
                assert!(factory.output().contains(&body));
            }
        }
        provider.shutdown().unwrap();

        let output = factory.output();
        assert_eq!(output.matches(&body).count(), 2);
        assert_eq!(output.matches("<Resource:").count(), 1);
        assert!(output.contains(&format!("WARN: {body}\n")));
        assert!(output.ends_with(&format!("ERROR: {body}\n")));
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn rolling_registration_keeps_existing_contents() {
    let factory = FakeFileWriterOpener::new("existing contents\n");

    let provider = SdkLoggerProvider::builder()
        .register(rolling_file_logs("application.log").build().writer_opener(factory.clone()))
        .unwrap()
        .build();

    // Like `file-rotate`, which opens the active file in append mode, the fake keeps earlier records.
    assert_eq!(factory.output(), "existing contents\n");

    provider.shutdown().unwrap();
}
