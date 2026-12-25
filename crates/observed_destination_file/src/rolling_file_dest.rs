// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Rolling file log destination with automatic rotation.

use std::path::{Path, PathBuf};
use std::time::Duration;

use log::LevelFilter;
use observed_destination_core::{
    DestinationResult, IntoLogDestination, LogDestination, LogFormatConfig, SeverityFilter, severity_of_level,
};

use crate::file_writer::FileWriterOpener;
use crate::worker::background_processor;
use crate::{
    DEFAULT_BATCH_DELAY, DEFAULT_BUFFER_SIZE, DEFAULT_FLUSH_ACK_TIMEOUT, DEFAULT_FLUSH_INTERVAL, DEFAULT_QUEUE_CAPACITY, FileLogInitError,
};

/// The rotation size limit must be nonzero.
#[ohno::error]
pub(crate) struct InvalidMaxFileSize;

/// Creates a rolling file log destination builder for the given path.
///
/// # Examples
///
/// Register a destination that uses the default options:
///
/// ```no_run
/// use observed_destination_core::LoggerProviderBuilderExt;
/// use observed_destination_file::rolling_file_logs;
/// use opentelemetry_sdk::logs::SdkLoggerProvider;
///
/// let provider = SdkLoggerProvider::builder()
///     .register(rolling_file_logs("app.log"))?
///     .build();
///
/// // Shutdown writes the buffered records to the file and stops the background writer.
/// provider.shutdown()?;
/// # Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
/// ```
///
/// Set every option:
///
/// ```no_run
/// use std::time::Duration;
///
/// use log::LevelFilter;
/// use observed_destination_core::LogFormatConfig;
/// use observed_destination_file::{Retention, rolling_file_logs};
///
/// let dest = rolling_file_logs("app.log")
///     // Drop records below DEBUG before they reach the file processor.
///     .level(LevelFilter::Debug)
///     // Rotate after the active file grows past 32 MiB.
///     .max_file_size(32 * 1024 * 1024)
///     // Keep at most 10 rotated files. Use Retention::Age(...) for age retention.
///     .retention(Retention::MaxFiles(10))
///     // Compress rotated files with gzip.
///     .compression(true)
///     // Use the compact formatter: timestamp, severity, and formatted body.
///     .format_config(LogFormatConfig::minimal())
///     // Buffer up to 16K log records on the background writer channel.
///     .queue_capacity(16 * 1024)
///     // Coalesce formatted bytes before writing to the rotating file.
///     .buffer_size(256 * 1024)
///     // Flush pending bytes even when no more records arrive.
///     .flush_interval(Duration::from_secs(5))
///     // Pause the writer for 1 ms after it empties the queue, so that records collect.
///     .batch_delay(Duration::from_millis(1))
///     // Wait up to 30 seconds for force_flush to be acknowledged.
///     .flush_ack_timeout(Duration::from_secs(30))
///     // Builds the destination.
///     .build();
/// ```
pub fn rolling_file_logs(path: impl AsRef<Path>) -> RollingFileLogDestinationBuilder {
    RollingFileLogDestination::builder(path.as_ref())
}

/// Policy for retaining rotated log files.
///
/// Either a maximum number of files or an age threshold can be specified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retention {
    /// Delete the oldest files if the rotated file count exceeds this limit.
    MaxFiles(usize),
    /// Delete files whose timestamp suffix is older than this duration.
    Age(Duration),
}

impl Default for Retention {
    fn default() -> Self {
        Self::Age(Duration::from_hours(24 * 30))
    }
}

impl Retention {
    pub(crate) fn to_rotation_limit(self) -> file_rotate::suffix::FileLimit {
        match self {
            Self::MaxFiles(files) => file_rotate::suffix::FileLimit::MaxFiles(files),
            Self::Age(age) => file_rotate::suffix::FileLimit::Age(age),
        }
    }
}

/// A log destination that writes to a file and rotates the file by size.
#[derive(bon::Builder, Debug)]
#[builder(derive(Debug))]
pub struct RollingFileLogDestination {
    /// Path to the log file.
    #[builder(start_fn, into)]
    path: PathBuf,

    #[builder(field = FileWriterOpener::new())]
    writer_opener: FileWriterOpener,

    /// Sets the minimum log level (default: `Info`).
    #[builder(default = LevelFilter::Info)]
    level: LevelFilter,

    /// Sets the maximum file size in bytes before rotation (default: 10 MB).
    /// The size must be nonzero.
    #[builder(default = 10 * 1024 * 1024)]
    max_file_size: usize,

    /// Sets the retention limit for rotated log files (default: 30 days).
    #[builder(default = Retention::default())]
    retention: Retention,

    /// Whether to compress rotated log files with gzip (default: `false`).
    #[builder(default = false)]
    compression: bool,

    /// Sets the log format configuration controlling which fields are included
    /// in the output (default: [`LogFormatConfig::default()`]).
    #[builder(default = LogFormatConfig::default())]
    format_config: LogFormatConfig,

