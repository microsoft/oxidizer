// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(
    clippy::unwrap_used,
    reason = "Load-testing code uses unwrap to fail immediately when setup or execution fails"
)]

//! Command-line HTTP load-testing client binary.

#![allow(
    arithmetic_overflow,
    clippy::cast_precision_loss,
    clippy::arithmetic_side_effects,
    clippy::use_debug,
    reason = "this is a test program"
)]

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::net::ToSocketAddrs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use alloc_tracker::Allocator;
use argh::FromArgs;
use http_load_client::csv::{CSV_HEADER, format_csv_line};
use http_load_client::latency::REPORT_QUANTILES;
use http_load_client::metrics::Summary;
use http_load_client::{
    ClientSharing, ClientType, ExampleType, ExecutionMode, ProtocolVersion, RateControl,
    RequestPipeline, ResponseCompression, RunOptions, ServerReport, TaskSpawn, Url,
};
use nm::Report;
use ohno::IntoAppError;
use tracing::debug;
use tracing_appender::non_blocking::{NonBlockingBuilder, WorkerGuard};
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

#[cfg(not(feature = "mimalloc"))]
#[global_allocator]
static ALLOCATOR: Allocator<std::alloc::System> = Allocator::new(std::alloc::System);

#[cfg(not(feature = "mimalloc"))]
const ALLOCATOR_NAME: &str = "standard";

#[cfg(feature = "mimalloc")]
#[global_allocator]
static ALLOCATOR: Allocator<mimalloc::MiMalloc> = Allocator::new(mimalloc::MiMalloc);

#[cfg(feature = "mimalloc")]
const ALLOCATOR_NAME: &str = "mimalloc";

const DEFAULT_DURATION_SECONDS: usize = 10;

/// Executes HTTP load tests against a URL using different HTTP clients.
#[derive(FromArgs)]
struct Args {
    /// client: `fetch-with-tokio` (default), `reqwest`, `reqwest-with-arty`, or
    /// Windows-only `arty-with-winhttp`
    #[argh(option, default = "ClientType::FetchWithTokio")]
    client: ClientType,

    /// server to generate load against
    #[argh(positional)]
    server: String,

    /// HTTP protocol version to use
    #[argh(option, default = "ProtocolVersion::Http2")]
    protocol: ProtocolVersion,

    /// the duration of the load in seconds (mutually exclusive with --requests-per-task)
    #[argh(option)]
    duration: Option<usize>,

    /// number of requests each task should execute (task = workers x concurrency, mutually exclusive with --duration)
    #[argh(option)]
    requests_per_task: Option<usize>,

    /// warmup duration in seconds
    #[argh(option, default = "5")]
    warmup: usize,

    /// number of concurrent workers
    #[argh(option, default = "NonZeroUsize::MIN")]
    workers: NonZeroUsize,

    /// number of concurrent requests per worker in closed-loop mode (default: 1, mutually
    /// exclusive with --rate)
    #[argh(option)]
    concurrency: Option<usize>,

    /// offered requests per second for the whole run, issued on a fixed schedule regardless of
    /// how fast the server replies (open loop). Latency is then measured from when each request
    /// was due rather than from when it was sent, so a backlog is charged to every request it
    /// delayed. Without this flag each task waits for its reply before issuing the next, which
    /// measures throughput but understates the latency tail. Mutually exclusive with
    /// --concurrency; fractional rates support schedules below one request per second.
    #[argh(option)]
    rate: Option<f64>,

    /// client sharing mode
    #[argh(option, default = "ClientSharing::PerWorker")]
    client_sharing: ClientSharing,

    /// include server processor, memory and transport measurements in the result
    #[argh(switch)]
    measure_server: bool,

    /// the example to run
    #[argh(option, default = "ExampleType::HelloWorld")]
    example: ExampleType,

    /// output format
    ///
    /// When set to `csv`, the values are comma separated and match the `time,client,...`
    /// header written by the file output. The `time` column uses the fixed-width ECMAScript
    /// profile (`YYYY-MM-DDTHH:MM:SS.sssZ`, millisecond precision, UTC).
    #[argh(option, default = "Output::Text")]
    output: Output,

