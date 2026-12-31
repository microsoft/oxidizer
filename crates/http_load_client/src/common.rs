// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt::{Display, Formatter};
use std::str::FromStr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use http::Version;
use performables::arc::Arc;
use thread_aware::ThreadAware;
use tick::Clock;

use crate::latency::LatencyHistogram;
use crate::scheduler::Scheduler;
use crate::server_control::ServerReport;

#[derive(Debug, Clone)]
pub(crate) struct ExampleContext {
    pub scheduler: Scheduler,
    pub clock: Clock,

    /// Delay before this task's first open-loop arrival, used to spread tasks across the
    /// whole-run arrival interval instead of releasing them as one synchronized burst.
    pub arrival_offset: Duration,

    /// Gap between successive arrivals for this task when running open loop, or `None` for the
    /// closed-loop default where the next request is issued once the previous one answered.
    pub arrival_interval: Option<Duration>,

    /// One shared start instant for every measured open-loop worker.
    pub schedule_started: Arc<OnceLock<Instant>>,
}

impl ExampleContext {
    pub(crate) fn new(
        scheduler: Scheduler,
        clock: Clock,
        arrival_offset: Duration,
        arrival_interval: Option<Duration>,
        schedule_started: Arc<OnceLock<Instant>>,
    ) -> Self {
        Self {
            scheduler,
            clock,
            arrival_offset,
            arrival_interval,
            schedule_started,
        }
    }
}

/// HTTP protocol version required for every request in a load test.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProtocolVersion {
    /// HTTP/1.1.
    #[default]
    Http1,
    /// HTTP/2.
    Http2,
    /// HTTP/3.
    Http3,
}

impl Display for ProtocolVersion {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http1 => write!(f, "HTTP/1.1"),
            Self::Http2 => write!(f, "HTTP/2"),
            Self::Http3 => write!(f, "HTTP/3"),
        }
    }
}

impl FromStr for ProtocolVersion {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "http/1.1" | "h1" | "http1" => Ok(Self::Http1),
            "http/2" | "h2" | "http2" => Ok(Self::Http2),
            "http/3" | "h3" | "http3" => Ok(Self::Http3),
            _ => Err(format!("unrecognized protocol version: {s}")),
        }
    }
}

impl From<ProtocolVersion> for &[Version] {
    fn from(value: ProtocolVersion) -> Self {
        match value {
            ProtocolVersion::Http1 => &[Version::HTTP_11],
            ProtocolVersion::Http2 => &[Version::HTTP_2],
            ProtocolVersion::Http3 => &[Version::HTTP_3],
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ClientSharing {
    Shared,
    PerWorker,
    PerTask,
}

impl FromStr for ClientSharing {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "Shared" | "shared" => Ok(Self::Shared),
            "PerWorker" | "per-worker" => Ok(Self::PerWorker),
            "PerTask" | "per-task" => Ok(Self::PerTask),
            _ => Err("unrecognized HTTP client sharing mode"),
        }
    }
}

impl Display for ClientSharing {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Shared => write!(f, "shared"),
            Self::PerWorker => write!(f, "per-worker"),
            Self::PerTask => write!(f, "per-task"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestPipeline {
    Minimal,
    Standard,
}

impl FromStr for RequestPipeline {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "minimal" => Ok(Self::Minimal),
            "standard" => Ok(Self::Standard),
            _ => Err("unrecognized HTTP request pipeline"),
        }
    }
}

impl Display for RequestPipeline {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Minimal => write!(f, "minimal"),
            Self::Standard => write!(f, "standard"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ResponseCompression {
    #[default]
    None,
    Gzip,
    Deflate,
    Brotli,
}

impl ResponseCompression {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Gzip => "gzip",
            Self::Deflate => "deflate",
            Self::Brotli => "brotli",
        }
    }
}

impl Display for ResponseCompression {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ResponseCompression {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "none" => Ok(Self::None),
            "gzip" => Ok(Self::Gzip),
            "deflate" => Ok(Self::Deflate),
            "brotli" | "br" => Ok(Self::Brotli),
            _ => Err(format!("unrecognized response compression: {s}")),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TaskSpawn {
    #[default]
    Limited,
    Frequent,
}

impl Display for TaskSpawn {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Limited => write!(f, "limited"),
            Self::Frequent => write!(f, "frequent"),
        }
    }
}

impl FromStr for TaskSpawn {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "limited" => Ok(Self::Limited),
            "frequent" => Ok(Self::Frequent),
            _ => Err(format!("unrecognized task spawn mode: {s}")),
        }
    }
}

/// Aggregated request and process measurements from a load-test run.
#[derive(Debug, Clone, Default, ThreadAware)]
pub struct Statistics {
    pub total: usize,
    pub success: usize,
    pub failure: usize,
    pub actual_duration: Duration,

    // These fields are only populated for the aggregated statistics
    // that combine the entire run, as they are measured globally.
    #[thread_aware(skip)]
    pub memory_allocations: alloc_tracker::Report,
    #[thread_aware(skip)]
    pub processor_time: all_the_time::Report,
    pub processor_usage_ratio: f64,
    pub processor_cycles_per_req: u64,

    /// Latency of successful requests in the measured phase.
    ///
    /// Recorded per worker and merged, so the aggregate covers the whole run.
    #[thread_aware(skip)]
    pub latency: LatencyHistogram,

    /// What the server reported for this run's measured phase, when the operator asked for it.
    #[thread_aware(skip)]
    pub server_report: Option<ServerReport>,
}

impl Statistics {
    #[must_use]
    pub fn success_rate(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            (self.success as f64) / (self.total as f64)
        }
    }

    #[must_use]
    pub fn throughput(&self, duration: Duration) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            (self.total as f64) / duration.as_secs_f64()
        }
    }
}

impl std::ops::Add for Statistics {
    type Output = Self;

    fn add(self, rhs: Self) -> Self::Output {
        let mut latency = self.latency;
        latency.merge_from(&rhs.latency);

        Self {
            total: self.total + rhs.total,
            success: self.success + rhs.success,
            failure: self.failure + rhs.failure,
            actual_duration: self.actual_duration.max(rhs.actual_duration),
            memory_allocations: alloc_tracker::Report::merge(
                &self.memory_allocations,
                &rhs.memory_allocations,
            ),
            processor_time: all_the_time::Report::merge(&self.processor_time, &rhs.processor_time),
            processor_usage_ratio: 0.0, // Will be calculated in complete_measured_phase
            processor_cycles_per_req: 0, // Will be calculated in complete_measured_phase
            latency,
            // Only the runner's tracker ever sets this, so at most one side carries it.
            server_report: self.server_report.or(rhs.server_report),
        }
    }
}
