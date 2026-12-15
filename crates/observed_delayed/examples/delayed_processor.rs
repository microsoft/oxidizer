// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Demonstrates `DelayedEventProcessor` — buffer events before the
//! telemetry pipeline is configured, then replay them once config has
//! been loaded.
//!
//! Flow:
//! - Build a `DelayedEventProcessor` and plug it into an sink alongside
//!   an immediate stdout destination.
//! - Emit "Application starting" — it lands on stdout *and* into the
//!   delayed processor's buffer.
//! - Load configuration from `app_config.json` with `serde_json`.
//! - Build the real rolling-file processors in the configured log
//!   directory, inside a temporary directory, and pass them to
//!   `DelayedInitSender::initialize` — the
//!   buffered events are replayed into the file destinations and the fast
//!   path switches to direct forwarding.
//!
//! Run with:
//! ```sh
//! cargo run -p observed_delayed --example delayed_processor
//! ```

use std::path::PathBuf;

use data_privacy::{DataClass, Redactor};
use enterprise_data_taxonomy::EnterpriseDataTaxonomy;
use log::LevelFilter;
use observed::{SinkId, emit, event};
use observed_delayed::{DEFAULT_BUFFER_CAPACITY, DelayedEventProcessor};
use observed_destination_core::LogFormatConfig;
use observed_destination_file::{Retention, rolling_file_logs};
use observed_destination_stdout::stdout_logs;
use observed_otel::RedactionPolicy;
use serde::Deserialize;

#[path = "support/taxonomy.rs"]
mod enterprise_data_taxonomy;

fn main() -> Result<(), ohno::AppError> {
    // The log files go to a temporary directory, which is removed on exit.
    let temp_dir = tempfile::tempdir()?;
    let redaction = build_redaction();

    // The delayed processor buffers events until `initialize` is called.
    // Classified field values are redacted at capture time using the
    // provided engine; on replay they are emitted as plain unredacted values.
    let (delayed_processor, delayed_init) = DelayedEventProcessor::new(DEFAULT_BUFFER_CAPACITY, redaction.build());

    // Build the sink: stdout shows events immediately; the delayed
    // processor records a copy for replay through the file destinations
    // that don't exist yet.
    let sink = observed_otel::builder()
        .id(APP)
        .redaction(redaction)
        .log(stdout_logs().level(LevelFilter::Info))
        .processor(delayed_processor)
        .build()
        .map_err(ohno::AppError::new)?;

    // Pre-config event: visible on stdout right away, buffered for files.
    emit!(sink, AppStarting);

    let config_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/app_config.json");
    println!("Loading configuration from {}", config_path.display());
    let config: AppConfig = serde_json::from_str(&std::fs::read_to_string(config_path)?)?;

    emit!(
        sink,
        ConfigLoaded {
            log_directory: config.log_directory.clone(),
        }
    );

    let log_directory = temp_dir.path().join(&config.log_directory);
    std::fs::create_dir_all(&log_directory)?;

    let app_log = log_directory.join("app.log");
    let rolling_log = log_directory.join("app-rolling.log");

    // Build the real file processors. Each processor owns its OTel
    // provider; dropping the last clone shuts the provider down.
    let file_processors = observed_otel::processor_builder()
        .redaction(build_redaction())
        .log(rolling_file_logs(&app_log).level(config.file_log_level))
        .log(
            rolling_file_logs(&rolling_log)
                .level(LevelFilter::Info)
                .max_file_size(5_000)
                .retention(Retention::MaxFiles(3))
                .compression(false)
                .format_config(LogFormatConfig {
                    include_target: false,
                    include_library: false,
                    include_event_name: true,
                    format_body: true,
                }),
        )
        .build()
        .map_err(ohno::AppError::new)?;

    // Promote: buffered events are replayed through `file_processors`
    // and every subsequent emission reaches them directly.
    let report = delayed_init.initialize(file_processors);
    println!(
        "\nDelayed processor initialized:\n  file:    {}\n  rolling: {}\n  replayed: {}, dropped: {}\n",
        app_log.display(),
        rolling_log.display(),
        report.replayed,
        report.dropped
    );

    for i in 1..=20 {
        emit!(sink, WorkerTick { iteration: i });
    }

    emit!(sink, AppStopping);

    // `sink.flush()` walks every processor — including the delayed
    // one, which forwards to its installed file processors.
    sink.flush().expect("flush sink");

    // Dropping the sink shuts the file providers down, which closes their files.
    drop(sink);

    println!("Done. Log files:");
    for entry in std::fs::read_dir(&log_directory)? {
        let entry = entry?;
        println!("  {} ({} bytes)", entry.file_name().display(), entry.metadata()?.len());
    }

    Ok(())
}

static APP: SinkId = SinkId::new("delayed_example");

#[derive(Deserialize, Debug)]
struct AppConfig {
    log_directory: String,
    #[serde(deserialize_with = "deserialize_level_filter")]
    file_log_level: LevelFilter,
}

fn deserialize_level_filter<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<LevelFilter, D::Error> {
    let s = String::deserialize(deserializer)?;
    s.parse().map_err(serde::de::Error::custom)
}

const PUBLIC: EnterpriseDataTaxonomy = EnterpriseDataTaxonomy::PublicNonPersonalData;

#[event("app.starting")]
#[info("Application starting")]
struct AppStarting;

#[event("config.loaded")]
#[info("Configuration loaded — log_directory={log_directory}")]
struct ConfigLoaded {
    #[data_class(PUBLIC)]
    log_directory: String,
}

#[event("worker.tick")]
#[info("Worker tick {iteration}")]
struct WorkerTick {
    #[data_class(PUBLIC)]
    iteration: i64,
}

#[event("app.stopping")]
#[info("Application stopping")]
struct AppStopping;

fn build_redaction() -> RedactionPolicy {
    struct PassthroughRedactor;
    impl Redactor for PassthroughRedactor {
        fn redacts(&self, _data_class: &DataClass) -> bool {
            false
        }

        fn redact(&self, _data_class: &DataClass, value: &str, output: &mut dyn std::fmt::Write) -> std::fmt::Result {
            output.write_str(value)
        }
    }

    RedactionPolicy::new().class(EnterpriseDataTaxonomy::PublicNonPersonalData.data_class(), PassthroughRedactor)
}
