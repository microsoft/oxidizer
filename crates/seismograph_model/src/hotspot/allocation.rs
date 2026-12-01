// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::HashMap;

use seismograph::recorder::event::Address;
use seismograph::snapshot::Symbol;

use super::{Analysis, Category, Config, Finding, FindingKind, FindingSource, Severity};
use crate::Model;

/// Finds large allocation and allocation-churn hotspots.
#[derive(Clone, Debug, Default)]
pub(super) struct AllocationAnalysis;

impl Analysis for AllocationAnalysis {
    fn analyze(&self, model: &Model, config: &Config) -> Vec<Finding> {
        let symbols = model
            .capture()
            .symbols()
            .iter()
            .map(|symbol| (symbol.address.get(), symbol))
            .collect::<HashMap<_, _>>();
        model
            .allocations()
            .hotspots()
            .iter()
            .filter_map(|hotspot| {
                let stack_id = hotspot.stack_id()?;
                let large = hotspot.maximum_bytes() >= config.large_allocation_bytes;
                let churn = hotspot.allocations() >= config.high_allocation_count
                    && hotspot.allocated_bytes() >= config.high_allocated_bytes;
                if !large && !churn {
                    return None;
                }
                let stack = model.capture().stack(&stack_id)?;
                let location = first_application_frame(stack, &symbols);
                let title = if large && churn {
                    "Large repeated allocations"
                } else if large {
                    "Large allocation"
                } else {
                    "High allocation churn"
                };
                let evidence = format!(
                    "{} allocations, {} total, {} maximum",
                    format_count(hotspot.allocations()),
                    format_bytes(hotspot.allocated_bytes()),
                    format_bytes(hotspot.maximum_bytes())
                );
                let fix_direction = match title {
                    "Large repeated allocations" => {
                        "Reuse storage across iterations and stream or chunk the largest temporary values."
                    }
                    "Large allocation" => {
                        "Reuse the large buffer when possible, or stream and process the value in bounded chunks."
                    }
                    _ => {
                        "Reserve predictable capacity and reuse short-lived buffers or collections across iterations."
                    }
                };
                let severity = if hotspot.maximum_bytes() >= config.very_large_allocation_bytes
                    || u128::from(hotspot.allocated_bytes())
                        >= u128::from(config.high_allocated_bytes).saturating_mul(4)
                {
                    Severity::High
                } else {
                    Severity::Medium
                };
                Some(Finding {
                    severity,
                    category: Category::Allocation,
                    kind: FindingKind::Allocation,
                    title: title.into(),
                    evidence: evidence.clone(),
                    location: location.clone(),
                    explanation: "Repeated or large temporary allocations increase allocator work, memory traffic, and peak working set."
                        .into(),
                    agent_instruction: format!(
                        "At {location}, reduce this allocation hotspot ({evidence}). {fix_direction} Preserve behavior and defensive checks. \
                         Add a focused test or benchmark, then compare allocation count, total bytes, and maximum allocation with the same \
                         workload."
                    ),
                    score: hotspot.allocated_bytes().max(hotspot.maximum_bytes()),
                    source: Some(FindingSource::Stack(stack_id)),
                })
            })
            .collect()
    }
}

fn first_application_frame(stack: &[Address], symbols: &HashMap<u64, &Symbol>) -> String {
    stack
        .iter()
        .find_map(|address| {
            let symbol = symbols.get(&address.get()).copied();
            (!is_internal_allocation_frame(symbol)).then(|| format_frame(address.get(), symbol))
        })
        .unwrap_or_else(|| "No application frames after filtering".into())
}

fn is_internal_allocation_frame(symbol: Option<&Symbol>) -> bool {
    let Some(symbol) = symbol else {
        return false;
    };
    if symbol.name.as_deref().is_some_and(|name| {
        let name = name.trim_start_matches('<');
        name.starts_with("rallocator::")
            || name.starts_with("seismograph::")
            || name.starts_with("seismograph_rallocator::")
            || name.starts_with("std::")
            || name.starts_with("alloc::")
            || name.starts_with("core::")
    }) {
        return true;
    }
    symbol.filename.as_deref().is_some_and(|filename| {
        let filename = filename.replace('\\', "/").to_ascii_lowercase();
        filename.contains("/rallocator/")
            || filename.contains("/seismograph/")
            || filename.contains("/seismograph_rallocator/")
            || filename.contains("/library/std/src/")
            || filename.contains("/library/alloc/src/")
            || filename.contains("/library/core/src/")
    })
}

fn format_frame(address: u64, symbol: Option<&Symbol>) -> String {
    let Some(symbol) = symbol else {
        return format!("0x{address:016x}");
    };
    let name = symbol.name.clone().unwrap_or_else(|| format!("0x{address:016x}"));
    let Some(filename) = &symbol.filename else {
        return name;
    };
    let filename = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    match symbol.line {
        Some(line) => format!("{name} ({filename}:{line})"),
        None => format!("{name} ({filename})"),
    }
}

fn format_count(value: u64) -> String {
    let digits = value.to_string();
    let mut output = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.bytes().enumerate() {
        if index != 0 && (digits.len() - index).is_multiple_of(3) {
            output.push(',');
        }
        output.push(char::from(digit));
    }
    output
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
