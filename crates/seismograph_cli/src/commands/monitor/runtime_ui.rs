// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime worker activity presentation.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Stylize};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Row, Table, TableState};
use seismograph_model::runtime::{BusyPeriod, Worker};

use super::super::app::{BusyPeriodSort, RuntimeDetailMode, RuntimeViewState, RuntimeWorkersFocus};
use super::super::formatting::{format_count, format_runtime_duration};
use super::super::mouse::{ListTarget, MouseRows};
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

fn format_duration(value: std::time::Duration) -> String {
    format_runtime_duration(u64::try_from(value.as_nanos()).unwrap_or(u64::MAX))
}

fn optional_duration(value: Option<std::time::Duration>) -> String {
    value.map_or_else(|| "-".into(), format_duration)
}

fn format_average_tenth(total: u128, count: u64) -> String {
    let divisor = u128::from(count);
    let tenths = (total.saturating_mul(10).saturating_add(divisor / 2)) / divisor;
    format!("{}.{}", tenths / 10, tenths % 10)
}

fn average_cycle(cycles: &seismograph_model::runtime::CycleSummary) -> String {
    if cycles.cycles == 0 {
        return "-".into();
    }
    let label = if cycles.cycles == 1 { "cycle" } else { "cycles" };
    format!(
        "{} ({} {label})",
        optional_duration(cycles.duration.mean),
        format_count(cycles.cycles)
    )
}

