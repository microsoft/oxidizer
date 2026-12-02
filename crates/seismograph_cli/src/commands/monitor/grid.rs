// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Typed in-memory paging and table presentation for monitor domain rows.

use std::cmp::Ordering;

use crossterm::event::KeyCode;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState, Wrap};

use super::mouse::{ListTarget, MouseRows};
use super::table_ui;

pub(super) const PAGE_SIZE: usize = 25;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct Source([u64; 6]);

impl Source {
    pub(super) const fn single(value: u64) -> Self {
        Self([value, 0, 0, 0, 0, 0])
    }

    pub(super) const fn pair(first: u64, second: u64) -> Self {
        Self([first, second, 0, 0, 0, 0])
    }

    pub(super) const fn values(values: [u64; 4]) -> Self {
        Self([values[0], values[1], values[2], values[3], 0, 0])
    }

    pub(super) const fn with_options(first: u64, second: Option<u64>, third: Option<u64>, fourth: u64) -> Self {
        let (second_present, second) = match second {
            Some(value) => (1, value),
            None => (0, 0),
        };
        let (third_present, third) = match third {
            Some(value) => (1, value),
            None => (0, 0),
        };
        Self([first, second_present, second, third_present, third, fourth])
    }
}

pub(super) struct Grid<T> {
    source: Option<Source>,
    request: Option<(usize, bool)>,
    rows: Vec<T>,
}

impl<T> Default for Grid<T> {
    fn default() -> Self {
        Self {
            source: None,
            request: None,
            rows: Vec::new(),
        }
    }
}

pub(super) struct Page<'a, T> {
    offset: usize,
    total: usize,
    rows: &'a [T],
}

pub(super) struct Column<T> {
    pub(super) heading: &'static str,
    pub(super) width: u16,
    pub(super) alignment: Alignment,
    pub(super) sortable: bool,
    pub(super) format: fn(&T) -> String,
    pub(super) target: ListTarget,
}

pub(super) struct Presentation<'a, T> {
    pub(super) title: String,
    pub(super) context: String,
    pub(super) detail: Option<String>,
    pub(super) empty: &'a str,
    pub(super) columns: &'a [Column<T>],
    pub(super) sort: usize,
    pub(super) descending: bool,
    pub(super) selected: usize,
    pub(super) focused: bool,
    pub(super) target: ListTarget,
    pub(super) style: fn(&T, usize) -> Style,
}

impl<T> Grid<T> {
    pub(super) fn load(
        &mut self,
        source: Source,
        sort: usize,
        descending: bool,
        prepare: impl FnOnce() -> Vec<T>,
        mut compare: impl FnMut(&T, &T) -> Ordering,
        selected: usize,
    ) -> Page<'_, T> {
        if self.source != Some(source) {
            self.source = Some(source);
            self.request = None;
            self.rows = prepare();
        }
        if self.request != Some((sort, descending)) {
            self.rows.sort_unstable_by(&mut compare);
            self.request = Some((sort, descending));
        }
        Page::from_rows(&self.rows, selected)
    }

    pub(super) fn total(&self) -> usize {
        self.rows.len()
    }
}

impl<'a, T> Page<'a, T> {
    pub(super) fn from_rows(rows: &'a [T], selected: usize) -> Self {
        let total = rows.len();
        let offset = selected.min(total.saturating_sub(1)) / PAGE_SIZE * PAGE_SIZE;
        let end = offset.saturating_add(PAGE_SIZE).min(total);
        Page {
            offset,
            total,
            rows: &rows[offset..end],
        }
    }

    pub(super) fn rows(&self) -> &[T] {
        self.rows
    }

    pub(super) fn selected(&self, selected: usize) -> Option<&T> {
        self.rows.get(selected.min(self.total.saturating_sub(1)).checked_sub(self.offset)?)
    }

    pub(super) fn count_label(&self) -> String {
        if self.total == 0 {
            "0 of 0".into()
        } else {
            format!("{}-{} of {}", self.offset + 1, self.offset + self.rows.len(), self.total)
        }
    }
}

