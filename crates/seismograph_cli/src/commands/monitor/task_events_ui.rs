// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Selected task event stack presentation.

use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

use super::super::app::TaskEventsViewState;
use super::super::data::AllocationStackFilter;
use super::super::table_ui;
use super::super::task_events::TaskEvent;
use super::draw_empty_panel_with_message;

/// Draws the stack and returns the largest vertical offset for the visible area.
pub(in crate::commands::monitor) fn draw_event_stack(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    occurrence: Option<&TaskEvent>,
    view: TaskEventsViewState,
) -> usize {
    if area.is_empty() {
        return 0;
    }
    let Some(event) = occurrence else {
        draw_empty_panel_with_message(frame, area, " Event stack ", Some("Select a poll operation."));
        return 0;
    };
    let mode = match view.stack_filter {
        AllocationStackFilter::All => "Complete captured stack",
        AllocationStackFilter::Application if event.relative_stack_known => "Task-relative application stack",
        AllocationStackFilter::Application => "Application stack; task boundary unknown (untrimmed)",
    };
    let frames = event.stack(view.stack_filter);
    let mut lines = vec![
        Line::from(format!("{:?} | {}", event.kind, event.detail)),
        Line::from(format!(
            "Location: {}",
            super::super::formatting::format_location(event.location.as_deref())
        )),
        Line::from(event.identity_note),
        Line::from(mode),
    ];
    if frames.is_empty() {
        lines.push(Line::from("Backtrace unavailable for this event."));
    } else {
        lines.extend(
            frames
                .iter()
                .enumerate()
                .map(|(index, frame)| Line::from(format!("{index:>3}  {frame}"))),
        );
    }
    draw_stack_lines(frame, area, " Event stack ", lines, view.stack_scroll, view.stack_horizontal_scroll)
}

pub(in crate::commands::monitor) fn draw_stack_frames(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    title: &'static str,
    frames: &[String],
    vertical_scroll: usize,
) -> usize {
    let lines = if frames.is_empty() {
        vec![Line::from("Backtrace unavailable for this task.")]
    } else {
        frames
            .iter()
            .enumerate()
            .map(|(index, frame)| Line::from(format!("{index:>3}  {frame}")))
            .collect()
    };
    let mut block = table_ui::focused_block(title, false);
    let inner = block.inner(area);
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let line_count = paragraph.line_count(inner.width);
    let visible = usize::from(inner.height);
    let maximum = line_count.saturating_sub(visible);
    let scroll = vertical_scroll.min(maximum);
    if line_count > visible {
        block = block.title_bottom(format!(" line {}/{} ", scroll + 1, line_count));
    }
    frame.render_widget(paragraph.scroll((u16::try_from(scroll).unwrap_or(u16::MAX), 0)).block(block), area);
    maximum
}

fn draw_stack_lines(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    title: &'static str,
    lines: Vec<Line<'static>>,
    vertical_scroll: usize,
    horizontal_scroll: u16,
) -> usize {
    let inner = Block::default().borders(Borders::ALL).inner(area);
    let maximum = lines.len().saturating_sub(usize::from(inner.height));
    let horizontal_maximum = lines
        .iter()
        .map(Line::width)
        .max()
        .unwrap_or(0)
        .saturating_sub(usize::from(inner.width));
    let horizontal = horizontal_scroll.min(u16::try_from(horizontal_maximum).unwrap_or(u16::MAX));
    frame.render_widget(
        Paragraph::new(
            lines
                .into_iter()
                .skip(vertical_scroll.min(maximum))
                .take(usize::from(inner.height))
                .collect::<Vec<_>>(),
        )
        .scroll((0, horizontal))
        .block(table_ui::focused_block(title, false)),
        area,
    );
    maximum
}
