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
        let [summary, chart] = Layout::vertical([Constraint::Length(6), Constraint::Min(0)]).areas(area);
        let lines = vec![
            Line::from(format!("Thread: {}", worker_thread(worker))),
            Line::from(format!(
                "Current task: {}",
                worker.current_task.map_or_else(|| "-".into(), |id| format!("#{id}"))
            )),
            Line::from(format!("Park events: {}", format_count(worker.park_events))),
            Line::from(format!("Unpark events: {}", format_count(worker.unpark_events))),
        ];
        frame.render_widget(
            Paragraph::new(aligned_details(lines)).block(table_ui::focused_block(title, false)),
            summary,
        );
        draw_histogram_pair(
            frame,
            chart,
            ("Poll duration", &worker.metrics.poll_samples),
            ("Scheduling delay", &worker.scheduling_samples),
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
            "Total queue wait: {}",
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