    /// path to CSV file for output (appends if file exists, creates with header if not)
    ///
    /// When specified, results are written to this file instead of stdout.
    /// If the file already exists, results are appended without a header row.
    /// If the file is new or empty, a header row is written first.
    #[argh(option)]
    csv_output: Option<PathBuf>,

    /// emit verbose diagnostics to a log file for troubleshooting purposes (very high overhead)
    #[argh(switch)]
    log_to_file: bool,

    /// scenario ID to associate multiple jobs (defaults to empty string if not specified)
    #[argh(option, default = "String::new()")]
    scenario_id: String,

    /// request pipeline mode, values are `minimal` and `standard` (defaults to `minimal`)
    #[argh(option, default = "RequestPipeline::Minimal")]
    pipeline: RequestPipeline,

    /// response compression mode; `WinHTTP` accepts only `none` and reports `native`
    #[argh(option, default = "ResponseCompression::None")]
    compression: ResponseCompression,

    /// task spawn mode (defaults to `limited`)
    #[argh(option, default = "TaskSpawn::Limited")]
    task_spawn: TaskSpawn,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Output {
    Text,
    Csv,
}

impl FromStr for Output {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "text" => Ok(Self::Text),
            "csv" => Ok(Self::Csv),
            _ => Err(format!("unknown output format: {s}")),
        }
    }
}

fn main() -> Result<(), ohno::AppError> {
    let args: Args = argh::from_env();
    let server = validate(&args)?;
    let mut csv_output = args
        .csv_output
        .as_deref()
        .map(CsvOutput::open)
        .transpose()?;

    let options = create_run_options(&args, server);

    if args.log_to_file {
        let _logging = initialize_logging()?;

        // When verbose logging is enabled, we dump metrics every 10 seconds. This is mostly to
        // ensure they get emitted even if the load test fails to complete normally and never
        // reaches the end of the run.
        thread::spawn(|| {
            loop {
                thread::sleep(Duration::from_secs(10));
                dump_metrics();
            }
        });

        _ = run_load_test(&options, args.output, csv_output.as_mut())?;

        // We dump the metrics to the log at the end of the run when verbose logging is enabled.
        dump_metrics();

        Ok(())
    } else {
        _ = run_load_test(&options, args.output, csv_output.as_mut())?;

        Ok(())
    }
}

fn validate(args: &Args) -> Result<Url, ohno::AppError> {
    if args.requests_per_task.is_some() && args.duration.is_some() {
        ohno::bail!(
            "Error: --duration and --requests-per-task are mutually exclusive. Please specify only one."
        );
    }

    match (args.concurrency, args.rate) {
        (Some(_), Some(_)) => {
            ohno::bail!("Error: --concurrency and --rate are mutually exclusive.");
        }
        (Some(0), None) => {
            ohno::bail!("Error: --concurrency must be greater than zero.");
        }
        _ => {}
    }

    let server = Url::parse(&args.server)?;

    // Check the example first
    _ = ToSocketAddrs::to_socket_addrs(&(server.host(), server.port())).into_app_err(format!(
        "the provided server '{}' is invalid and load testing cannot be executed",
        args.server
    ))?;

    Ok(server)
}

fn initialize_logging() -> Result<WorkerGuard, ohno::AppError> {
    // The filename will be unique for each run, "http_load_client-unix_seconds.log".
    let unix_seconds = UNIX_EPOCH
        .elapsed()
        .into_app_err("Failed to read the system clock while creating the load client log")?
        .as_secs();
    let file_name = format!("http_load_client-{unix_seconds}.log");
    let log_path = Path::new(".").join(&file_name);

    let file_appender = RollingFileAppender::builder()
        .rotation(Rotation::NEVER)
        .filename_prefix(&file_name)
        .build(".")
        .into_app_err(format!(
            "Failed to initialize load client log file: {}",
            log_path.display()
        ))?;

    let (non_blocking, guard) = NonBlockingBuilder::default()
        // NB! This is lossy - if the buffer is full, log lines are dropped.
        .buffered_lines_limit(100_000_000)
        .finish(file_appender);

    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(non_blocking)
        // No coloring codes or such fancy stuff in the file, please.
        .with_ansi(false)
        .with_thread_ids(true);

    tracing_subscriber::registry()
        .with(file_layer)
        .try_init()
        .into_app_err("Failed to initialize load client file logging")?;

    Ok(guard)
}