pub(super) fn draw<T>(frame: &mut ratatui::Frame<'_>, mouse: &MouseRows, area: Rect, page: &Page<'_, T>, view: Presentation<'_, T>) {
    if area.is_empty() {
        return;
    }
    let rows = page.rows.iter().map(|row| {
        Row::new(view.columns.iter().enumerate().map(|(index, column)| {
            Cell::from(ratatui::text::Line::from((column.format)(row)).alignment(column.alignment)).style((view.style)(row, index))
        }))
    });
    let title = format!("{} · {}{} ", view.title.trim_end(), page.count_label(), view.context);
    if page.rows.is_empty() {
        draw_message(frame, area, title, view.empty, view.focused);
        return;
    }
    let widths = view
        .columns
        .iter()
        .map(|column| Constraint::Length(column.width))
        .collect::<Vec<_>>();
    let headings = view.columns.iter().enumerate().map(|(index, column)| {
        Cell::from(
            ratatui::text::Line::from(table_ui::sort_heading(
                column.heading,
                column.sortable && index == view.sort,
                view.descending,
            ))
            .alignment(column.alignment),
        )
    });
    let mut block = table_ui::focused_block(title, view.focused);
    if let Some(detail) = view.detail {
        block = block.title_bottom(format!(" {detail} "));
    }
    let table = Table::new(rows, widths.clone())
        .header(Row::new(headings).style(Style::default().add_modifier(Modifier::BOLD)))
        .block(block)
        .row_highlight_style(table_ui::selection_style(view.focused));
    let selected = view.selected.min(page.total.saturating_sub(1)).saturating_sub(page.offset);
    let mut state = TableState::default().with_selected(Some(selected));
    frame.render_stateful_widget(table, area, &mut state);
    mouse.register(area, 1, page.offset + state.offset(), page.offset + page.rows.len(), view.target);
    let inner = Block::default().borders(Borders::ALL).inner(area);
    for (area, column) in Layout::horizontal(widths).spacing(1).split(inner).iter().zip(view.columns) {
        if column.sortable {
            mouse.register_item(Rect::new(area.x, inner.y, area.width, 1), column.target, 0);
        }
    }
}

pub(super) fn draw_message(frame: &mut ratatui::Frame<'_>, area: Rect, title: String, message: &str, focused: bool) {
    frame.render_widget(
        Paragraph::new(message)
            .wrap(Wrap { trim: false })
            .block(table_ui::focused_block(title, focused)),
        area,
    );
}

pub(super) fn navigate(key: KeyCode, selected: &mut usize, total: usize) -> bool {
    match key {
        KeyCode::Up => *selected = selected.saturating_sub(1),
        KeyCode::Down => *selected = selected.saturating_add(1).min(total.saturating_sub(1)),
        KeyCode::PageUp => *selected = selected.saturating_sub(PAGE_SIZE),
        KeyCode::PageDown => *selected = selected.saturating_add(PAGE_SIZE).min(total.saturating_sub(1)),
        KeyCode::Home => *selected = 0,
        KeyCode::End => *selected = total.saturating_sub(1),
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn navigation_crosses_pages_and_clamps_exactly() {
        let mut selected = 24;
        assert!(navigate(KeyCode::Down, &mut selected, 60));
        assert_eq!(selected, 25);
        assert!(navigate(KeyCode::PageDown, &mut selected, 60));
        assert_eq!(selected, 50);
        assert!(navigate(KeyCode::End, &mut selected, 60));
        assert_eq!(selected, 59);
        assert!(navigate(KeyCode::PageUp, &mut selected, 60));
        assert_eq!(selected, 34);
        assert!(navigate(KeyCode::Home, &mut selected, 60));
        assert_eq!(selected, 0);
    }

    #[test]
    fn unchanged_load_reuses_prepared_and_sorted_rows() {
        let prepares = Cell::new(0);
        let compares = Cell::new(0);
        let mut grid = Grid::default();
        let mut load = |source, selected| {
            grid.load(
                source,
                0,
                false,
                || {
                    prepares.set(prepares.get() + 1);
                    (0..60).rev().collect()
                },
                |left, right| {
                    compares.set(compares.get() + 1);
                    left.cmp(right)
                },
                selected,
            )
            .count_label()
        };

        assert_eq!(load(Source::single(1), 0), "1-25 of 60");
        let sorted_once = compares.get();
        assert!(sorted_once > 0);
        assert_eq!(load(Source::single(1), 25), "26-50 of 60");
        assert_eq!((prepares.get(), compares.get()), (1, sorted_once));
        assert_eq!(load(Source::single(2), 59), "51-60 of 60");
        assert_eq!(prepares.get(), 2);
        assert!(compares.get() > sorted_once);
    }
}
