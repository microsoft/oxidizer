// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::frames::{Frames, StackKind};
use super::{Analysis, Config, Finding, FindingKind, FindingSource, Severity, format_count};
use crate::Model;

/// Finds large allocation and allocation-churn hotspots.
#[derive(Clone, Debug, Default)]
pub(super) struct AllocationAnalysis;

impl Analysis for AllocationAnalysis {
    fn analyze(&self, model: &Model, config: &Config) -> Vec<Finding> {
        let frames = Frames::new(model.capture().symbols());
        model
            .allocations()
            .hotspots()
            .iter()
            .filter_map(|hotspot| {
                let stack_id = hotspot.stack_id();
                let large = hotspot.maximum_bytes() >= config.large_allocation_bytes;
                let churn =
                    hotspot.allocations() >= config.high_allocation_count && hotspot.allocated_bytes() >= config.high_allocated_bytes;
                if !large && !churn {
                    return None;
                }
                let stack = stack_id.as_ref().and_then(|id| model.capture().stack(id));
                let location = stack.and_then(|stack| frames.application(stack, StackKind::Allocation));
                let (title, advice) = if large && churn {
                    (
                        "Large repeated allocations",
                        "Test reusing storage across iterations or processing the largest values in chunks.",
                    )
                } else if large {
                    (
                        "Large allocation",
                        "Check whether the largest buffer needs to be contiguous or can be reused.",
                    )
                } else {
                    (
                        "High allocation churn",
                        "Test reusing buffers across iterations instead of allocating them on each pass.",
                    )
                };
                let evidence = format!(
                    "Allocations: {}; total allocated: {}; largest: {}. With no recorded free: {} ({} at last observed size).",
                    format_count(hotspot.allocations()),
                    format_bytes(hotspot.allocated_bytes()),
                    format_bytes(hotspot.maximum_bytes()),
                    format_count(hotspot.live_allocations()),
                    format_bytes(hotspot.live_bytes())
                );
                let next_step = if location.is_some() {
                    format!("{advice} Compare allocation count and total bytes under the same workload.")
                } else {
                    "Capture allocation stacks with application symbols before choosing a call site.".into()
                };
                let severity = if hotspot.maximum_bytes() >= config.very_large_allocation_bytes
                    || u128::from(hotspot.allocated_bytes()) >= u128::from(config.high_allocated_bytes).saturating_mul(4)
                {
                    Severity::High
                } else {
                    Severity::Medium
                };
                Some(Finding {
                    severity,
                    kind: FindingKind::Allocation,
                    title: title.into(),
                    evidence,
                    location: location.unwrap_or_else(|| {
                        if stack.is_some() {
                            "Allocation stack without an application symbol"
                        } else {
                            "Allocations without a captured stack"
                        }
                        .into()
                    }),
                    explanation: "Total bytes measure allocation traffic. A missing free does not prove a leak.".into(),
                    next_step,
                    score: hotspot.allocated_bytes().max(hotspot.maximum_bytes()),
                    source: stack_id.map(FindingSource::Stack),
                })
            })
            .collect()
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIBIBYTE: u64 = 1024;
    const MEBIBYTE: u64 = KIBIBYTE * 1024;
    const GIBIBYTE: u64 = MEBIBYTE * 1024;
    if bytes >= GIBIBYTE {
        format_decimal(bytes, GIBIBYTE, "GiB")
    } else if bytes >= MEBIBYTE {
        format_decimal(bytes, MEBIBYTE, "MiB")
    } else if bytes >= KIBIBYTE {
        format_decimal(bytes, KIBIBYTE, "KiB")
    } else {
        format!("{bytes} B")
    }
}

fn format_decimal(value: u64, unit: u64, suffix: &str) -> String {
    let whole = value / unit;
    let hundredths = value % unit * 100 / unit;
    format!("{whole}.{hundredths:02} {suffix}")
}
