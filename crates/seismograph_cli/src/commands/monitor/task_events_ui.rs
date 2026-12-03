// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Selected task event stack presentation.

use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};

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

    let inner = Block::default().borders(Borders::ALL).inner(area);
    let maximum = lines.len().saturating_sub(usize::from(inner.height));
    let horizontal_maximum = lines
        .iter()
        .map(Line::width)
        .max()
        .unwrap_or(0)
        .saturating_sub(usize::from(inner.width));
    let horizontal = view
        .stack_horizontal_scroll
        .min(u16::try_from(horizontal_maximum).unwrap_or(u16::MAX));
    frame.render_widget(
        Paragraph::new(
            lines
                .into_iter()
                .skip(view.stack_scroll.min(maximum))
                .take(usize::from(inner.height))
                .collect::<Vec<_>>(),
        )
        .scroll((0, horizontal))
        .block(table_ui::focused_block(" Event stack ", false)),
        area,
    );
    maximum
}
