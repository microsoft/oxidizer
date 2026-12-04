// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Accumulated task-type statistics and the tasks in the selected type.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Bar, BarChart, BarGroup, Paragraph, Wrap};

use super::super::app::GroupHistogram;
use super::super::formatting::{format_count, format_histogram_durations, format_runtime_duration};
use super::super::runtime::{AsynchronousTaskGroupSummary, BlockingTaskGroupSummary};
use super::super::runtime_timeline::{median_nanos, populated_histogram};
use super::super::table_ui;
use super::draw_empty_panel_with_message;

fn duration(value: Option<u64>) -> String {
    value.map_or_else(|| "-".into(), format_runtime_duration)
}

pub(in crate::commands::monitor) fn draw_async_statistics(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    group: Option<&AsynchronousTaskGroupSummary>,
    focused: bool,
    scroll: usize,
) {
    let Some(group) = group else {
        draw_empty_panel_with_message(frame, area, " Async Task Type ", Some("Task type data is unavailable."));
        return;
    };
    let lines = vec![
        statistics_heading("Identity"),
        Line::from(format!(
            "Spawned at: {}",
            task_type_location(group.spawned_at.as_deref(), group.type_descriptor_id)
        )),
        statistics_heading("Outcomes"),
        Line::from(format!("Succeeded: {}", format_count(group.outcomes.completed))),
        Line::from(format!("Canceled: {}", format_count(group.outcomes.canceled))),
        Line::from(format!("Panicked: {}", format_count(group.outcomes.panicked))),
    ];
    let chart = draw_summary(frame, area, lines, " Task Type Details ".into(), focused, scroll);
    draw_histogram_pair(
        frame,
        chart,
        ("Poll duration", &group.poll_samples),
        ("Scheduling delay", &group.ready_samples),
    );
}

pub(in crate::commands::monitor) fn draw_blocking_statistics(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    group: Option<&BlockingTaskGroupSummary>,
    histogram_kind: GroupHistogram,
    focused: bool,
    scroll: usize,
) {
    let Some(group) = group else {
        draw_empty_panel_with_message(frame, area, " Blocking Task Type ", Some("Task type data is unavailable."));
        return;
    };
    let (label, samples) = match histogram_kind {
        GroupHistogram::Primary => ("Execution duration", group.execution_samples.as_slice()),
        GroupHistogram::Secondary => ("Queue wait", group.queue_samples.as_slice()),
    };
    let mut lines = vec![
        statistics_heading("Identity"),
        Line::from(format!(
            "Spawned at: {}",
            task_type_location(group.spawned_at.as_deref(), group.type_descriptor_id)
        )),
        statistics_heading("Outcomes"),
        Line::from(format!("Succeeded: {}", format_count(group.outcomes.completed))),
        Line::from(format!("Canceled: {}", format_count(group.outcomes.canceled))),
        Line::from(format!("Panicked: {}", format_count(group.outcomes.panicked))),
        statistics_heading("Execution"),
        Line::from(format!("Workers: {}", format_count(group.outcomes.workers))),
        Line::from(format!("Runs: {}", format_count(group.executions))),
    ];
    lines.extend(sample_details("Execution", &group.execution_samples));
    lines.extend(sample_details("Queue wait", &group.queue_samples));
    let chart = draw_summary(frame, area, lines, " Task Type Details ".into(), focused, scroll);
    draw_histogram(frame, chart, label, samples);
}

fn task_type_location(location: Option<&str>, descriptor: Option<u64>) -> String {
    location.map_or_else(
        || descriptor.map_or_else(|| "not retained".into(), |descriptor| format!("descriptor #{descriptor}")),
        str::to_owned,
    )
}

pub(super) fn statistics_heading(label: impl Into<String>) -> Line<'static> {
    Line::from(ratatui::text::Span::styled(
        label.into(),
        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
    ))
}

pub(super) fn sample_details(label: &str, samples: &[u64]) -> Vec<Line<'static>> {
    vec![
        Line::from(format!(
            "{label} samples: {}",
            format_count(u64::try_from(samples.len()).unwrap_or(u64::MAX))
        )),
        Line::from(format!("{label} total: {}", duration(sample_total(samples)))),
        Line::from(format!("{label} median: {}", duration(sample_median(samples)))),
    ]
}

fn sample_total(samples: &[u64]) -> Option<u64> {
    (!samples.is_empty()).then(|| samples.iter().copied().fold(0_u64, u64::saturating_add))
}

fn sample_median(samples: &[u64]) -> Option<u64> {
    median_nanos(&mut samples.to_vec())
}

