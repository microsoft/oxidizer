// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Rich statistics for one task selected from a task-type group.

use ratatui::layout::{Constraint, Rect};
use ratatui::style::{Modifier, Stylize};
use ratatui::text::Line;
use ratatui::widgets::{Row, Table, TableState};

use super::super::app::{RuntimeDetailMode, RuntimeViewState, TaskPollSort};
use super::super::data::RuntimeTaskSummary;
use super::super::formatting::format_runtime_duration;
use super::super::mouse::{ListTarget, MouseRows};
use super::super::runtime::RuntimeTaskKind;
use super::super::table_ui;
use super::draw_empty_panel_with_message;
use super::runtime_group_ui::{draw_details, draw_histogram, draw_histogram_pair, draw_summary, statistics_heading};

pub(super) fn draw(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    task: Option<&RuntimeTaskSummary>,
    ancestors: &[RuntimeTaskSummary],
    view: RuntimeViewState,
) {
    let Some(task) = task else {
        draw_empty_panel_with_message(frame, area, " Task Details ", Some("Select a task."));
        return;
    };
    let lines = detail_lines(task, ancestors);
    let histogram = match task.kind {
        RuntimeTaskKind::Asynchronous => Some((
            ("Poll duration", task.metrics.poll_samples.as_slice()),
            ("Scheduling delay", task.metrics.ready_samples.as_ref()),
        )),
        RuntimeTaskKind::Blocking | RuntimeTaskKind::Unknown => None,
    };
    let title = format!(" Task Details · #{} ", task.task_id);
    let focused = view.detail_mode == RuntimeDetailMode::Task;
    if let Some((polls, scheduling)) = histogram {
        let chart = draw_summary(frame, area, lines, title, focused, view.activity_scroll);
        draw_histogram_pair(frame, chart, polls, scheduling);
    } else {
        draw_details(frame, area, lines, title, focused, view.activity_scroll);
    }
}

pub(super) fn draw_resizable(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    areas: [Rect; 4],
    task: &RuntimeTaskSummary,
    ancestors: &[RuntimeTaskSummary],
    view: RuntimeViewState,
) {
    let title = format!(" Task Details · #{} ", task.task_id);
    let focused = view.detail_mode == RuntimeDetailMode::Task;
    draw_details(frame, areas[0], detail_lines(task, ancestors), title, focused, view.activity_scroll);
    if task.kind != RuntimeTaskKind::Asynchronous {
        draw_empty_panel_with_message(frame, areas[1], " Polls ", Some("This is not an asynchronous task."));
        draw_empty_panel_with_message(frame, areas[2], " Poll duration ", Some("This is not an asynchronous task."));
        draw_empty_panel_with_message(frame, areas[3], " Scheduling delay ", Some("This is not an asynchronous task."));
        return;
    }
    draw_polls(frame, mouse, areas[1], task, view, view.detail_mode == RuntimeDetailMode::Polls);
    draw_histogram(frame, areas[2], "Poll duration", &task.metrics.poll_samples);
    draw_histogram(frame, areas[3], "Scheduling delay", &task.metrics.ready_samples);
}

fn detail_lines(task: &RuntimeTaskSummary, ancestors: &[RuntimeTaskSummary]) -> Vec<Line<'static>> {
    let mut lines = vec![statistics_heading("Spawn hierarchy")];
    lines.extend(spawn_hierarchy(task, ancestors).into_iter().map(Line::from));
    if task.kind == RuntimeTaskKind::Blocking {
        lines.push(statistics_heading("Lifecycle"));
        lines.push(Line::from(format!("Started: {}", if task.blocking.started { "yes" } else { "no" })));
        lines.push(statistics_heading("Timing"));
        lines.push(Line::from(format!("Queue wait: {}", duration(task.blocking.queue_duration_nanos))));
        lines.push(Line::from(format!(
            "Execution duration: {}",
            duration(task.blocking.execution_duration_nanos)
        )));
    }
    lines
}