fn average_cycle_tasks(cycles: &seismograph_model::runtime::CycleSummary) -> String {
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

fn average_busy_period(busy_periods: &seismograph_model::runtime::BusyPeriodSummary) -> String {
    if busy_periods.periods == 0 {
        return "-".into();
    }
    let label = if busy_periods.periods == 1 { "period" } else { "periods" };
    let avg_cycles = format_average_tenth(u128::from(busy_periods.cycles.total), busy_periods.periods);
    format!(
        "{} ({} {label}, {avg_cycles} cycles)",
        optional_duration(busy_periods.duration.mean),
        format_count(busy_periods.periods)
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
        let [summary, chart] = Layout::vertical([Constraint::Length(9), Constraint::Min(0)]).areas(area);
        let lines = vec![
            Line::from(format!("Thread: {}", worker_thread(worker))),
            Line::from(format!(
                "Current task: {}",
                worker.current_task.map_or_else(|| "-".into(), |id| format!("#{id}"))
            )),
            Line::from(format!("Park events: {}", format_count(worker.park_events))),
            Line::from(format!("Unpark events: {}", format_count(worker.unpark_events))),
            Line::from(format!("Avg busy period: {}", average_busy_period(&worker.busy_periods))),
            Line::from(format!("Avg cycle: {}", average_cycle(&worker.cycles))),
            Line::from(format!("Avg cycle tasks: {}", average_cycle_tasks(&worker.cycles))),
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

pub(in crate::commands::monitor) fn draw_worker_detail(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    areas: [Rect; 3],
    runtime_name: &str,
    worker_name: &str,
    worker: &Worker,
    view: RuntimeViewState,
) {
    let [summary_area, periods_area, cycles_area] = areas;
    if !summary_area.is_empty() {
        let summary = worker.summary();
        let state = worker.state().map_or_else(|| "Unknown".into(), |state| format!("{state:?}"));
        let lines = vec![
            Line::from(format!("Runtime: {runtime_name}")),
            Line::from(format!("Thread: {worker_name}")),
            Line::from(format!("State: {state}")),
            Line::from(format!(
                "Parks / Unparks: {} / {}",
                format_count(summary.parks),
                format_count(summary.unparks)
            )),
            Line::from(format!("Busy periods: {}", average_busy_period(&summary.busy_periods))),
            Line::from(format!(
                "Executor cycles: {} · tasks {}",
                average_cycle(&summary.cycles),
                average_cycle_tasks(&summary.cycles)
            )),
        ];
        frame.render_widget(
            Paragraph::new(aligned_details(lines)).block(table_ui::focused_block(format!(" Async Worker Detail · {worker_name} "), false)),
            summary_area,
        );
    }

    let periods = worker.busy_periods();
    let selected_period = if periods_area.is_empty() {
        let order = super::super::app::sorted_busy_period_indices(periods, view);
        order.get(view.busy_period_selected.min(order.len().saturating_sub(1))).copied()
    } else {
        draw_busy_periods(
            frame,
            mouse,
            periods_area,
            periods,
            view,
            view.detail_mode == RuntimeDetailMode::Worker,
        )
    };
    if !cycles_area.is_empty() {
        draw_executor_cycles(
            frame,
            mouse,
            cycles_area,
            selected_period.map(|index| (index, &periods[index])),
            view.cycle_selected,
            view.detail_mode == RuntimeDetailMode::WorkerCycles,
        );
    }
}

fn busy_period_duration(period: &BusyPeriod) -> String {
    if let Some(elapsed) = period.duration() {
        return format_duration(elapsed);
    }
    match (period.started_at(), period.finished_at()) {
        (Some(_), None) => "open".into(),
        (None, Some(_)) => "truncated".into(),
        (None, None) => "partial".into(),
        (Some(_), Some(_)) => "-".into(),
    }
}

fn draw_busy_periods(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    periods: &[BusyPeriod],
    view: RuntimeViewState,
    focused: bool,
) -> Option<usize> {
    if periods.is_empty() {
        super::super::grid::draw_message(
            frame,
            area,
            " Busy Periods ".into(),
            "No busy periods are retained for this worker.",
            focused,
        );
        return None;
    }
    let title = format!(
        " Busy Periods ({}) ",
        format_count(u64::try_from(periods.len()).unwrap_or(u64::MAX))
    );
    let order = super::super::app::sorted_busy_period_indices(periods, view);
    let selected = view.busy_period_selected.min(order.len().saturating_sub(1));
    let visible = usize::from(area.height.saturating_sub(3));
    let first = selected.saturating_sub(visible.saturating_sub(1));
    let rows = order.iter().copied().skip(first).take(visible).map(|period_index| {
        let period = &periods[period_index];
        let cycle_summary = period.summary();
        Row::new([
            (period_index + 1).to_string(),
            busy_period_duration(period),
            format_count(cycle_summary.cycles),
            optional_duration(cycle_summary.duration.mean),
            format_count(cycle_summary.new_tasks.total),
            format_count(cycle_summary.woken_tasks.total),
        ])
    });
    let widths = [
        Constraint::Length(6),
        Constraint::Length(11),
        Constraint::Length(9),
        Constraint::Length(11),
        Constraint::Length(8),
        Constraint::Min(8),
    ];
    let sorts = [
        BusyPeriodSort::Order,
        BusyPeriodSort::Duration,
        BusyPeriodSort::Cycles,
        BusyPeriodSort::AverageCycle,
        BusyPeriodSort::NewTasks,
        BusyPeriodSort::WokenTasks,
    ];
    let targets = sorts.map(ListTarget::RuntimeWorkerBusyPeriodHeader);
    table_ui::register_headers(mouse, area, &widths, &targets);
    let table = Table::new(rows, widths)
        .header(
            Row::new(table_ui::sort_headers(
                vec!["#", "Duration", "Cycles", "Avg cycle", "New", "Woken"],
                &sorts,
                view.busy_period_sort,
                view.busy_period_descending,
            ))
            .add_modifier(Modifier::BOLD),
        )
        .column_spacing(1)
        .row_highlight_style(table_ui::selection_style(focused))
        .block(table_ui::focused_block(title, focused));
    let mut state = TableState::default().with_selected(Some(selected.saturating_sub(first)));
    frame.render_stateful_widget(table, area, &mut state);
    mouse.register(
        area,
        1,
        first.saturating_add(state.offset()),
        order.len(),
        ListTarget::RuntimeWorkerBusyPeriods,
    );
    Some(order[selected])
}

fn draw_executor_cycles(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    selected_period: Option<(usize, &BusyPeriod)>,
    selected_index: usize,
    focused: bool,
) {
    let Some((period_index, period)) = selected_period else {
        super::super::grid::draw_message(frame, area, " Executor Cycles ".into(), "Select a busy period.", focused);
        return;
    };
    let cycles = period.cycles();
    if cycles.is_empty() {
        super::super::grid::draw_message(
            frame,
            area,
            " Executor Cycles ".into(),
            "No executor cycles were recorded in this busy period.",
            focused,
        );
        return;
    }
    let title = format!(
        " Executor Cycles · Period #{} ({}) ",
        period_index + 1,
        format_count(u64::try_from(cycles.len()).unwrap_or(u64::MAX))
    );
    let selected = selected_index.min(cycles.len().saturating_sub(1));
    let visible = usize::from(area.height.saturating_sub(3));
    let first = selected.saturating_sub(visible.saturating_sub(1));
    let rows = cycles.iter().enumerate().skip(first).take(visible).map(|(index, cycle)| {
        let total = cycle.new_tasks().saturating_add(cycle.woken_tasks());
        Row::new([
            (index + 1).to_string(),
            format_duration(cycle.duration()),
            format_count(cycle.new_tasks()),
            format_count(cycle.woken_tasks()),
            format_count(total),
        ])
    });
    let widths = [
        Constraint::Length(5),
        Constraint::Length(11),
        Constraint::Length(8),
        Constraint::Length(8),
        Constraint::Min(8),
    ];
    let table = Table::new(rows, widths)
        .header(Row::new(["#", "Duration", "New", "Woken", "Total"]).add_modifier(Modifier::BOLD))
        .column_spacing(1)
        .row_highlight_style(table_ui::selection_style(focused))
        .block(table_ui::focused_block(title, focused));
    let mut state = TableState::default().with_selected(Some(selected.saturating_sub(first)));
    frame.render_stateful_widget(table, area, &mut state);
    mouse.register(
        area,
        1,
        first.saturating_add(state.offset()),
        cycles.len(),
        ListTarget::RuntimeWorkerCycles,
    );
}
