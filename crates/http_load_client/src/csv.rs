// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! CSV result projection for the load-test executable.

use std::time::SystemTime;

use crate::fmt::SystemTimeExt;
use crate::latency::REPORT_QUANTILES;
use crate::{RateControl, RunOptions, ServerReport, Summary};

/// Ordered result columns shared with the .NET load client.
pub const CSV_HEADER: &str = "time,client,allocator,completion_throughput,workers,concurrency,offered_rate,schedule_duration_secs,completion_duration_secs,success_rate,example,client_sharing,protocol,pipeline,us_per_req,bytes_per_req,allocs_per_req,processor_usage_pct,cycles_per_req,io_model,compression,lat_p50_ms,lat_p90_ms,lat_p95_ms,lat_p99_ms,lat_p999_ms,lat_max_ms,lat_samples,server_configuration,srv_requests,srv_duration_secs,srv_processors,srv_completion_processors_used,srv_busiest_completion_processor_pct,srv_us_per_req,srv_cycles_per_req,srv_processor_usage_pct,srv_processor_time_secs,srv_reads_per_req,srv_bytes_per_read,srv_writes_per_req,srv_bytes_per_write,srv_end_working_set_bytes,srv_peak_working_set_bytes,srv_end_private_bytes";

/// Renders one result row in the order declared by [`CSV_HEADER`].
///
/// The server columns are always present so the schema does not depend on a flag; a run without
/// `--measure-server` reports them as `n/a`, which is also what the CSV merger pads with.
#[must_use]
pub fn format_csv_line(
    options: &RunOptions,
    summary: &Summary,
    now: SystemTime,
    allocator_name: &str,
) -> String {
    let server = summary.statistics.server_report.as_ref();
    let server_field =
        |select: fn(&ServerReport) -> String| server.map_or_else(|| "n/a".to_string(), select);

    let latency = &summary.statistics.latency;
    let latency_ms = |quantile: f64| {
        if latency.is_empty() {
            "n/a".to_string()
        } else {
            format!("{:.3}", latency.quantile(quantile).as_secs_f64() * 1000.0)
        }
    };
    let latency_max_ms = if latency.is_empty() {
        "n/a".to_string()
    } else {
        format!("{:.3}", latency.max().as_secs_f64() * 1000.0)
    };
    let (concurrency, offered_rate) = match options.rate_control {
        RateControl::MaxConcurrency { per_worker } => (per_worker.to_string(), "n/a".to_string()),
        RateControl::ConstantOfferRate { per_second } => {
            ("n/a".to_string(), per_second.to_string())
        }
    };

    format!(
        "{},{},{allocator_name},{},{},{},{},{},{:.3},{:.2},{},{},{},{},{},{},{},{:.1},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
        now.display_ecmascript(),
        options.client,
        summary.completion_throughput,
        options.workers.get(),
        concurrency,
        offered_rate,
        summary
            .schedule_duration_secs
            .map_or_else(|| "n/a".to_string(), |value| format!("{value:.3}")),
        summary.completion_duration_secs,
        summary.success_rate_pct,
        options.example,
        options.client_sharing,
        options.protocol,
        options.request_pipeline,
        summary.us_per_req,
        summary.bytes_per_req,
        summary.allocs_per_req,
        summary.statistics.processor_usage_ratio * 100.0,
        summary.cycles_per_req,
        "n/a",
        options.compression_label(),
        latency_ms(REPORT_QUANTILES[0]),
        latency_ms(REPORT_QUANTILES[1]),
        latency_ms(REPORT_QUANTILES[2]),
        latency_ms(REPORT_QUANTILES[3]),
        latency_ms(REPORT_QUANTILES[4]),
        latency_max_ms,
        latency.count(),
        server_field(|s| s.server_configuration.clone()),
        server_field(|s| s.requests.to_string()),
        server_field(|s| format!("{:.1}", s.duration_secs)),
        server_field(|s| s.processors.to_string()),
        server_field(|s| s.completion_processors_used.to_string()),
        server_field(|s| format!("{:.1}", s.busiest_completion_processor_pct)),
        server_field(|s| format!("{:.2}", s.us_per_req)),
        server_field(|s| {
            s.cycles_per_req
                .map_or_else(|| "n/a".to_string(), |value| value.to_string())
        }),
        server_field(|s| format!("{:.1}", s.processor_usage_pct)),
        server_field(|s| format!("{:.3}", s.processor_time_secs)),
        server_field(|s| {
            s.reads_per_req
                .map_or_else(|| "n/a".to_string(), |value| format!("{value:.2}"))
        }),
        server_field(|s| {
            s.bytes_per_read
                .map_or_else(|| "n/a".to_string(), |value| format!("{value:.0}"))
        }),
        server_field(|s| {
            s.writes_per_req
                .map_or_else(|| "n/a".to_string(), |value| format!("{value:.2}"))
        }),
        server_field(|s| {
            s.bytes_per_write
                .map_or_else(|| "n/a".to_string(), |value| format!("{value:.0}"))
        }),
        server_field(|s| s.end_working_set_bytes.to_string()),
        server_field(|s| s.peak_working_set_bytes.to_string()),
        server_field(|s| s.end_private_bytes.to_string()),
    )
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::time::{Duration, UNIX_EPOCH};

    use serde_json::Value;

    use super::*;
    use crate::{
        ClientSharing, ClientType, ExampleType, ExecutionMode, ProtocolVersion, RequestPipeline,
        ResponseCompression, Statistics, TaskSpawn, Url,
    };

    #[test]
    fn representative_csv_row_matches_shared_schema() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../load_testing/test_data/http-client-csv-conformance.json"
        ))
        .unwrap();
        let columns = fixture["columns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect::<Vec<_>>();

        assert_eq!(CSV_HEADER.split(',').collect::<Vec<_>>(), columns);

        let options = RunOptions {
            client: ClientType::Reqwest,
            execution_mode: ExecutionMode::Duration(Duration::from_millis(1_500)),
            uri: Url::from("https://127.0.0.1:8080"),
            warmup: Duration::ZERO,
            workers: NonZeroUsize::new(2).unwrap(),
            rate_control: RateControl::MaxConcurrency { per_worker: 3 },
            client_sharing: ClientSharing::Shared,
            protocol: ProtocolVersion::Http2,
            request_pipeline: RequestPipeline::Minimal,
            compression: ResponseCompression::None,
            task_spawn: TaskSpawn::Limited,
            example: ExampleType::HelloWorld,
            scenario_id: String::new(),
            measure_server: false,
        };
        let mut summary = Summary {
            statistics: Statistics {
                processor_usage_ratio: 0.25,
                ..Statistics::default()
            },
            completion_throughput: 123.0,
            completion_duration_secs: 2.25,
            schedule_duration_secs: Some(1.5),
            success_rate_pct: 75.0,
            us_per_req: 42,
            cycles_per_req: 84,
            bytes_per_req: 128,
            allocs_per_req: 2,
        };

        let mut expected = fixture["rustRow"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        let allocator_index = columns
            .iter()
            .position(|column| *column == "allocator")
            .unwrap();
        // A distinct label verifies projection of the input independently of executable features.
        let allocator_name = "test-allocator";
        expected[allocator_index] = allocator_name.to_owned();

        for populated in [false, true] {
            if populated {
                let latency = &fixture["populatedLatency"];
                // Distinct bucket bounds expose quantile-column swaps and incorrect unit conversion.
                for group in latency["sampleGroups"].as_array().unwrap() {
                    let sample = Duration::from_micros(group["microseconds"].as_u64().unwrap());
                    for _ in 0..group["count"].as_u64().unwrap() {
                        summary.statistics.latency.record(sample);
                    }
                }
                for (column, value) in latency["expected"].as_object().unwrap() {
                    let index = columns.iter().position(|name| *name == column).unwrap();
                    expected[index] = value.as_str().unwrap().to_owned();
                }
            }

            let actual = format_csv_line(&options, &summary, UNIX_EPOCH, allocator_name)
                .split(',')
                .map(str::to_owned)
                .collect::<Vec<_>>();
            assert_eq!(actual.len(), columns.len());
            assert_eq!(actual, expected);
        }
    }
}
