// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Accumulated task-type statistics and the tasks in the selected type.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Bar, BarChart, BarGroup, Paragraph, Wrap};

use super::super::app::GroupHistogram;
use super::super::formatting::{format_count, format_histogram_durations, format_location, format_runtime_duration};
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
        statistics_heading("Location"),
        Line::from(format!("  {}", format_location(group.location.as_deref()))),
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
        ("Poll delay", &group.ready_samples),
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
        GroupHistogram::Secondary => ("Queue time", group.queue_samples.as_slice()),
    };
    let mut lines = vec![
        statistics_heading("Location"),
        Line::from(format!("  {}", format_location(group.location.as_deref()))),
        statistics_heading("Outcomes"),
        Line::from(format!("Succeeded: {}", format_count(group.outcomes.completed))),
        Line::from(format!("Canceled: {}", format_count(group.outcomes.canceled))),
        Line::from(format!("Panicked: {}", format_count(group.outcomes.panicked))),
        statistics_heading("Execution"),
        Line::from(format!("Workers: {}", format_count(group.outcomes.workers))),
        Line::from(format!("Runs: {}", format_count(group.executions))),
    ];
    lines.extend(sample_details("Execution", &group.execution_samples));
    lines.extend(sample_details("Queue time", &group.queue_samples));
    let chart = draw_summary(frame, area, lines, " Task Type Details ".into(), focused, scroll);
    draw_histogram(frame, chart, label, samples);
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
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Without a caption, no row uses the fallback width to align text.")]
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
    let mut block = table_ui::focused_block(title, focused);
    let line_count = paragraph.line_count(block.inner(area).width);
    // #[gamma::skip(expr.decrement, tag = "equivalent", reason = "On overflow, adding both borders saturates either fallback to the same height.")]
    let height = u16::try_from(line_count).unwrap_or(u16::MAX).saturating_add(2);
    let summary_height = if chart_height == 0 {
        area.height
    } else {
        height.min(area.height.saturating_sub(chart_height))
    };
    let [summary, chart] = Layout::vertical([Constraint::Length(summary_height), Constraint::Min(0)]).areas(area);
    let visible = usize::from(block.inner(summary).height);
    let scroll = scroll.min(line_count.saturating_sub(visible));
    if line_count > visible {
        block = block.title_bottom(format!(" line {}/{} ", scroll + 1, line_count));
    }
    // #[gamma::skip(expr.decrement, literal.int_increment, tag = "equivalent", reason = "Navigation bounds vertical scroll to u16, and Ratatui ignores horizontal scroll for wrapped paragraphs.")]
    frame.render_widget(
        paragraph.scroll((u16::try_from(scroll).unwrap_or(u16::MAX), 0)).block(block),
        summary,
    );
    chart
}

pub(super) fn draw_histogram_pair(frame: &mut ratatui::Frame<'_>, area: Rect, left: (&str, &[u64]), right: (&str, &[u64])) {
    // #[gamma::skip(literal.int_decrement, literal.int_increment, tag = "equivalent", reason = "Both columns always have the same weight. Ratatui divides the space equally even when both weights are zero.")]
    let [left_area, right_area] = Layout::horizontal([Constraint::Fill(1); 2]).areas(area);
    draw_histogram(frame, left_area, left.0, left.1);
    draw_histogram(frame, right_area, right.0, right.1);
}