    /// Sets the maximum number of log records buffered in the channel before
    /// new records are dropped and periodically reported in the destination
    /// output as a warning. The capacity must be nonzero.
    #[builder(default = DEFAULT_QUEUE_CAPACITY)]
    queue_capacity: usize,

    /// Sets the write buffer size in bytes.
    ///
    /// Pending bytes reach the rotating writer when the buffer fills, at
    /// `flush_interval`, on `force_flush`, or on shutdown. Set to zero to disable
    /// write buffering.
    /// The capacity is capped at `max_file_size` to keep write batches
    /// proportional to the rotation threshold.
    #[builder(default = DEFAULT_BUFFER_SIZE)]
    buffer_size: usize,

    /// Sets the automatic flush interval.
    ///
    /// Only pending bytes are flushed. New records do not postpone the deadline,
    /// and the worker wakes to flush even when no more records arrive. Actual
    /// timing depends on worker scheduling and I/O. The interval must be nonzero.
    #[builder(default = DEFAULT_FLUSH_INTERVAL)]
    flush_interval: Duration,

    /// Sets how long the background writer pauses after it empties the queue
    /// (default: 1 ms).
    ///
    /// During the pause, new records collect in the queue and do not wake the
    /// writer. The writer then writes them in one batch. This saves most of the
    /// wake-ups of the writer thread, and each wake-up costs system calls.
    /// Records reach the write buffer up to this time later. They reach the file
    /// at the next buffer write or flush, as without the pause. A `force_flush`,
    /// a shutdown, a full queue, or a due automatic flush ends the pause at once.
    /// Set to zero to turn the pause off.
    ///
    /// On Windows, a pause can last until the next tick of the system timer,
    /// about 16 ms at the default timer resolution. Keep the delay short. A long
    /// pause lets a burst of records fill the queue.
    #[builder(default = DEFAULT_BATCH_DELAY)]
    batch_delay: Duration,

    /// Sets the maximum time `force_flush` waits for the background writer to
    /// acknowledge a flush request.
    #[builder(default = DEFAULT_FLUSH_ACK_TIMEOUT)]
    flush_ack_timeout: Duration,
}

impl LogDestination for RollingFileLogDestination {
    fn register(
        self,
        builder: opentelemetry_sdk::logs::LoggerProviderBuilder,
    ) -> DestinationResult<opentelemetry_sdk::logs::LoggerProviderBuilder> {
        if self.max_file_size == 0 {
            return Err(FileLogInitError::caused_by(InvalidMaxFileSize::new()).into());
        }

        background_processor(
            self.format_config,
            || {
                self.writer_opener
                    .open_rolling(&self.path, self.max_file_size, self.retention, self.compression)
            },
            self.queue_capacity,
            self.buffer_size.min(self.max_file_size),
            self.flush_interval,
            self.batch_delay,
            self.flush_ack_timeout,
        )
        .map(|processor| {
            let processor = SeverityFilter::new(severity_of_level(self.level), processor);
            builder.with_log_processor(processor)
        })
    }
}

#[cfg(any(test, feature = "test-util"))]
impl<S: rolling_file_log_destination_builder::State> RollingFileLogDestinationBuilder<S> {
    /// Writes the output to `fake` in place of the native file system.
    ///
    /// The fake records the rotation options but does not rotate or compress output.
    /// Requires the `test-util` feature. Use it only in tests.
    pub fn writer_opener(mut self, fake: crate::fakes::FakeFileWriterOpener) -> Self {
        self.writer_opener = FileWriterOpener::fake(fake);
        self
    }
}

impl<S: rolling_file_log_destination_builder::IsComplete> IntoLogDestination for RollingFileLogDestinationBuilder<S> {
    type Destination = RollingFileLogDestination;

    fn into_log_destination(self) -> RollingFileLogDestination {
        self.build()
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Error, ErrorKind};

    use file_rotate::suffix::FileLimit as RotationFileLimit;
    use observed_destination_core::LoggerProviderBuilderExt;
    use ohno::ErrorExt as _;
    use opentelemetry::logs::{AnyValue, LogRecord as _, Logger as _, LoggerProvider as _, Severity};
    use opentelemetry_sdk::Resource;
    use opentelemetry_sdk::logs::SdkLoggerProvider;

    use super::*;
    use crate::file_writer::fakes::{FakeFileWriterOpener, OpenCall};
    use crate::worker::{InvalidFlushInterval, InvalidQueueCapacity};

    #[test]
    fn retention_limits_convert_to_the_rotating_writer() {
        assert_eq!(Retention::default(), Retention::Age(Duration::from_hours(24 * 30)));
        assert!(matches!(Retention::MaxFiles(3).to_rotation_limit(), RotationFileLimit::MaxFiles(3)));

        // The rotating writer handles ages beyond the representable date range, so
        // even the largest age stays an age limit.
        for age in [Duration::from_mins(1), Duration::MAX] {
            let RotationFileLimit::Age(actual) = Retention::Age(age).to_rotation_limit() else {
                panic!("expected age-based retention");
            };
            assert_eq!(actual, age);
        }
    }