fn dump_metrics() {
    let report = Report::collect();
    debug!(message = "I/O metrics report", report = %report);
}

fn create_run_options(args: &Args, server: Url) -> RunOptions {
    let execution_mode = args.requests_per_task.map_or_else(
        || {
            let duration_seconds = args.duration.unwrap_or(DEFAULT_DURATION_SECONDS);
            ExecutionMode::Duration(Duration::from_secs(duration_seconds as u64))
        },
        ExecutionMode::RequestsPerTask,
    );

    let warmup = Duration::from_secs(args.warmup as u64);
    let rate_control = args.rate.map_or_else(
        || RateControl::MaxConcurrency {
            per_worker: args.concurrency.unwrap_or(1),
        },
        |per_second| RateControl::ConstantOfferRate { per_second },
    );

    RunOptions {
        client: args.client,
        execution_mode,
        uri: server,
        warmup,
        workers: args.workers,
        rate_control,
        client_sharing: args.client_sharing,
        protocol: args.protocol,
        request_pipeline: args.pipeline,
        compression: args.compression,
        task_spawn: args.task_spawn,
        example: args.example,
        scenario_id: args.scenario_id.clone(),
        measure_server: args.measure_server,
    }
}

fn run_load_test(
    options: &RunOptions,
    output: Output,
    csv_output: Option<&mut CsvOutput>,
) -> Result<Summary, ohno::AppError> {
    let statistics = http_load_client::run_load_test(options.clone())?;

    // Extract per-request metrics from reports
    let proc_op = statistics
        .processor_time
        .operations()
        .next()
        .expect("a completed load test must include processor time metrics")
        .1;
    let mem_op = statistics
        .memory_allocations
        .operations()
        .next()
        .expect("a completed load test must include memory allocation metrics")
        .1;
    let memory_iterations = mem_op.total_iterations();

    // Calculate derived metrics
    let completion_throughput = statistics.throughput(statistics.actual_duration).round();
    let completion_duration_secs = statistics.actual_duration.as_secs_f64();
    let schedule_duration_secs = match options.execution_mode {
        ExecutionMode::Duration(duration) => Some(duration.as_secs_f64()),
        ExecutionMode::RequestsPerTask(_) => None,
    };

    let summary = Summary {
        completion_throughput,
        completion_duration_secs,
        schedule_duration_secs,
        success_rate_pct: statistics.success_rate() * 100.0,
        us_per_req: proc_op
            .processor_time()
            .map_or(0, |duration| duration.as_micros()),
        cycles_per_req: statistics.processor_cycles_per_req,
        bytes_per_req: mem_op
            .total_bytes_allocated()
            .checked_div(memory_iterations)
            .unwrap_or(0),
        allocs_per_req: mem_op
            .total_allocations_count()
            .checked_div(memory_iterations)
            .unwrap_or(0),
        statistics,
    };

    let now = SystemTime::now();
    let csv_line = format_csv_line(options, &summary, now, ALLOCATOR_NAME);

    match output {
        Output::Text => print_summary(options, &summary),
        Output::Csv => {
            println!("{csv_line}");
        }
    }

    if let Some(csv_output) = csv_output {
        csv_output.write(&csv_line)?;
    }

    Ok(summary)
}