pub(super) fn aligned_details(lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    let caption_width = lines
        .iter()
        .filter_map(|line| {
            let text = line.to_string();
            (!line.spans.iter().any(|span| span.style.add_modifier.contains(Modifier::BOLD))
                && !text.chars().next().is_some_and(char::is_whitespace))
            .then(|| text.find(':'))
            .flatten()
        })
        .max()
        .unwrap_or(0);
    lines
        .into_iter()
        .map(|line| {
            let text = line.to_string();
            if line.spans.iter().any(|span| span.style.add_modifier.contains(Modifier::BOLD))
                || text.chars().next().is_some_and(char::is_whitespace)
            {
                return line;
            }
            match text.split_once(':') {
                Some((caption, value)) => Line::from(format!("{caption:caption_width$}:{value}")),
                None => line,
            }
        })
        .collect()
}

pub(super) fn draw_summary(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    lines: Vec<Line<'static>>,
    title: String,
    focused: bool,
    scroll: usize,
) -> Rect {
    draw_detail_lines(frame, area, lines, title, focused, scroll, (area.height / 3).min(5))
}

pub(super) fn draw_details(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    lines: Vec<Line<'static>>,
    title: String,
    focused: bool,
    scroll: usize,
) {
    draw_detail_lines(frame, area, lines, title, focused, scroll, 0);
}

fn draw_detail_lines(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    lines: Vec<Line<'static>>,
    title: String,
    focused: bool,
    scroll: usize,
    chart_height: u16,
) -> Rect {
    let paragraph = Paragraph::new(aligned_details(lines)).wrap(Wrap { trim: false });
    let line_count = paragraph.line_count(area.width.saturating_sub(2));
    let height = u16::try_from(line_count).unwrap_or(u16::MAX).saturating_add(2);
    let summary_height = if chart_height == 0 {
        area.height
    } else {
        height.min(area.height.saturating_sub(chart_height))
    };
    let [summary, chart] = Layout::vertical([Constraint::Length(summary_height), Constraint::Min(0)]).areas(area);
    let visible = usize::from(summary.height.saturating_sub(2));
    let scroll = scroll.min(line_count.saturating_sub(visible));
    let mut block = table_ui::focused_block(title, focused);
    if line_count > visible {
        block = block.title_bottom(format!(" line {}/{} ", scroll + 1, line_count));
    }
    frame.render_widget(
        paragraph.scroll((u16::try_from(scroll).unwrap_or(u16::MAX), 0)).block(block),
        summary,
    );
    chart
}

pub(super) fn draw_histogram_pair(frame: &mut ratatui::Frame<'_>, area: Rect, left: (&str, &[u64]), right: (&str, &[u64])) {
    let [left_area, right_area] = Layout::horizontal([Constraint::Ratio(1, 2), Constraint::Ratio(1, 2)]).areas(area);
    draw_histogram(frame, left_area, left.0, left.1);
    draw_histogram(frame, right_area, right.0, right.1);
}

