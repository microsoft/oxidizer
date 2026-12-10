// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Modal dialog rendering for capture progress, recording configuration, and search.

use std::time::Duration;

use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Gauge, List, ListItem, ListState, Paragraph, Wrap};

use super::super::app::{App, CaptureStep, RecordingConfigurationPopup, TaskSearchPopup};
use super::super::table_ui::{self, centered_rect};

impl App {
    pub(super) fn draw_capture_popup(frame: &mut ratatui::Frame<'_>, elapsed: Duration, active_step: CaptureStep) {
        const SPINNER: [&str; 4] = ["|", "/", "-", "\\"];
        let popup_area = centered_rect(frame.area(), 60, 9);
        let frame_index = usize::try_from(elapsed.as_millis() / 150).unwrap_or(usize::MAX) % SPINNER.len();
        frame.render_widget(Clear, popup_area);
        let block = Block::default()
            .title(format!(" Snapshot · {:.1}s · F1 help ", elapsed.as_secs_f64()))
            .borders(Borders::ALL);
        let inner = block.inner(popup_area);
        frame.render_widget(block, popup_area);
        let [steps_area, progress_area] = Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).areas(inner);
        let steps = CaptureStep::ALL.into_iter().map(|step| {
            let (marker, style) = if step.index() < active_step.index() {
                ("✓", Style::default().fg(Color::Green))
            } else if step == active_step {
                (SPINNER[frame_index], Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))
            } else {
                ("·", Style::default().fg(Color::DarkGray))
            };
            Line::from(vec![
                Span::raw("  "),
                Span::styled(marker, style),
                Span::raw("  "),
                Span::styled(step.label(), style),
            ])
        });
        frame.render_widget(Paragraph::new(steps.collect::<Vec<_>>()), steps_area);
        frame.render_widget(
            Gauge::default()
                .ratio(active_step.progress())
                .label(format!("Phase {} of {}", active_step.index() + 1, CaptureStep::ALL.len()))
                .gauge_style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            progress_area,
        );
    }

    pub(super) fn draw_recording_configuration_popup(frame: &mut ratatui::Frame<'_>, popup: RecordingConfigurationPopup) {
        let area = frame.area();
        let width = area.width.min(72);
        let fields = popup.fields();
        // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "RecordingConfigurationPopup has at most 18 fields, which always fits in u16.")]
        let desired_height = u16::try_from(fields.len().saturating_add(2)).unwrap_or(u16::MAX);
        let height = area.height.saturating_sub(2).min(desired_height).max(3);
        let popup_area = centered_rect(area, width, height);
        let items = fields.into_iter().map(|field| {
            let value = field.value(popup);
            ListItem::new(format!("{:<32} {value:>32}", field.label()))
        });
        let list = List::new(items)
            .block(
                Block::default()
                    .title(" Recording configuration ")
                    .title_bottom(" F1 help · ↑/↓ field · ←/→ change · Enter apply · Esc cancel ")
                    .borders(Borders::ALL),
            )
            .highlight_style(table_ui::selection_style(true).add_modifier(Modifier::BOLD))
            .highlight_symbol("> ");
        let mut state = ListState::default().with_selected(Some(popup.selected));
        frame.render_widget(Clear, popup_area);
        frame.render_stateful_widget(list, popup_area, &mut state);
    }

    pub(super) fn draw_task_search_popup(frame: &mut ratatui::Frame<'_>, popup: &TaskSearchPopup) {
        let area = centered_rect(frame.area(), 54, 7);
        let block = Block::default()
            .title(if popup.allocation_address {
                " Find Allocation Address "
            } else {
                " Find Runtime Task "
            })
            .borders(Borders::ALL);
        let inner = block.inner(area);
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        // #[gamma::skip(literal.int_decrement, tag = "equivalent", reason = "Length(1) takes priority over Min, so Min(0) and Min(1) allocate identical remaining height for every terminal height.")]
        let [field, status] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(inner);
        frame.render_widget(
            Paragraph::new(format!(
                "{}: {}|",
                if popup.allocation_address { "Address" } else { "Task ID" },
                popup.task_id
            )),
            field,
        );
        frame.render_widget(
            Paragraph::new(popup.error.as_deref().unwrap_or(if popup.allocation_address {
                "Enter a decimal address or 0x hexadecimal address. Find the first visible record at this address or a resize endpoint."
            } else {
                "Enter a retained numeric task ID."
            }))
            .style(Style::default().fg(if popup.error.is_some() { Color::Red } else { Color::Gray }))
            .wrap(Wrap { trim: false }),
            status,
        );
    }
}
