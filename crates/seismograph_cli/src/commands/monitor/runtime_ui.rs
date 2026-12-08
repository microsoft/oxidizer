// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime worker activity presentation.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::super::app::RuntimeWorkersFocus;
use super::super::formatting::{format_count, format_runtime_duration};
use super::super::runtime::RuntimeWorkerSummary;
use super::super::table_ui;
use super::draw_empty_panel_with_message;
use super::runtime_group_ui::{aligned_details, draw_histogram_pair};

fn worker_thread(worker: &RuntimeWorkerSummary) -> String {
    if worker.thread_name.is_empty() {
        "-".into()
    } else {
        worker.thread_name.clone()
    }
}

fn duration(value: Option<u64>) -> String {
    value.map_or_else(|| "-".into(), format_runtime_duration)
}

fn format_average_tenth(total: u128, count: u64) -> String {
    let divisor = u128::from(count);
    let tenths = (total.saturating_mul(10).saturating_add(divisor / 2)) / divisor;
    format!("{}.{}", tenths / 10, tenths % 10)
}

fn average_cycle(worker: &RuntimeWorkerSummary) -> String {
    let cycles = &worker.cycles;
    if cycles.cycles == 0 {
        return "-".into();
    }
    let average = cycles.duration.mean.map(|mean| u64::try_from(mean.as_nanos()).unwrap_or(u64::MAX));
    let label = if cycles.cycles == 1 { "cycle" } else { "cycles" };
    format!("{} ({} {label})", duration(average), format_count(cycles.cycles))
}

fn average_cycle_tasks(worker: &RuntimeWorkerSummary) -> String {
    let cycles = &worker.cycles;
    if cycles.cycles == 0 {
        return "-".into();
    }
    let new_total = u128::from(cycles.new_tasks.total);
    let woken_total = u128::from(cycles.woken_tasks.total);
    let total = new_total.saturating_add(woken_total);
    format!(
        "{} ({} new, {} woken)",
        format_average_tenth(total, cycles.cycles),
        format_average_tenth(new_total, cycles.cycles),
        format_average_tenth(woken_total, cycles.cycles),
    )
}

pub(in crate::commands::monitor) fn draw_worker_activity(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    worker: Option<&RuntimeWorkerSummary>,
    focus: RuntimeWorkersFocus,
) {
    if area.is_empty() {
        return;
    }
    let title = match focus {
        RuntimeWorkersFocus::Asynchronous => " Async Worker Activity ",
        RuntimeWorkersFocus::Blocking => " Blocking Worker Activity ",
    };
    let Some(worker) = worker else {
        draw_empty_panel_with_message(frame, area, title, Some("Select a worker."));
        return;
    };
    if focus == RuntimeWorkersFocus::Asynchronous {
        let [summary, chart] = Layout::vertical([Constraint::Length(8), Constraint::Min(0)]).areas(area);
        let lines = vec![
            Line::from(format!("Thread: {}", worker_thread(worker))),
            Line::from(format!(
                "Current task: {}",
                worker.current_task.map_or_else(|| "-".into(), |id| format!("#{id}"))
            )),
            Line::from(format!("Park events: {}", format_count(worker.park_events))),
            Line::from(format!("Unpark events: {}", format_count(worker.unpark_events))),
            Line::from(format!("Avg cycle: {}", average_cycle(worker))),
            Line::from(format!("Avg cycle tasks: {}", average_cycle_tasks(worker))),
        ];
        frame.render_widget(
            Paragraph::new(aligned_details(lines)).block(table_ui::focused_block(title, false)),
            summary,
        );
        draw_histogram_pair(
            frame,
            chart,
            ("Poll duration", &worker.metrics.poll_samples),
            ("Poll delay", &worker.poll_delay_samples),
        );
        return;
    }
    let lines = vec![
        Line::from(format!("Thread: {}", worker_thread(worker))),
        Line::from(format!(
            "Current task: {}",
            worker.current_task.map_or_else(|| "-".into(), |id| format!("#{id}"))
        )),
        Line::from(format!("Queue samples: {}", format_count(worker.blocking.queue_time.samples))),
        Line::from(format!(
            "Total queue time: {}",
            duration((worker.blocking.queue_time.samples != 0).then_some(worker.blocking.queue_time.total_nanos))
        )),
        Line::from(format!(
            "Execution samples: {}",
            format_count(worker.blocking.execution_time.samples)
        )),
        Line::from(format!(
            "Total execution: {}",
            duration((worker.blocking.execution_time.samples != 0).then_some(worker.blocking.execution_time.total_nanos))
        )),
    ];
    frame.render_widget(
        Paragraph::new(aligned_details(lines)).block(table_ui::focused_block(title, false)),
        area,
    );
}
