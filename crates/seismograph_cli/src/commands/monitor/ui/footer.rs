// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Footer bars, key hint styling, capture time formatting, and recording labels.

use std::time::{Duration, Instant};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use seismograph_protocol::message::RecordingConfiguration;

use super::super::app::CaptureMode;
use super::super::data::CapturedSnapshot;

pub(super) const KEY_COLOR: Color = Color::Cyan;

pub(super) fn browse_footer(status: &str) -> Line<'static> {
    Line::from(vec![
        key_span(" F1"),
        Span::raw(" help "),
        Span::raw(format!(" {status}")),
        Span::raw("  "),
        key_span("↑/↓"),
        Span::raw(" select  "),
        key_span("Enter"),
        Span::raw(" connect  "),
        key_span("r"),
        Span::raw(" refresh  "),
        key_span("q"),
        Span::raw(" quit"),
    ])
}

pub(super) fn connected_footer(
    configuration: Option<RecordingConfiguration>,
    capture_mode: CaptureMode,
    snapshot_time: Option<&str>,
    status: &str,
) -> Line<'static> {
    let unknown = configuration.is_none();
    let configuration = configuration.unwrap_or_default();
    let state_style = |enabled| {
        Style::default()
            .fg(if enabled { Color::Green } else { Color::Red })
            .add_modifier(Modifier::BOLD)
    };
    let mut spans = vec![
        key_span(" F1"),
        Span::raw(" help │"),
        Span::raw(if unknown { " Recording UNKNOWN: " } else { " A/E/X/R/I/C: " }),
        Span::styled(
            if configuration.allocations.enabled { "A" } else { "-" },
            state_style(configuration.allocations.enabled),
        ),
        Span::styled(
            if configuration.general_events.enabled { "E" } else { "-" },
            state_style(configuration.general_events.enabled),
        ),
        Span::styled(
            if configuration.arc_dereferences.enabled { "X" } else { "-" },
            state_style(configuration.arc_dereferences.enabled),
        ),
        Span::styled(
            if configuration.runtime_tasks.enabled { "R" } else { "-" },
            state_style(configuration.runtime_tasks.enabled),
        ),
        Span::styled(
            if configuration.io.enabled { "I" } else { "-" },
            state_style(configuration.io.enabled),
        ),
        Span::styled(
            if configuration.cache.enabled { "C" } else { "-" },
            state_style(configuration.cache.enabled),
        ),
        Span::raw(" "),
        key_span("[c configure]"),
        key_span(" [F filters]"),
        Span::raw(" │ "),
        Span::styled(capture_mode.label(), Style::default().fg(Color::Cyan)),
        key_span(" [s]"),
        key_span(" [d mode]"),
        key_span(" [C clear]"),
        Span::raw(" │ "),
        key_span("Tab"),
        Span::raw(" tabs │ drag borders to resize │ "),
        key_span("Esc"),
        Span::raw(" disconnect │ "),
        key_span("q"),
        Span::raw(" quit"),
    ];
    if unknown {
        // Do not render disabled indicators for a state we could not read back.
        spans.drain(3..9);
    }
    if let Some(snapshot_time) = snapshot_time {
        spans.push(Span::raw(format!(" {snapshot_time}")));
    }
    if !status.is_empty() {
        spans.push(Span::raw(format!(" │ {status}")));
    }
    Line::from(spans)
}

pub(super) fn key_span(label: &'static str) -> Span<'static> {
    Span::styled(label, key_style())
}

pub(super) fn key_style() -> Style {
    Style::default().fg(KEY_COLOR).add_modifier(Modifier::BOLD)
}

pub(super) fn snapshot_time_at(snapshot: &CapturedSnapshot, now: Instant, zone: Result<TimeZone, jiff::Error>) -> String {
    let (Some(captured_at), Some(captured_instant)) = (snapshot.captured_at, snapshot.captured_instant) else {
        return "capture time not recorded".into();
    };
    let local = zone.and_then(|zone| Timestamp::try_from(captured_at).map(|timestamp| timestamp.to_zoned_datetime(zone)));
    let time = match local {
        Ok(local) => local.strftime("%H:%M:%S").to_string(),
        Err(error) => format!("capture time unavailable: {error}"),
    };
    format!("{} ({})", time, format_age(now.saturating_duration_since(captured_instant)))
}

pub(super) fn format_age(age: Duration) -> String {
    let seconds = age.as_secs();
    if seconds < 60 {
        format!("{seconds}s ago")
    } else if seconds < 60 * 60 {
        format!("{}m ago", seconds / 60)
    } else {
        format!("{}h ago", seconds / (60 * 60))
    }
}

pub(super) fn recording_configuration_label(configuration: RecordingConfiguration) -> &'static str {
    // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "Iterator::all evaluates a conjunction over all six policies regardless of array order.")]
    let policies = [
        configuration.allocations,
        configuration.general_events,
        configuration.arc_dereferences,
        configuration.runtime_tasks,
        configuration.io,
        configuration.cache,
    ];
    if policies.iter().all(|policy| !policy.enabled) {
        "off"
    } else if policies
        .iter()
        .filter(|policy| policy.enabled)
        .all(|policy| policy.capture_backtraces && policy.sampling_one_in == 1)
    {
        "on"
    } else {
        "custom"
    }
}
