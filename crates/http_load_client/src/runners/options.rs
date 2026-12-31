// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::num::NonZeroUsize;
use std::time::Duration;

use thread_aware::{Thread, ThreadAware};

use crate::common::{
    ClientSharing, ProtocolVersion, RequestPipeline, ResponseCompression, TaskSpawn,
};
use crate::url::Url;
use crate::{ClientType, ExampleType};

#[derive(Debug, Clone, Copy)]
pub enum ExecutionMode {
    Duration(Duration),
    RequestsPerTask(usize),
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub client: ClientType,
    pub execution_mode: ExecutionMode,
    pub uri: Url,
    pub warmup: Duration,
    pub workers: NonZeroUsize,
    pub rate_control: RateControl,
    pub client_sharing: ClientSharing,
    pub protocol: ProtocolVersion,
    pub request_pipeline: RequestPipeline,
    pub compression: ResponseCompression,
    pub task_spawn: TaskSpawn,
    pub example: ExampleType,
    pub scenario_id: String,

    /// Whether to include server resource measurements in this run's result.
    pub measure_server: bool,
}

/// How the client controls request arrivals.
#[derive(Debug, Clone, Copy)]
pub enum RateControl {
    /// Each worker runs this many request loops, each bounded by response completion.
    MaxConcurrency { per_worker: usize },

    /// Requests follow a whole-run schedule independent of response completion.
    ConstantOfferRate { per_second: f64 },
}

impl RunOptions {
    /// Returns the effective response-compression label for result reporting.
    #[must_use]
    pub const fn compression_label(&self) -> &'static str {
        match self.client {
            #[cfg(windows)]
            ClientType::ArtyWithWinHttp => "native",
            ClientType::FetchWithTokio | ClientType::Reqwest | ClientType::ReqwestWithArty => {
                self.compression.as_str()
            }
        }
    }

    pub(crate) const fn tasks_per_worker(&self) -> usize {
        match self.rate_control {
            RateControl::MaxConcurrency { per_worker } => per_worker,
            RateControl::ConstantOfferRate { .. } => 1,
        }
    }

    pub(crate) fn task_count(&self) -> usize {
        self.workers.get().saturating_mul(self.tasks_per_worker())
    }

    #[must_use]
    pub(crate) const fn offered_rate(&self) -> Option<f64> {
        match self.rate_control {
            RateControl::MaxConcurrency { .. } => None,
            RateControl::ConstantOfferRate { per_second } => Some(per_second),
        }
    }

    /// Gap between successive arrivals for one scheduler in constant-rate mode.
    #[must_use]
    pub(crate) fn arrival_interval(&self) -> Option<Duration> {
        let rate = self.offered_rate()?;
        let tasks = self.task_count().max(1);

        #[expect(
            clippy::cast_precision_loss,
            reason = "task counts are small enough to be exact in f64"
        )]
        Some(Duration::from_secs_f64(tasks as f64 / rate))
    }

    /// Delay before one scheduler's first arrival, spreading the whole-run rate across workers.
    #[must_use]
    pub(crate) fn arrival_offset(&self, task_index: usize) -> Duration {
        let Some(rate) = self.offered_rate() else {
            return Duration::ZERO;
        };

        #[expect(
            clippy::cast_precision_loss,
            reason = "task ordinals are small enough to be exact in f64"
        )]
        Duration::from_secs_f64(task_index as f64 / rate)
    }

    pub(crate) fn validate(&self) -> Result<(), ohno::AppError> {
        if self.tasks_per_worker() == 0 {
            ohno::bail!("--concurrency must be greater than zero");
        }

        if let Some(rate) = self.offered_rate()
            && (!rate.is_finite() || rate <= 0.0)
        {
            ohno::bail!("--rate must be a finite number greater than zero");
        }

        if let Some(rate) = self.offered_rate() {
            let spacing = Duration::try_from_secs_f64(1.0 / rate).map_err(|_duration_error| {
                ohno::app_err!("--rate is outside the supported timer range")
            })?;

            if spacing.is_zero() {
                ohno::bail!("--rate exceeds the timer resolution");
            }

            let tasks = self.task_count().max(1);
            #[expect(
                clippy::cast_precision_loss,
                reason = "task counts are small enough to be exact in f64"
            )]
            Duration::try_from_secs_f64(tasks as f64 / rate).map_err(|_duration_error| {
                ohno::app_err!("--rate is outside the supported timer range")
            })?;
        }

        Ok(())
    }
}

impl ThreadAware for RunOptions {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(rate_control: RateControl) -> RunOptions {
        RunOptions {
            client: ClientType::FetchWithTokio,
            execution_mode: ExecutionMode::RequestsPerTask(1),
            uri: Url::from("http://127.0.0.1:8080"),
            warmup: Duration::ZERO,
            workers: NonZeroUsize::new(2).unwrap(),
            rate_control,
            client_sharing: ClientSharing::Shared,
            protocol: ProtocolVersion::Http2,
            request_pipeline: RequestPipeline::Minimal,
            compression: ResponseCompression::None,
            task_spawn: TaskSpawn::Limited,
            example: ExampleType::HelloWorld,
            scenario_id: String::new(),
            measure_server: false,
        }
    }

    #[test]
    fn open_loop_arrivals_are_staggered_across_workers() {
        let options = options(RateControl::ConstantOfferRate { per_second: 100.0 });

        assert_eq!(options.arrival_offset(0), Duration::ZERO);
        assert_eq!(options.arrival_offset(1), Duration::from_millis(10));
        assert_eq!(options.arrival_interval(), Some(Duration::from_millis(20)));
        assert_eq!(options.task_count(), 2);
    }

    #[test]
    fn compression_label_reflects_transport_policy() {
        let mut options = options(RateControl::MaxConcurrency { per_worker: 1 });

        assert_eq!(options.compression_label(), "none");

        options.compression = ResponseCompression::Brotli;
        assert_eq!(options.compression_label(), "brotli");

        #[cfg(windows)]
        {
            options.client = ClientType::ArtyWithWinHttp;
            assert_eq!(options.compression_label(), "native");
        }
    }

    #[cfg(windows)]
    #[test]
    fn winhttp_rejects_algorithm_specific_compression() {
        let mut options = options(RateControl::MaxConcurrency { per_worker: 1 });
        options.client = ClientType::ArtyWithWinHttp;
        options.protocol = ProtocolVersion::Http1;

        crate::validate_client_options(&options).unwrap();

        for compression in [
            ResponseCompression::Gzip,
            ResponseCompression::Deflate,
            ResponseCompression::Brotli,
        ] {
            options.compression = compression;
            crate::validate_client_options(&options).unwrap_err();
        }
    }

    #[test]
    fn fetch_compression_is_supported_with_either_pipeline() {
        let mut options = options(RateControl::MaxConcurrency { per_worker: 1 });

        for client in [ClientType::FetchWithTokio] {
            options.client = client;
            for pipeline in [RequestPipeline::Minimal, RequestPipeline::Standard] {
                options.request_pipeline = pipeline;
                for compression in [
                    ResponseCompression::None,
                    ResponseCompression::Gzip,
                    ResponseCompression::Deflate,
                    ResponseCompression::Brotli,
                ] {
                    options.compression = compression;
                    crate::validate_client_options(&options).unwrap();
                }
            }
        }
    }

    #[test]
    fn invalid_open_loop_rates_are_rejected() {
        for rate in [0.0, -1.0, f64::INFINITY, f64::NAN] {
            options(RateControl::ConstantOfferRate { per_second: rate })
                .validate()
                .unwrap_err();
        }
    }
}
