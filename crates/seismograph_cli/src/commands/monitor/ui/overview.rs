// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Info tab rendering, snapshot overview, and aggregate activity chart fallback.

use std::collections::VecDeque;

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Axis, Block, Borders, Chart, Dataset, GraphType, Paragraph, Wrap};
use seismograph_protocol::message::{RecordingConfiguration, RecordingPolicy};
use seismograph_protocol::monitor::MonitorDescriptor;

use super::super::app::{ActivitySample, MonitorTab, format_sampling_percentage, recording_policy_label};
use super::super::formatting::{format_bytes, format_count};
use super::{ConnectedView, ViewOrigin, info_ui};

const INFO_LABEL_WIDTH: usize = 18;

pub(super) fn draw_snapshot_info(frame: &mut ratatui::Frame<'_>, area: Rect, view: &ConnectedView<'_>) {
    match view.origin {
        ViewOrigin::Live(descriptor, recording) => draw_info(
            frame,
            {
                let panels = view.panels.arrange(MonitorTab::Info, area).areas;
                [panels[0], panels[1], panels[2]]
            },
            descriptor,
            recording,
            view,
        ),
        ViewOrigin::Offline(path) => {
            let mut lines = vec![
                info_heading("Snapshot"),
                metric_line("Monitor version", view.monitor_version.into()),
                metric_line("Server version", view.server_version.into()),
                metric_line("File", fit_tail(path.display().to_string(), info_value_width(area.width))),
                metric_line("Mode", "offline snapshot · read-only".into()),
                metric_line("Capture time", "not recorded in the snapshot".into()),
                metric_line("Connection", "none; recording and capture controls are disabled".into()),
            ];
            if let Some(snapshot) = view.snapshot {
                lines.push(info_heading("Contents"));
                lines.push(metric_line(
                    "Source events",
                    format!(
                        "{} accepted · {} overwritten · {} threads",
                        format_count(snapshot.source_total_events()),
                        format_count(snapshot.source_lost_events()),
                        snapshot.visible_thread_count(),
                    ),
                ));
                if let Some(error) = &snapshot.heap_error {
                    lines.push(metric_line("Heap status", error.clone()));
                }
            } else {
                lines.push(info_heading("Status"));
                lines.push(metric_line(
                    "Status",
                    view.snapshot_error.unwrap_or("Loading and decoding snapshot…").into(),
                ));
            }
            frame.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .block(Block::default().title(" Snapshot file ").borders(Borders::ALL)),
                area,
            );
        }
    }
}

fn draw_info(
    frame: &mut ratatui::Frame<'_>,
    [activity_area, details_area, threads_area]: [Rect; 3],
    descriptor: &MonitorDescriptor,
    recording: RecordingConfiguration,
    view: &ConnectedView<'_>,
) {
    info_ui::draw_activity(frame, activity_area, view.live_activity, view.activity_samples);
    info_ui::draw_threads(
        frame,
        &view.panels.rows,
        threads_area,
        view.live_activity,
        view.info_thread_selected,
    );
    let event_capacity = u64::from(recording.event_capacity_per_thread);
    let capacity = usize::try_from(recording.event_capacity_per_thread)
        .ok()
        .and_then(|capacity| seismograph::recorder::EventBufferCapacity::try_from(capacity).ok());
    let memory_per_thread = capacity
        .map(seismograph::recorder::EventBufferCapacity::memory_bytes_per_thread)
        .and_then(|bytes| u64::try_from(bytes).ok())
        // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize memory per thread always fits in u64 on supported Rust targets.")]
        .unwrap_or(u64::MAX);
    let mut lines = vec![
        info_heading("Connection"),
        metric_line("Monitor version", view.monitor_version.into()),
        metric_line("Server version", view.server_version.into()),
        metric_line("Name", descriptor.name.clone()),
        metric_line("Instance", descriptor.instance.clone().unwrap_or_else(|| "-".into())),
        metric_line("PID", descriptor.process_id.to_string()),
        metric_line("OS owner", descriptor.owner.to_string()),
        metric_line(
            "Endpoint",
            fit_tail(descriptor.endpoint.to_string(), info_value_width(details_area.width)),
        ),
        info_heading("Recording"),
        metric_line("Event buffer", format!("{} events / thread", format_count(event_capacity))),
        recording_policy_line("Allocations", recording.allocations),
        recording_policy_line("General events", recording.general_events),
        recording_policy_line("Arc dereferences", recording.arc_dereferences),
        recording_policy_line("Runtime tasks", recording.runtime_tasks),
        recording_policy_line("I/O", recording.io),
        recording_policy_line("Cache", recording.cache),
        metric_line("Memory / thread", format_bytes(memory_per_thread)),
    ];
    if view.recording_unknown {
        lines.truncate(8);
        lines.push(Line::from(
            "Recording state UNKNOWN; waiting for authoritative server configuration.",
        ));
        frame.render_widget(
            Paragraph::new(Text::from(lines))
                .wrap(Wrap { trim: false })
                .block(Block::default().title(" Info ").borders(Borders::ALL)),
            details_area,
        );
        return;
    }
    if let Some(statistics) = view.recorder_statistics {
        lines.push(info_heading("Statistics"));
        lines.extend([
            metric_line("Recorder threads", format_count(statistics.thread_count)),
            metric_line("Telemetry memory", format_bytes(statistics.allocated_bytes)),
            metric_line("Accepted events", format_count(statistics.total_events)),
            metric_line("Retained events", format_count(statistics.retained_events)),
            metric_line("Overwritten events", format_count(statistics.lost_events)),
        ]);
    } else if let Some(allocations) = view.snapshot.and_then(|capture| capture.metadata.allocation_counters.as_ref()) {
        lines.push(info_heading("Captured statistics"));
        lines.extend([
            metric_line("Captured threads", format_count(allocations.thread_count)),
            metric_line(
                "Estimated memory",
                format_bytes(memory_per_thread.saturating_mul(allocations.thread_count)),
            ),
            metric_line("Source accepted", format_count(allocations.total_events)),
            metric_line("Allocator retained", format_count(allocations.retained_events)),
            metric_line("Source overwritten", format_count(allocations.lost_events)),
        ]);
    }
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .wrap(Wrap { trim: false })
            .block(Block::default().title(" Info ").borders(Borders::ALL)),
        details_area,
    );
}