pub(super) fn draw_histogram(frame: &mut ratatui::Frame<'_>, area: Rect, label: &str, samples: &[u64]) {
    if area.is_empty() {
        return;
    }
    let mean = (!samples.is_empty()).then(|| {
        let total = samples.iter().fold(0_u128, |total, sample| total + u128::from(*sample));
        u64::try_from(total / u128::try_from(samples.len()).expect("nonempty sample count fits in u128")).unwrap_or(u64::MAX)
    });
    let count = format_count(u64::try_from(samples.len()).unwrap_or(u64::MAX));
    let minimum = duration(samples.iter().copied().min());
    let mean = duration(mean);
    let maximum = duration(samples.iter().copied().max());
    let full_metadata = format!(" n={count} · min {minimum} · mean {mean} · max {maximum} ");
    let compact_metadata = format!(" n{count} {minimum}/{mean}/{maximum} ");
    let metadata = if u16::try_from(full_metadata.chars().count()).unwrap_or(u16::MAX) <= area.width.saturating_sub(2) {
        full_metadata
    } else {
        compact_metadata
    };
    if samples.is_empty() {
        frame.render_widget(
            Paragraph::new("No completed duration samples.")
                .style(Style::default().fg(Color::DarkGray))
                .block(table_ui::focused_block(format!(" {label} "), false).title_bottom(metadata)),
            area,
        );
        return;
    }
    let count = usize::from(area.width.saturating_sub(2) / 9).clamp(1, 12);
    let bins = populated_histogram(samples, count);
    let labels = format_histogram_durations(&bins.iter().map(|bin| bin.lower).collect::<Vec<_>>());
    let bar_width = labels
        .iter()
        .map(|label| label.chars().count())
        .max()
        .and_then(|width| u16::try_from(width).ok())
        .unwrap_or(5)
        .max(5);
    let bars = bins
        .iter()
        .zip(labels)
        .map(|(bin, label)| {
            Bar::default()
                .value(bin.count)
                .label(Line::from(label))
                .style(Style::default().fg(Color::Cyan))
        })
        .collect::<Vec<_>>();
    frame.render_widget(
        BarChart::default()
            .block(table_ui::focused_block(format!(" {label} "), false).title_bottom(metadata))
            .data(BarGroup::default().bars(&bars))
            .bar_width(bar_width)
            .bar_gap(1)
            .max(bins.iter().map(|bin| bin.count).max().unwrap_or(1)),
        area,
    );
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;

    #[test]
    fn runtime_details_replace_group_table_totals_with_completed_samples() {
        let group = AsynchronousTaskGroupSummary {
            spawned_at: Some("src/tasks.rs:42:5".into()),
            type_descriptor_id: Some(8),
            outcomes: super::super::super::runtime::TaskOutcomeSummary {
                tasks: 10,
                completed: 7,
                canceled: 2,
                panicked: 1,
                workers: 3,
                ..Default::default()
            },
            polls: 9,
            poll_samples: vec![8, 1, 4],
            ready_samples: vec![0],
            ..Default::default()
        };
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| draw_async_statistics(frame, frame.area(), Some(&group), true, 0))
            .unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ").replace(" : ", ": ");
        for detail in [
            "Identity",
            "Spawned at: src/tasks.rs:42:5",
            "Outcomes",
            "Succeeded: 7",
            "Canceled: 2",
            "Panicked: 1",
            "Poll duration",
            "n=3 · min 1ns · mean 4ns · max 8ns",
            "Scheduling delay",
            "n=1 · min 0ns · mean 0ns · max 0ns",
        ] {
            assert!(text.contains(detail), "{detail}: {text}");
        }
        for duplicate in [
            "Execution",
            "Workers:",
            "Count:",
            "Total:",
            "Median:",
            "spawned ·",
            "live ·",
            "workers ·",
            "avg",
            "Poll:",
        ] {
            assert!(!text.contains(duplicate), "{duplicate}");
        }
    }

    #[test]
    fn runtime_details_wrap_locations_and_scroll_to_missing_samples() {
        let group = BlockingTaskGroupSummary {
            spawned_at: Some("src/a/long/spawn/location/that/needs/several/lines/tasks.rs:42:5".into()),
            execution_samples: vec![0],
            ..Default::default()
        };
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        terminal
            .draw(|frame| draw_blocking_statistics(frame, frame.area(), Some(&group), GroupHistogram::Primary, true, 0))
            .unwrap();
        let initial = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        let normalized = initial
            .chars()
            .filter(|character| character.is_ascii() && !character.is_ascii_whitespace())
            .collect::<String>();
        assert!(
            normalized.contains("Spawnedat:src/a/long/spawn/location/that/needs/several/lines/tasks.rs:42:5"),
            "{initial}"
        );
        assert!(!initial.contains("Queue wait median:"));
        terminal
            .draw(|frame| {
                draw_blocking_statistics(frame, frame.area(), Some(&group), GroupHistogram::Primary, true, usize::MAX);
            })
            .unwrap();
        let scrolled = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        let scrolled = scrolled.split_whitespace().collect::<Vec<_>>().join(" ").replace(" : ", ": ");
        assert!(scrolled.contains("Execution total: 0ns"));
        assert!(scrolled.contains("Queue wait samples: 0"));
        assert!(scrolled.contains("Queue wait total: -"));
        assert!(scrolled.contains("Queue wait median: -"));
    }

    #[test]
    fn runtime_detail_captions_share_a_colon_column() {
        let mut terminal = Terminal::new(TestBackend::new(50, 10)).unwrap();
        terminal
            .draw(|frame| {
                draw_summary(
                    frame,
                    frame.area(),
                    vec![Line::from("A: first"), Line::from("Long caption: second")],
                    " Details ".into(),
                    true,
                    0,
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let first = (0..50).find(|&x| buffer[(x, 1)].symbol() == ":").unwrap();
        let second = (0..50).find(|&x| buffer[(x, 2)].symbol() == ":").unwrap();
        assert_eq!(first, second);
        assert_eq!(buffer[(first + 2, 1)].symbol(), "f");
        assert_eq!(buffer[(second + 2, 2)].symbol(), "s");
    }

    #[test]
    fn task_type_location_uses_descriptor_only_as_a_fallback() {
        assert_eq!(task_type_location(Some("src/task.rs:1:2"), Some(8)), "src/task.rs:1:2");
        assert_eq!(task_type_location(None, Some(8)), "descriptor #8");
        assert_eq!(task_type_location(None, None), "not retained");
    }
}
