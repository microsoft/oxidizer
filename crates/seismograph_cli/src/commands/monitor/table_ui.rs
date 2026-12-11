// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared table presentation and mouse-target layout.

use std::cmp::Ordering;

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};

use super::mouse::{ListTarget, MouseRows};

pub(super) fn sort_heading(label: &str, selected: bool, descending: bool) -> String {
    if selected {
        format!("{label}{}", if descending { "▼" } else { "▲" })
    } else {
        label.into()
    }
}

pub(super) fn directed(ordering: Ordering, descending: bool) -> Ordering {
    if descending { ordering.reverse() } else { ordering }
}

pub(super) fn compare_optional<T: Ord>(left: Option<T>, right: Option<T>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

pub(super) fn centered_rect(area: Rect, maximum_width: u16, maximum_height: u16) -> Rect {
    let width = area.width.min(maximum_width);
    let height = area.height.min(maximum_height);
    Rect::new(
        area.x.saturating_add(area.width.saturating_sub(width) / 2),
        area.y.saturating_add(area.height.saturating_sub(height) / 2),
        width,
        height,
    )
}

pub(super) fn draw_empty_panel_with_message(frame: &mut ratatui::Frame<'_>, area: Rect, title: &'static str, unavailable: Option<&str>) {
    let line = unavailable.map_or_else(|| Line::from("No snapshot captured."), |message| Line::from(message.to_owned()));
    frame.render_widget(
        Paragraph::new(line)
            .style(Style::default().fg(Color::DarkGray))
            .block(Block::default().title(title).borders(Borders::ALL)),
        area,
    );
}

pub(super) fn sort_headers<T: Copy + Eq>(headers: Vec<&str>, sorts: &[T], selected: T, descending: bool) -> Vec<String> {
    headers
        .into_iter()
        .zip(sorts)
        .map(|(header, sort)| sort_heading(header, *sort == selected, descending))
        .collect()
}

// #[gamma::skip(all, reason = "This private UI helper converts responsive column constraints into header mouse hit boxes")]
pub(super) fn register_headers(mouse: &MouseRows, area: Rect, widths: &[Constraint], targets: &[ListTarget]) {
    let inner = Block::default().borders(Borders::ALL).inner(area);
    if inner.is_empty() {
        return;
    }
    for (column, target) in Layout::horizontal(widths.iter().copied())
        .spacing(1)
        .split(inner)
        .iter()
        .zip(targets)
    {
        mouse.register_item(Rect::new(column.x, inner.y, column.width, 1), *target, 0);
    }
}

pub(super) fn selection_style(focused: bool) -> Style {
    if focused {
        Style::default().fg(Color::Black).bg(Color::Cyan)
    } else {
        Style::default().bg(Color::DarkGray)
    }
}

pub(super) fn focused_block(title: impl Into<Line<'static>>, focused: bool) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .title(title)
        .border_style(Style::default().fg(if focused { Color::Cyan } else { Color::DarkGray }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::monitor::app::HotspotSort;

    #[test]
    fn mixed_constraints_create_non_overlapping_header_targets() {
        let mouse = MouseRows::default();
        let area = Rect::new(0, 0, 40, 5);
        mouse.begin(area);
        register_headers(
            &mouse,
            area,
            &[Constraint::Length(8), Constraint::Min(10), Constraint::Length(6)],
            &[
                ListTarget::HotspotHeader(HotspotSort::Severity),
                ListTarget::HotspotHeader(HotspotSort::Finding),
                ListTarget::HotspotHeader(HotspotSort::Location),
            ],
        );

        assert_eq!(mouse.at(area, 1, 1), Some((ListTarget::HotspotHeader(HotspotSort::Severity), 0)));
        assert_eq!(mouse.at(area, 10, 1), Some((ListTarget::HotspotHeader(HotspotSort::Finding), 0)));
        assert_eq!(mouse.at(area, 33, 1), Some((ListTarget::HotspotHeader(HotspotSort::Location), 0)));
    }

    #[test]
    fn sort_headings_show_only_the_selected_direction() {
        assert_eq!(
            sort_headers(
                vec!["Severity", "Finding"],
                &[HotspotSort::Severity, HotspotSort::Finding],
                HotspotSort::Finding,
                true,
            ),
            ["Severity", "Finding▼"]
        );
    }
}