pub(super) fn draw_histogram(frame: &mut ratatui::Frame<'_>, area: Rect, label: &str, samples: &[u64]) {
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "Rendering a chart into an empty rectangle changes no cells; skipping the guard only costs work.")]
    if area.is_empty() {
        return;
    }
    let inner_width = area.width.saturating_sub(2);
    let mean = (!samples.is_empty()).then(|| {
        let total = samples.iter().fold(0_u128, |total, sample| total + u128::from(*sample));
        u64::try_from(total / u128::try_from(samples.len()).expect("usize fits in u128"))
            .expect("the mean cannot exceed the largest u64 sample")
    });
    let count = format_count(u64::try_from(samples.len()).expect("usize fits in u64 on supported targets"));
    let minimum = duration(samples.iter().copied().min());
    let mean = duration(mean);
    let maximum = duration(samples.iter().copied().max());
    let full_metadata = format!(" n={count} · min {minimum} · mean {mean} · max {maximum} ");
    let compact_metadata = format!(" n{count} {minimum}/{mean}/{maximum} ");
    let metadata = if full_metadata.chars().count() <= usize::from(inner_width) {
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
    let count = usize::from(inner_width / 9).max(1);
    let bins = populated_histogram(samples, count);
    let labels = format_histogram_durations(&bins.iter().map(|bin| bin.lower).collect::<Vec<_>>());
    let bar_width = labels
        .iter()
        .map(|label| label.chars().count())
        .max()
        .and_then(|width| u16::try_from(width).ok())
        .expect("a nonempty histogram has duration labels that fit in u16")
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
            .max(
                bins.iter()
                    .map(|bin| bin.count)
                    .max()
                    .expect("nonempty samples produce a populated bin"),
            ),
        area,
    );
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::text::Span;

    use super::super::super::test_ui::buffer_text;
    use super::*;

    #[test]
    fn missing_task_type_details_identify_each_worker_kind() {
        let mut terminal = Terminal::new(TestBackend::new(88, 5)).unwrap();
        terminal
            .draw(|frame| {
                let [left, right] = Layout::horizontal([Constraint::Fill(1); 2]).areas(frame.area());
                draw_async_statistics(frame, left, None, false, 0);
                draw_blocking_statistics(frame, right, None, GroupHistogram::Primary, false, 0);
            })
            .unwrap();
        insta::assert_snapshot!("runtime_group_details_unavailable", buffer_text(&terminal));
    }

    #[test]
    fn detail_alignment_preserves_headings_and_indented_locations() {
        let heading = Line::from(vec![
            Span::styled("Asynchronous task type: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw("example"),
        ]);
        let location = Line::from("  src/very_long_module.rs:25:1");
        let aligned = aligned_details(vec![
            heading.clone(),
            location.clone(),
            Line::from("Runs: 7"),
            Line::from("Completed: 5"),
        ]);

        assert_eq!(aligned, [heading, location, Line::from("Runs     : 7"), Line::from("Completed: 5")]);
    }

    #[test]
    fn details_use_requested_scroll_and_focus_without_reserving_chart_space() {
        let mut terminal = Terminal::new(TestBackend::new(32, 5)).unwrap();
        terminal
            .draw(|frame| {
                draw_details(
                    frame,
                    frame.area(),
                    (1..=6).map(|row| Line::from(format!("Row {row}: {row}"))).collect(),
                    " Details ".into(),
                    true,
                    2,
                );
            })
            .unwrap();
        insta::assert_snapshot!("runtime_details_focused_and_scrolled", buffer_text(&terminal));
        let focused_border = terminal.backend().buffer()[(0, 0)].fg;

        terminal
            .draw(|frame| {
                draw_details(frame, frame.area(), vec![Line::from("Row 1: 1")], " Details ".into(), false, 0);
            })
            .unwrap();
        assert_ne!(focused_border, terminal.backend().buffer()[(0, 0)].fg);
    }

    #[test]
    fn histogram_adapts_bins_and_metadata_to_terminal_width() {
        let samples: Vec<_> = (1..=48).map(|sample| sample * 1_003).collect();
        for (width, name) in [(10, "runtime_histogram_one_bin"), (160, "runtime_histogram_capped_bins")] {
            let mut terminal = Terminal::new(TestBackend::new(width, 7)).unwrap();
            terminal
                .draw(|frame| draw_histogram(frame, frame.area(), "Time", &samples))
                .unwrap();
            insta::assert_snapshot!(name, buffer_text(&terminal));
            assert_eq!(terminal.backend().buffer()[(0, 0)].fg, Color::DarkGray);
        }
    }

    #[test]
    fn histogram_bin_count_reserves_both_borders() {
        let samples: Vec<_> = (1..=48).map(|sample| sample * 1_003).collect();
        for (width, name) in [(19, "runtime_histogram_before_second_bin"), (20, "runtime_histogram_second_bin")] {
            let mut terminal = Terminal::new(TestBackend::new(width, 7)).unwrap();
            terminal
                .draw(|frame| draw_histogram(frame, frame.area(), "Time", &samples))
                .unwrap();
            insta::assert_snapshot!(name, buffer_text(&terminal));
        }
    }

    #[test]
    fn long_summary_reserves_room_for_two_histograms() {
        let mut terminal = Terminal::new(TestBackend::new(54, 18)).unwrap();
        terminal
            .draw(|frame| {
                let area = draw_summary(
                    frame,
                    frame.area(),
                    (1..=16).map(|row| Line::from(format!("Worker {row}: ready"))).collect(),
                    " Workers ".into(),
                    false,
                    0,
                );
                draw_histogram_pair(frame, area, ("Run", &[1, 2, 12, 12]), ("Wait", &[20, 21, 21, 30]));
            })
            .unwrap();
        insta::assert_snapshot!("runtime_summary_with_histogram_pair", buffer_text(&terminal));
    }

    #[test]
    fn histogram_metadata_uses_the_compact_form_until_the_full_form_fits() {
        let full = " n=0 · min - · mean - · max - ";
        let width = u16::try_from(full.chars().count()).unwrap();
        for (width, expected) in [(width + 1, " n0 -/-/- "), (width + 2, full)] {
            let mut terminal = Terminal::new(TestBackend::new(width, 5)).unwrap();
            terminal.draw(|frame| draw_histogram(frame, frame.area(), "Time", &[])).unwrap();
            assert!(buffer_text(&terminal).contains(expected));
            assert_eq!(terminal.backend().buffer()[(0, 0)].fg, Color::DarkGray);
        }
    }

    #[test]
    fn histogram_columns_fit_the_longest_duration_label() {
        let samples = [1, 18_017_000_000_000, 30_817_000_000_010];
        let mut terminal = Terminal::new(TestBackend::new(100, 8)).unwrap();
        terminal
            .draw(|frame| draw_histogram(frame, frame.area(), "Time", &samples))
            .unwrap();
        insta::assert_snapshot!("runtime_histogram_unequal_label_widths", buffer_text(&terminal));
    }

    #[test]
    fn async_group_details_render_completed_samples_and_location_fallbacks() {
        let mut group = AsynchronousTaskGroupSummary {
            location: Some("src/tasks.rs:42:5".into()),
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
        insta::assert_snapshot!("async_group_completed_samples", buffer_text(&terminal));

        group.location = None;
        terminal
            .draw(|frame| draw_async_statistics(frame, frame.area(), Some(&group), true, 0))
            .unwrap();
        insta::assert_snapshot!("async_group_location_not_retained", buffer_text(&terminal));

        group.location = Some("src/a/long/spawn/location/that/needs/several/lines/tasks.rs:42:5".into());
        let mut compact = Terminal::new(TestBackend::new(40, 12)).unwrap();
        compact
            .draw(|frame| draw_async_statistics(frame, frame.area(), Some(&group), true, 0))
            .unwrap();
        let unscrolled = buffer_text(&compact);
        compact
            .draw(|frame| draw_async_statistics(frame, frame.area(), Some(&group), true, usize::MAX))
            .unwrap();
        let scrolled = buffer_text(&compact);
        assert_ne!(unscrolled, scrolled);
        assert!(unscrolled.contains(" line 1/"));
        assert!(!scrolled.contains(" line 1/"));
        assert!(scrolled.contains("Panicked"));
    }

    #[test]
    fn runtime_details_wrap_locations_and_scroll_to_missing_samples() {
        let mut group = BlockingTaskGroupSummary {
            location: Some("src/a/long/spawn/location/that/needs/several/lines/tasks.rs:42:5".into()),
            execution_samples: vec![0],
            ..Default::default()
        };
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        for (scroll, name) in [(0, "blocking_group_wrapped_location"), (usize::MAX, "blocking_group_scrolled")] {
            terminal
                .draw(|frame| draw_blocking_statistics(frame, frame.area(), Some(&group), GroupHistogram::Primary, true, scroll))
                .unwrap();
            insta::assert_snapshot!(name, buffer_text(&terminal));
        }

        group.queue_samples = vec![5];
        let mut wide = Terminal::new(TestBackend::new(100, 16)).unwrap();
        wide.draw(|frame| draw_blocking_statistics(frame, frame.area(), Some(&group), GroupHistogram::Secondary, true, 0))
            .unwrap();
        insta::assert_snapshot!("blocking_group_queue_histogram", buffer_text(&wide));
    }
}
