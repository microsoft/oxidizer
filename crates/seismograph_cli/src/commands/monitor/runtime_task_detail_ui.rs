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
use super::task_events_ui::draw_stack_frames;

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
    // #[gamma::skip(literal.int_decrement,literal.int_increment, tag = "equivalent", reason = "The repeated Fill weight applies equally to both columns, so every uniform weight produces the same equal split")]
    let [details, stack] = ratatui::layout::Layout::horizontal([Constraint::Fill(1); 2]).areas(areas[0]);
    draw_details(frame, details, detail_lines(task, ancestors), title, focused, view.activity_scroll);
    draw_stack_frames(frame, stack, " Stack Trace ", &task.spawn_stack, view.activity_scroll);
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
    let first = selected.unwrap_or_default().saturating_sub(visible.saturating_sub(1));
    let visible_polls = polls.iter().skip(first).take(visible).collect::<Vec<_>>();
    let rows = visible_polls.iter().map(|(order, poll)| {
        Row::new([
            (*order + 1).to_string(),
            format_runtime_duration(poll.interval.end.saturating_sub(poll.interval.start)),
            duration(poll.scheduling_delay_nanos),
        ])
    });
    let widths = [
        Constraint::Length(7),
        Constraint::Length(10),
        // #[gamma::skip(literal.int_decrement, literal.int_increment, literal.int_to_one, literal.int_to_zero, reason = "The sole Min column always receives the table's remaining width; its lower bound does not change this layout.")]
        Constraint::Min(14),
    ];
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
    let row_x = area.x.saturating_add(1);
    let first_row_y = area.y.saturating_add(2);
    let row_width = area.width.saturating_sub(2);
    for (offset, (order, _)) in visible_polls.into_iter().enumerate() {
        // #[gamma::skip(expr.decrement, reason = "The offset is bounded by the u16 terminal height, so this overflow fallback is unreachable.")]
        let row_offset = u16::try_from(offset).unwrap_or(u16::MAX);
        mouse.register_item(
            Rect::new(row_x, first_row_y.saturating_add(row_offset), row_width, 1),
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
    let maximum_ancestor_count = ancestors.len();
    for _ in 0..=maximum_ancestor_count {
        let Some(id) = parent else {
            // #[gamma::skip(loop.break_to_continue, reason = "Parent remains None, so bounded remaining iterations cannot change the hierarchy.")]
            break;
        };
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Layout;

    use super::super::super::runtime::BlockingTaskSummary;
    use super::super::super::runtime_timeline::{ExecutionMetrics, Interval, PollExecution};
    use super::*;

    fn task(task_id: u64, runtime_id: u64, parent_id: Option<u64>, kind: RuntimeTaskKind) -> RuntimeTaskSummary {
        RuntimeTaskSummary {
            task_id,
            runtime_id,
            parent_id,
            kind,
            state: "Waiting".into(),
            ..RuntimeTaskSummary::default()
        }
    }

    fn area_lines(terminal: &Terminal<TestBackend>, area: Rect) -> Vec<String> {
        (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    }

    fn line_text(line: &Line<'_>) -> String {
        line.spans.iter().map(|span| span.content.as_ref()).collect()
    }

    #[test]
    fn detail_lines_report_blocking_lifecycle_timing_and_spawn_hierarchy() {
        let selected = RuntimeTaskSummary {
            spawned_at: Some("child.rs:3:7".into()),
            blocking: BlockingTaskSummary {
                started: true,
                queue_duration_nanos: Some(2_000_000),
                execution_duration_nanos: Some(4_000_000),
            },
            ..task(3, 7, Some(2), RuntimeTaskKind::Blocking)
        };
        let ancestors = [
            RuntimeTaskSummary {
                spawned_at: Some("wrong runtime".into()),
                ..task(2, 8, None, RuntimeTaskKind::Asynchronous)
            },
            RuntimeTaskSummary {
                spawn_stack: vec!["parent::spawn".into()],
                ..task(2, 7, Some(1), RuntimeTaskKind::Asynchronous)
            },
            RuntimeTaskSummary {
                type_descriptor_id: Some(9),
                ..task(1, 7, None, RuntimeTaskKind::Asynchronous)
            },
        ];

        let lines = detail_lines(&selected, &ancestors).iter().map(line_text).collect::<Vec<_>>();
        assert_eq!(
            lines,
            [
                "Spawn hierarchy",
                "  0  #1  descriptor #9; location not retained",
                "  1  #2  parent::spawn",
                "  2  #3  child.rs:3:7  [selected]",
                "Lifecycle",
                "Started: yes",
                "Timing",
                "Queue wait: 2.00ms",
                "Execution duration: 4.00ms",
            ]
        );
    }

    #[test]
    fn spawn_hierarchy_marks_missing_parents_and_cycles() {
        let selected = task(3, 7, Some(2), RuntimeTaskKind::Asynchronous);
        let unrelated = [
            task(9, 7, None, RuntimeTaskKind::Asynchronous),
            task(10, 7, None, RuntimeTaskKind::Asynchronous),
        ];
        assert_eq!(
            spawn_hierarchy(&selected, &unrelated),
            ["  0  #2  task not retained", "  1  #3  location not retained  [selected]"]
        );

        let ancestors = [
            task(2, 7, Some(1), RuntimeTaskKind::Asynchronous),
            task(1, 7, Some(2), RuntimeTaskKind::Asynchronous),
            task(9, 7, None, RuntimeTaskKind::Asynchronous),
            task(10, 7, None, RuntimeTaskKind::Asynchronous),
        ];
        assert_eq!(
            spawn_hierarchy(&selected, &ancestors),
            [
                "  0  #2  cycle detected",
                "  1  #1  location not retained",
                "  2  #2  location not retained",
                "  3  #3  location not retained  [selected]",
            ]
        );

        assert_eq!(
            spawn_hierarchy(&selected, &ancestors[..2]),
            [
                "  0  #2  cycle detected",
                "  1  #1  location not retained",
                "  2  #2  location not retained",
                "  3  #3  location not retained  [selected]",
            ]
        );
    }

    #[test]
    fn compact_draw_renders_empty_async_and_blocking_task_details() {
        let mut terminal = Terminal::new(TestBackend::new(72, 18)).unwrap();
        terminal
            .draw(|frame| {
                draw(frame, frame.area(), None, &[], RuntimeViewState::new());
            })
            .unwrap();
        insta::assert_snapshot!("runtime_task_empty", area_lines(&terminal, Rect::new(0, 0, 72, 18)).join("\n"));

        let asynchronous = RuntimeTaskSummary {
            spawned_at: Some("async.rs:10:2".into()),
            metrics: ExecutionMetrics {
                poll_samples: vec![1_000_000, 3_000_000],
                ready_samples: Arc::from([2_000_000, 4_000_000]),
                ..ExecutionMetrics::default()
            },
            ..task(11, 7, None, RuntimeTaskKind::Asynchronous)
        };
        let mut view = RuntimeViewState::new();
        view.detail_mode = RuntimeDetailMode::Task;
        terminal
            .draw(|frame| draw(frame, frame.area(), Some(&asynchronous), &[], view))
            .unwrap();
        insta::assert_snapshot!(
            "runtime_task_async_compact",
            area_lines(&terminal, Rect::new(0, 0, 72, 18)).join("\n")
        );
        assert_eq!(terminal.backend().buffer()[(0, 0)].style().fg, Some(ratatui::style::Color::Cyan));

        let blocking = RuntimeTaskSummary {
            spawned_at: Some("blocking.rs:5:4".into()),
            blocking: BlockingTaskSummary {
                started: false,
                queue_duration_nanos: None,
                execution_duration_nanos: Some(8_000_000),
            },
            ..task(12, 7, None, RuntimeTaskKind::Blocking)
        };
        terminal
            .draw(|frame| draw(frame, frame.area(), Some(&blocking), &[], view))
            .unwrap();
        insta::assert_snapshot!(
            "runtime_task_blocking_compact",
            area_lines(&terminal, Rect::new(0, 0, 72, 18)).join("\n")
        );
    }

    #[test]
    fn resizable_draw_keeps_non_async_panels_explicit() {
        let blocking = RuntimeTaskSummary {
            spawned_at: Some("blocking.rs:5:4".into()),
            ..task(12, 7, None, RuntimeTaskKind::Blocking)
        };
        let mut terminal = Terminal::new(TestBackend::new(160, 20)).unwrap();
        terminal
            .draw(|frame| {
                let areas = Layout::horizontal([Constraint::Percentage(25); 4]).areas(frame.area());
                draw_resizable(frame, &MouseRows::default(), areas, &blocking, &[], RuntimeViewState::new());
            })
            .unwrap();
        insta::assert_snapshot!(
            "runtime_task_blocking_resizable",
            area_lines(&terminal, Rect::new(0, 0, 160, 20)).join("\n")
        );
    }

    #[test]
    fn async_poll_table_and_spawn_stack_render_and_register_exact_rows() {
        let asynchronous = RuntimeTaskSummary {
            spawned_at: Some("async.rs:10:2".into()),
            spawn_stack: vec![
                "app::requests::handle (src/requests.rs:42:9)".into(),
                "app::server::dispatch (src/server.rs:117:5)".into(),
                "arty::runtime::spawn".into(),
            ],
            metrics: ExecutionMetrics {
                poll_executions: vec![
                    PollExecution {
                        interval: Interval { start: 10, end: 20 },
                        scheduling_delay_nanos: Some(4_000_000),
                        identity: None,
                    },
                    PollExecution {
                        interval: Interval { start: 20, end: 40 },
                        scheduling_delay_nanos: None,
                        identity: None,
                    },
                    PollExecution {
                        interval: Interval { start: 30, end: 35 },
                        scheduling_delay_nanos: Some(2_000_000),
                        identity: None,
                    },
                ],
                poll_samples: vec![10, 20, 5],
                ready_samples: Arc::from([4_000_000, 2_000_000]),
                ..ExecutionMetrics::default()
            },
            ..task(11, 7, None, RuntimeTaskKind::Asynchronous)
        };
        let mut view = RuntimeViewState::new();
        view.detail_mode = RuntimeDetailMode::Polls;
        view.poll_sort = TaskPollSort::Duration;
        view.poll_descending = true;
        view.selected_poll = Some((7, 11, 1));
        assert_eq!(
            sorted_polls(&asynchronous, view)
                .into_iter()
                .map(|(order, _)| order)
                .collect::<Vec<_>>(),
            [1, 0, 2]
        );

        let frame_area = Rect::new(0, 0, 160, 20);
        let mouse = MouseRows::default();
        mouse.begin(frame_area);
        let mut terminal = Terminal::new(TestBackend::new(160, 20)).unwrap();
        terminal
            .draw(|frame| {
                let areas = Layout::horizontal([Constraint::Percentage(25); 4]).areas(frame.area());
                draw_resizable(frame, &mouse, areas, &asynchronous, &[], view);
            })
            .unwrap();
        insta::assert_snapshot!(
            "runtime_task_async_resizable",
            area_lines(&terminal, Rect::new(0, 0, 160, 20)).join("\n")
        );
        let stack = area_lines(&terminal, Rect::new(20, 0, 20, 20)).join("\n");
        assert!(stack.contains("src/requests.rs:"));
        assert!(stack.contains("src/server.rs:"));
        assert_eq!(terminal.backend().buffer()[(40, 0)].style().fg, Some(ratatui::style::Color::Cyan));
        assert_eq!(
            terminal.backend().buffer()[(0, 0)].style().fg,
            Some(ratatui::style::Color::DarkGray)
        );
        assert_eq!(
            mouse.at(frame_area, 42, 1),
            Some((ListTarget::RuntimeTaskPollHeader(TaskPollSort::Order), 0))
        );
        assert_eq!(mouse.at(frame_area, 42, 2), Some((ListTarget::RuntimeTaskPolls(7, 11), 1)));
        assert_eq!(mouse.at(frame_area, 42, 5), None);
    }

    #[test]
    fn async_task_without_completed_polls_keeps_empty_poll_message() {
        let asynchronous = task(11, 7, None, RuntimeTaskKind::Asynchronous);
        let mut terminal = Terminal::new(TestBackend::new(160, 20)).unwrap();
        terminal
            .draw(|frame| {
                let areas = Layout::horizontal([Constraint::Percentage(25); 4]).areas(frame.area());
                draw_resizable(frame, &MouseRows::default(), areas, &asynchronous, &[], RuntimeViewState::new());
            })
            .unwrap();
        insta::assert_snapshot!(
            "runtime_task_async_without_polls",
            area_lines(&terminal, Rect::new(0, 0, 160, 20)).join("\n")
        );
    }

    #[test]
    fn poll_table_scrolls_selected_order_into_an_exact_visible_window() {
        let poll_executions = (0_u64..12)
            .map(|order| PollExecution {
                interval: Interval {
                    start: order * 20,
                    end: order * 20 + order + 1,
                },
                scheduling_delay_nanos: None,
                identity: None,
            })
            .collect();
        let asynchronous = RuntimeTaskSummary {
            metrics: ExecutionMetrics {
                poll_executions,
                ..ExecutionMetrics::default()
            },
            ..task(11, 7, None, RuntimeTaskKind::Asynchronous)
        };
        let mut view = RuntimeViewState::new();
        view.detail_mode = RuntimeDetailMode::Polls;
        view.selected_poll = Some((7, 11, 10));

        let frame_area = Rect::new(0, 0, 160, 10);
        let mouse = MouseRows::default();
        mouse.begin(frame_area);
        let mut terminal = Terminal::new(TestBackend::new(160, 10)).unwrap();
        terminal
            .draw(|frame| {
                let areas = Layout::horizontal([Constraint::Percentage(25); 4]).areas(frame.area());
                draw_resizable(frame, &mouse, areas, &asynchronous, &[], view);
            })
            .unwrap();
        assert_eq!(
            &area_lines(&terminal, Rect::new(40, 0, 40, 10))[..9],
            [
                "┌ Polls ───────────────────────────────┐",
                "│Order▲  Duration   Scheduling delay   │",
                "│5       5ns        -                  │",
                "│6       6ns        -                  │",
                "│7       7ns        -                  │",
                "│8       8ns        -                  │",
                "│9       9ns        -                  │",
                "│10      10ns       -                  │",
                "│11      11ns       -                  │",
            ]
        );
        let selected = table_ui::selection_style(true);
        assert_eq!(terminal.backend().buffer()[(42, 8)].style().bg, selected.bg);
        assert_ne!(terminal.backend().buffer()[(42, 2)].style().bg, selected.bg);
        assert_eq!(mouse.at(frame_area, 40, 2), None);
        assert_eq!(mouse.at(frame_area, 41, 2), Some((ListTarget::RuntimeTaskPolls(7, 11), 4)));
        assert_eq!(mouse.at(frame_area, 78, 8), Some((ListTarget::RuntimeTaskPolls(7, 11), 10)));
        assert_eq!(mouse.at(frame_area, 79, 8), None);
        assert_eq!(mouse.at(frame_area, 41, 9), None);

        view.selected_poll = None;
        mouse.begin(frame_area);
        terminal
            .draw(|frame| {
                let areas = Layout::horizontal([Constraint::Percentage(25); 4]).areas(frame.area());
                draw_resizable(frame, &mouse, areas, &asynchronous, &[], view);
            })
            .unwrap();
        assert_eq!(
            area_lines(&terminal, Rect::new(40, 0, 40, 10))[2],
            "│1       1ns        -                  │"
        );
    }

    #[test]
    fn spawn_location_uses_the_first_retained_stack_frame() {
        let selected = RuntimeTaskSummary {
            spawn_stack: vec!["first frame".into(), "last frame".into()],
            ..task(3, 7, None, RuntimeTaskKind::Asynchronous)
        };
        assert_eq!(spawn_location(&selected), "first frame");
        assert_eq!(duration(None), "-");
    }

    #[test]
    fn overflowing_spawn_stack_shows_wrapped_line_indicator() {
        let asynchronous = RuntimeTaskSummary {
            spawned_at: Some("async.rs:10:2".into()),
            spawn_stack: (0..12)
                .map(|index| format!("app::worker::long_frame_name_{index} (src/worker.rs:{index}:1)"))
                .collect(),
            ..task(11, 7, None, RuntimeTaskKind::Asynchronous)
        };
        let mut view = RuntimeViewState::new();
        view.activity_scroll = 2;
        let mut terminal = Terminal::new(TestBackend::new(160, 10)).unwrap();
        terminal
            .draw(|frame| {
                let areas = Layout::horizontal([Constraint::Percentage(25); 4]).areas(frame.area());
                draw_resizable(frame, &MouseRows::default(), areas, &asynchronous, &[], view);
            })
            .unwrap();
        let stack_bottom = area_lines(&terminal, Rect::new(20, 9, 20, 1)).join("\n");
        assert!(stack_bottom.contains("line 3/"), "{stack_bottom}");
    }
}