fn print_summary(options: &RunOptions, summary: &Summary) {
    // Multi-line, aligned report.
    // Keep label widths consistent; adjust padding if new fields are added.
    println!("Client         : {:?}", options.client); // can't capture debug with shorthand yet for stable formatting
    println!(
        "Completion rate: {} requests/sec",
        summary.completion_throughput
    );
    println!("Workers        : {workers}", workers = options.workers);
    match options.rate_control {
        RateControl::MaxConcurrency { per_worker } => {
            println!("Concurrency    : {per_worker}");
        }
        RateControl::ConstantOfferRate { per_second } => {
            println!("Offered rate   : {per_second} requests/sec");
        }
    }
    println!("Success Rate   : {:.2}%", summary.success_rate_pct);
    if let Some(schedule_duration_secs) = summary.schedule_duration_secs {
        println!("Schedule window: {schedule_duration_secs:.3} s");
    }
    println!("Completion time: {:.3} s", summary.completion_duration_secs);
    println!("Example        : {}", options.example);
    println!("Client Sharing : {}", options.client_sharing);
    println!("Protocol       : {}", options.protocol);
    println!("Pipeline       : {}", options.request_pipeline);
    println!(
        "Processor usage: {:.1}%",
        summary.statistics.processor_usage_ratio * 100.0
    );
    println!("us/req         : {}", summary.us_per_req);
    println!("cycles/req     : {}", summary.cycles_per_req);
    println!("b/req          : {}", summary.bytes_per_req);
    println!("allocs/req     : {}", summary.allocs_per_req);
    let latency = &summary.statistics.latency;
    if latency.is_empty() {
        println!("Latency (ms)   : n/a (no successful requests)");
    } else {
        println!(
            "Latency (ms)   : p50 {:.3}  p90 {:.3}  p95 {:.3}  p99 {:.3}  p99.9 {:.3}  max {:.3}",
            latency.quantile(REPORT_QUANTILES[0]).as_secs_f64() * 1000.0,
            latency.quantile(REPORT_QUANTILES[1]).as_secs_f64() * 1000.0,
            latency.quantile(REPORT_QUANTILES[2]).as_secs_f64() * 1000.0,
            latency.quantile(REPORT_QUANTILES[3]).as_secs_f64() * 1000.0,
            latency.quantile(REPORT_QUANTILES[4]).as_secs_f64() * 1000.0,
            latency.max().as_secs_f64() * 1000.0,
        );
    }
    println!("Compression    : {}", options.compression_label());
    println!("Allocator      : {ALLOCATOR_NAME}");
    println!("Task Spawn     : {}", options.task_spawn);

    if let Some(server) = &summary.statistics.server_report {
        print_server_report(server);
    }
}

fn print_server_report(server: &ServerReport) {
    println!("--- server (measured window) ---");
    println!("Configuration  : {}", server.server_configuration);
    println!("Requests       : {}", server.requests);
    println!("Duration       : {:.1} s", server.duration_secs);
    println!("Processors     : {}", server.processors);
    println!(
        "Processors used: {} (busiest {:.1}% of requests)",
        server.completion_processors_used, server.busiest_completion_processor_pct
    );
    println!("us/req         : {:.2}", server.us_per_req);
    println!(
        "cycles/req     : {}",
        server
            .cycles_per_req
            .map_or_else(|| "n/a".to_string(), |value| value.to_string())
    );
    println!("Processor usage: {:.1}%", server.processor_usage_pct);
    println!("Processor time : {:.3} s", server.processor_time_secs);
    match (server.reads_per_req, server.bytes_per_read) {
        (Some(reads), Some(bytes)) => {
            println!("Reads/req      : {reads:.2} ({bytes:.0} B each)");
        }
        _ => println!("Reads/req      : n/a"),
    }
    match (server.writes_per_req, server.bytes_per_write) {
        (Some(writes), Some(bytes)) => {
            println!("Writes/req     : {writes:.2} ({bytes:.0} B each)");
        }
        _ => println!("Writes/req     : n/a"),
    }
    println!("End work. set : {} B", server.end_working_set_bytes);
    println!("Peak w. set    : {} B", server.peak_working_set_bytes);
    println!("End private    : {} B", server.end_private_bytes);
}

/// Writes a CSV line to a file, appending if the file exists.
///
/// If the file doesn't exist or is empty, a header row is written first.
struct CsvOutput {
    path: PathBuf,
    file: File,
}

impl CsvOutput {
    /// Opens the selected destination and writes the schema header to an empty file.
    fn open(path: &Path) -> Result<Self, ohno::AppError> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .into_app_err(format!(
                "Failed to open CSV output file: {}",
                path.display()
            ))?;

        if file
            .metadata()
            .into_app_err(format!(
                "Failed to read CSV output file metadata: {}",
                path.display()
            ))?
            .len()
            == 0
        {
            writeln!(file, "{CSV_HEADER}")
                .into_app_err(format!("Failed to write CSV header to: {}", path.display()))?;
        }

        Ok(Self {
            path: path.to_path_buf(),
            file,
        })
    }

    /// Appends one completed benchmark result.
    fn write(&mut self, csv_line: &str) -> Result<(), ohno::AppError> {
        writeln!(self.file, "{csv_line}").into_app_err(format!(
            "Failed to write CSV data to: {}",
            self.path.display()
        ))?;

        Ok(())
    }
}