pub(super) fn draw_activity(frame: &mut ratatui::Frame<'_>, area: Rect, samples: &VecDeque<ActivitySample>) {
    if samples.is_empty() {
        frame.render_widget(
            Paragraph::new("Waiting for the first one-second activity sample...")
                .block(Block::default().title(" Live Activity · events / second ").borders(Borders::ALL)),
            area,
        );
        return;
    }
    let points = samples
        .iter()
        .enumerate()
        .map(|(index, sample)| {
            // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "Activity samples are capped at MAX_ACTIVITY_SAMPLES (120), so index always fits in u32.")]
            let index = u32::try_from(index).unwrap_or(u32::MAX);
            (
                f64::from(index),
                // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "Clamping events_per_second above u32::MAX renders identically at the chart top bound.")]
                f64::from(u32::try_from(sample.events_per_second).unwrap_or(u32::MAX)),
            )
        })
        .collect::<Vec<_>>();
    let maximum = points.iter().map(|(_, value)| *value).fold(1.0, f64::max);
    // #[gamma::skip(literal.int_increment, tag = "unreachable", reason = "samples is checked non-empty above, so max() is always Some.")]
    let maximum_label = samples.iter().map(|sample| sample.events_per_second).max().unwrap_or(0);
    // #[gamma::skip(literal.int_increment, tag = "unreachable", reason = "samples is checked non-empty above, so back() is always Some.")]
    let current = samples.back().map_or(0, |sample| sample.events_per_second);
    // #[gamma::skip(literal.int_increment, tag = "unreachable", reason = "samples is checked non-empty above, so back() is always Some.")]
    let total = samples.back().map_or(0, |sample| sample.total_events);
    // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "Activity samples are capped at MAX_ACTIVITY_SAMPLES (120), so len always fits in u32.")]
    let max_x = f64::from(u32::try_from(points.len().saturating_sub(1).max(1)).unwrap_or(u32::MAX));
    let dataset = Dataset::default()
        .marker(symbols::Marker::Braille)
        .graph_type(GraphType::Line)
        .style(Style::default().fg(Color::Cyan))
        .data(&points);
    let chart = Chart::new(vec![dataset])
        .block(
            Block::default()
                .title(format!(
                    " Live Activity · {} events/s · {} total · one-second samples ",
                    format_count(current),
                    format_count(total)
                ))
                .borders(Borders::ALL),
        )
        .x_axis(Axis::default().bounds([0.0, max_x]))
        .y_axis(
            Axis::default()
                .bounds([0.0, maximum])
                .labels([Span::raw("0"), Span::raw(format_count(maximum_label))]),
        );
    frame.render_widget(chart, area);
}

pub(super) fn metric_line(label: &'static str, value: String) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            format!("{label:INFO_LABEL_WIDTH$}: "),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::raw(value),
    ])
}

pub(super) fn info_heading(label: &'static str) -> Line<'static> {
    Line::from(Span::styled(label, Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)))
}

fn info_value_width(area_width: u16) -> usize {
    usize::from(area_width.saturating_sub(2)).saturating_sub(INFO_LABEL_WIDTH + 2)
}

pub(super) fn fit_tail(value: String, width: usize) -> String {
    let count = value.chars().count();
    if count <= width {
        return value;
    }
    if width == 0 {
        return String::new();
    }
    format!("…{}", value.chars().skip(count - width.saturating_sub(1)).collect::<String>())
}

pub(super) fn recording_policy_line(label: &'static str, policy: RecordingPolicy) -> Line<'static> {
    metric_line(
        label,
        format!(
            "{}; backtraces {}; sample 1/{} ({})",
            recording_policy_label(policy),
            if policy.capture_backtraces { "on" } else { "off" },
            format_count(u64::from(policy.sampling_one_in)),
            format_sampling_percentage(policy.sampling_one_in),
        ),
    )
}
