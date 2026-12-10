// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::common::Statistics;

/// Post-processed summary of benchmark results, ready for reporting.
#[derive(Debug, Clone)]
pub struct Summary {
    pub statistics: Statistics,
    pub completion_throughput: f64,
    pub completion_duration_secs: f64,
    pub schedule_duration_secs: Option<f64>,
    pub success_rate_pct: f64,
    pub us_per_req: u128,
    pub cycles_per_req: u64,
    pub bytes_per_req: u64,
    pub allocs_per_req: u64,
}