fn draw_polls(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    task: &RuntimeTaskSummary,
    view: RuntimeViewState,
    focused: bool,
) {
    let polls = sorted_polls(task, view);
    if polls.is_empty() {
        draw_empty_panel_with_message(frame, area, " Polls ", Some("No completed polls."));
        return;
    }
    let selected_order = view.selected_poll(task.runtime_id, task.task_id);
    let selected = selected_order.and_then(|selected| polls.iter().position(|(order, _)| *order == selected));
    let visible = usize::from(area.height.saturating_sub(3));
    let first = selected.unwrap_or(0).saturating_sub(visible.saturating_sub(1));
    let visible_polls = polls.iter().skip(first).take(visible).collect::<Vec<_>>();
    let rows = visible_polls.iter().map(|(order, poll)| {
        Row::new([
            (*order + 1).to_string(),
            format_runtime_duration(poll.interval.end.saturating_sub(poll.interval.start)),
            duration(poll.scheduling_delay_nanos),
        ])
    });
    let widths = [Constraint::Length(7), Constraint::Length(10), Constraint::Min(14)];
    let sorts = [TaskPollSort::Order, TaskPollSort::Duration, TaskPollSort::SchedulingDelay];
    let targets = sorts.map(ListTarget::RuntimeTaskPollHeader);
    table_ui::register_headers(mouse, area, &widths, &targets);
    let table = Table::new(rows, widths)
        .header(
            Row::new(table_ui::sort_headers(
                vec!["Order", "Duration", "Scheduling delay"],
                &sorts,
                view.poll_sort,
                view.poll_descending,
            ))
            .add_modifier(Modifier::BOLD),
        )
        .column_spacing(1)
        .row_highlight_style(table_ui::selection_style(focused))
        .block(table_ui::focused_block(" Polls ", focused));
    let mut state = TableState::default().with_selected(selected.map(|selected| selected.saturating_sub(first)));
    frame.render_stateful_widget(table, area, &mut state);
    let inner = Rect::new(
        area.x.saturating_add(1),
        area.y.saturating_add(1),
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    );
    for (offset, (order, _)) in visible_polls.into_iter().enumerate() {
        mouse.register_item(
            Rect::new(
                inner.x,
                inner.y.saturating_add(1).saturating_add(u16::try_from(offset).unwrap_or(u16::MAX)),
                inner.width,
                1,
            ),
            ListTarget::RuntimeTaskPolls(task.runtime_id, task.task_id),
            *order,
        );
    }
}

fn sorted_polls(task: &RuntimeTaskSummary, view: RuntimeViewState) -> Vec<(usize, &super::super::runtime_timeline::PollExecution)> {
    super::super::app::sorted_task_poll_orders(task, view)
        .into_iter()
        .filter_map(|order| task.metrics.poll_executions.get(order).map(|poll| (order, poll)))
        .collect()
}

fn spawn_hierarchy(task: &RuntimeTaskSummary, ancestors: &[RuntimeTaskSummary]) -> Vec<String> {
    let mut visited = vec![task.task_id];
    let mut chain = vec![format!("#{}  {}  [selected]", task.task_id, spawn_location(task))];
    let mut parent = task.parent_id;
    while let Some(id) = parent {
        if visited.contains(&id) {
            chain.push(format!("#{id}  cycle detected"));
            break;
        }
        visited.push(id);
        let Some(ancestor) = ancestors
            .iter()
            .find(|ancestor| ancestor.runtime_id == task.runtime_id && ancestor.task_id == id)
        else {
            chain.push(format!("#{id}  task not retained"));
            break;
        };
        chain.push(format!("#{id}  {}", spawn_location(ancestor)));
        parent = ancestor.parent_id;
    }
    chain.reverse();
    chain
        .into_iter()
        .enumerate()
        .map(|(index, task)| format!("{index:>3}  {task}"))
        .collect()
}

fn spawn_location(task: &RuntimeTaskSummary) -> String {
    task.spawned_at.clone().unwrap_or_else(|| {
        task.spawn_stack.first().cloned().unwrap_or_else(|| {
            task.type_descriptor_id.map_or_else(
                || "location not retained".into(),
                |descriptor| format!("descriptor #{descriptor}; location not retained"),
            )
        })
    })
}

fn duration(value: Option<u64>) -> String {
    value.map_or_else(|| "-".into(), format_runtime_duration)
}