    #[test]
    fn buffer_size_defaults_to_256_kib_and_is_configurable() {
        assert_eq!(rolling_file_logs("app.log").build().buffer_size, 256 * 1024);
        for size in [0, 64, 1024 * 1024] {
            assert_eq!(rolling_file_logs("app.log").buffer_size(size).build().buffer_size, size);
        }
    }

    #[test]
    fn flush_interval_defaults_to_five_seconds_and_is_configurable() {
        assert_eq!(rolling_file_logs("app.log").build().flush_interval, Duration::from_secs(5));
        let interval = Duration::from_millis(25);
        assert_eq!(
            rolling_file_logs("app.log").flush_interval(interval).build().flush_interval,
            interval
        );
    }

    #[test]
    fn registration_rejects_zero_flush_interval_before_opening_file() {
        let factory = FakeFileWriterOpener::new("");

        let error = SdkLoggerProvider::builder()
            .register(
                rolling_file_logs("application.log")
                    .flush_interval(Duration::ZERO)
                    .writer_opener(factory.clone()),
            )
            .unwrap_err();
        let init_error = error.downcast_ref::<FileLogInitError>().unwrap();
        assert!(init_error.find_source::<InvalidFlushInterval>().is_some());
        assert!(init_error.find_source::<Error>().is_none());
        assert!(factory.calls().is_empty());
    }

    #[test]
    fn registration_rejects_zero_queue_capacity_before_opening_file() {
        let factory = FakeFileWriterOpener::new("");

        let error = SdkLoggerProvider::builder()
            .register(
                rolling_file_logs("application.log")
                    .queue_capacity(0)
                    .writer_opener(factory.clone()),
            )
            .unwrap_err();

        // Opening creates the file, so the rejected configuration must not reach the opener.
        let init_error = error.downcast_ref::<FileLogInitError>().unwrap();
        assert!(init_error.find_source::<InvalidQueueCapacity>().is_some());
        assert!(factory.calls().is_empty());
    }

    #[test]
    fn registration_rejects_zero_max_file_size_before_opening_file() {
        let factory = FakeFileWriterOpener::new("");

        let error = SdkLoggerProvider::builder()
            .register(rolling_file_logs("application.log").max_file_size(0).writer_opener(factory.clone()))
            .unwrap_err();

        // The rotating writer would panic on this limit, so registration reports it instead.
        let init_error = error.downcast_ref::<FileLogInitError>().unwrap();
        assert!(init_error.find_source::<InvalidMaxFileSize>().is_some());
        assert!(factory.calls().is_empty());
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn registration_passes_rotation_options_and_applies_level_and_format() {
        let path = Path::new("application.log");
        for retention in [Retention::MaxFiles(1), Retention::Age(Duration::from_mins(1))] {
            for compression in [false, true] {
                let factory = FakeFileWriterOpener::new("");
                let destination = rolling_file_logs(path)
                    .level(LevelFilter::Warn)
                    .max_file_size(128)
                    .retention(retention)
                    .compression(compression)
                    .format_config(LogFormatConfig::minimal())
                    .writer_opener(factory.clone());
                let provider = SdkLoggerProvider::builder()
                    .with_resource(Resource::builder_empty().build())
                    .register(destination)
                    .unwrap()
                    .build();
                let logger = provider.logger("test");
                for severity in [Severity::Info, Severity::Warn] {
                    let mut record = logger.create_log_record();
                    record.set_severity_number(severity);
                    record.set_body(AnyValue::String("request {id}".into()));
                    record.add_attribute("id", 42);
                    logger.emit(record);
                }
                provider.shutdown().unwrap();

                assert_eq!(
                    factory.calls(),
                    [OpenCall {
                        path: path.to_path_buf(),
                        max_file_size: 128,
                        retention,
                        compression,
                    }]
                );
                let output = factory.output();
                assert!(output.contains("WARN: request 42\n"));
                assert!(!output.contains("INFO:"));
                assert!(!output.contains("id="));
            }
        }
    }

    #[test]
    fn registration_reports_file_open_errors() {
        let factory = FakeFileWriterOpener::new("").open_error(ErrorKind::PermissionDenied);
        let error = SdkLoggerProvider::builder()
            .register(rolling_file_logs("application.log").writer_opener(factory.clone()))
            .unwrap_err();

        let init_error = error.downcast_ref::<FileLogInitError>().unwrap();
        assert_eq!(init_error.find_source::<Error>().unwrap().kind(), ErrorKind::PermissionDenied);
        assert!(init_error.find_source::<InvalidFlushInterval>().is_none());
        assert_eq!(factory.calls().len(), 1);
    }
}
