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
            // #[gamma::skip(option.none_to_some, reason = "The first load always changes the absent source and resets request to None before reading it.")]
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
    // #[gamma::skip(cond.always_false, reason = "Ratatui widgets and mouse registration are also no-ops for an empty rectangle.")]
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
    // #[gamma::skip(literal.int_decrement, reason = "TableState clamps an index at or beyond total to the same final row.")]
    let selected = view.selected.min(page.total.saturating_sub(1)).saturating_sub(page.offset);
    let mut state = TableState::default().with_selected(Some(selected));
    frame.render_stateful_widget(table, area, &mut state);
    mouse.register(area, 1, page.offset + state.offset(), page.offset + page.rows.len(), view.target);
    let inner = Block::default().borders(Borders::ALL).inner(area);
    for (area, column) in Layout::horizontal(widths).spacing(1).split(inner).iter().zip(view.columns) {
        if column.sortable {
            // #[gamma::skip(literal.int_increment, reason = "A two-row header overlaps the first data row, whose earlier mouse registration wins.")]
            let header_height = 1;
            mouse.register_item(Rect::new(area.x, inner.y, area.width, header_height), column.target, 0);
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
        // #[gamma::skip(assign_value.default, reason = "The default usize is exactly the required first-row index, zero.")]
        KeyCode::Home => *selected = 0,
        KeyCode::End => *selected = total.saturating_sub(1),
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect()
    }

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

    #[test]
    fn cache_identity_preserves_option_presence_and_sort_direction() {
        let prepares = Cell::new(0);
        let mut grid = Grid::default();
        let mut load = |source, sort, descending| {
            grid.load(
                source,
                sort,
                descending,
                || {
                    prepares.set(prepares.get() + 1);
                    vec![3, 1, 2]
                },
                |left, right| {
                    let ordering = left.cmp(right);
                    if descending ^ sort.is_multiple_of(2) {
                        ordering.reverse()
                    } else {
                        ordering
                    }
                },
                0,
            )
            .rows()
            .to_vec()
        };

        assert_eq!(load(Source::single(0), 1, false), [1, 2, 3]);
        assert_eq!(prepares.get(), 1);
        assert_eq!(load(Source::single(0), 2, false), [3, 2, 1]);
        assert_eq!(prepares.get(), 1);
        assert_eq!(load(Source::single(0), 1, true), [3, 2, 1]);
        assert_eq!(prepares.get(), 1);
        assert_eq!(load(Source::with_options(0, None, None, 0), 1, false), [1, 2, 3]);
        assert_eq!(load(Source::with_options(0, Some(0), None, 0), 1, false), [1, 2, 3]);
        assert_eq!(load(Source::with_options(0, None, Some(0), 0), 1, false), [1, 2, 3]);
        assert_eq!(prepares.get(), 3);
    }

    #[test]
    fn pages_expose_exact_rows_selection_and_labels() {
        let rows = (0_u8..60).collect::<Vec<_>>();
        let first = Page::from_rows(&rows, 0);
        assert_eq!(first.rows(), &rows[0..25]);
        assert_eq!(first.selected(0), Some(&0));
        assert_eq!(first.count_label(), "1-25 of 60");

        let middle = Page::from_rows(&rows, 25);
        assert_eq!(middle.rows(), &rows[25..50]);
        assert_eq!(middle.selected(49), Some(&49));
        assert_eq!(middle.selected(24), None);
        assert_eq!(middle.count_label(), "26-50 of 60");

        let last = Page::from_rows(&rows, usize::MAX);
        assert_eq!(last.rows(), &rows[50..60]);
        assert_eq!(last.selected(usize::MAX), Some(&59));
        assert_eq!(last.count_label(), "51-60 of 60");

        let empty = Page::<u8>::from_rows(&[], 3);
        assert!(empty.rows().is_empty());
        assert_eq!(empty.selected(0), None);
        assert_eq!(empty.count_label(), "0 of 0");

        let exact_page_boundary = (0..50).collect::<Vec<_>>();
        let last = Page::from_rows(&exact_page_boundary, usize::MAX);
        assert_eq!(last.rows(), &exact_page_boundary[25..50]);
        assert_eq!(last.selected(usize::MAX), Some(&49));

        let one_row_last_page = (0..26).collect::<Vec<_>>();
        let last = Page::from_rows(&one_row_last_page, 25);
        assert_eq!(last.rows(), &one_row_last_page[25..26]);
        assert_eq!(last.count_label(), "26-26 of 26");
    }

    #[test]
    fn grid_total_and_load_selection_expose_page_boundaries() {
        let mut grid = Grid::default();
        let (label, selected) = {
            let page = grid.load(Source::single(1), 0, false, || (0..50).collect(), Ord::cmp, 24);
            (page.count_label(), page.selected(24).copied())
        };
        assert_eq!(grid.total(), 50);
        assert_eq!(label, "1-25 of 50");
        assert_eq!(selected, Some(24));
    }

    #[test]
    fn table_rendering_and_mouse_targets_match_visible_page() {
        #[derive(Clone)]
        struct Item {
            name: &'static str,
            count: u64,
        }

        let rows = [Item { name: "alpha", count: 10 }, Item { name: "beta", count: 20 }];
        let columns = [
            Column {
                heading: "Name",
                width: 10,
                alignment: Alignment::Left,
                sortable: true,
                format: |row: &Item| row.name.into(),
                target: ListTarget::Applications,
            },
            Column {
                heading: "Count",
                width: 8,
                alignment: Alignment::Right,
                sortable: false,
                format: |row: &Item| row.count.to_string(),
                target: ListTarget::InfoThreads,
            },
        ];
        let mouse = MouseRows::default();
        let frame_area = Rect::new(0, 0, 44, 8);
        let mut terminal = Terminal::new(TestBackend::new(44, 8)).unwrap();
        mouse.begin(frame_area);
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &mouse,
                    frame.area(),
                    &Page::from_rows(&rows, 1),
                    Presentation {
                        title: " Items ".into(),
                        context: " · cached".into(),
                        detail: Some("details".into()),
                        empty: "nothing",
                        columns: &columns,
                        sort: 0,
                        descending: true,
                        selected: 1,
                        focused: true,
                        target: ListTarget::Applications,
                        style: |row, column| {
                            if row.count == 20 && column == 1 {
                                Style::default().add_modifier(Modifier::BOLD)
                            } else {
                                Style::default()
                            }
                        },
                    },
                );
            })
            .unwrap();

        let text = buffer_text(&terminal);
        assert!(text.contains("Items · 1-2 of 2 · cached"), "{text}");
        assert!(text.contains("Name▼"), "{text}");
        assert!(text.contains("alpha"), "{text}");
        assert!(text.contains("beta"), "{text}");
        assert!(text.contains("details"), "{text}");
        let selected = terminal.backend().buffer()[(2, 3)].style();
        let expected = table_ui::selection_style(true);
        assert_eq!((selected.fg, selected.bg), (expected.fg, expected.bg));
        assert_eq!(mouse.at(frame_area, 2, 3), Some((ListTarget::Applications, 1)));
        assert_eq!(mouse.at(frame_area, 2, 2), Some((ListTarget::Applications, 0)));
        assert_eq!(mouse.at(frame_area, 2, 1), Some((ListTarget::Applications, 0)));
        assert_eq!(mouse.at(frame_area, 13, 1), None);

        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &mouse,
                    frame.area(),
                    &Page::from_rows(&rows, 0),
                    Presentation {
                        title: " Items ".into(),
                        context: String::new(),
                        detail: None,
                        empty: "nothing",
                        columns: &columns,
                        sort: 1,
                        descending: false,
                        selected: 0,
                        focused: false,
                        target: ListTarget::Applications,
                        style: |_, _| Style::default(),
                    },
                );
            })
            .unwrap();
        let text = buffer_text(&terminal);
        assert!(!text.contains("Count▲"), "{text}");
        assert!(!text.contains("Name▲"), "{text}");
    }

    #[test]
    fn scrolled_table_mouse_rows_keep_absolute_indices() {
        let rows = (0_u8..60).collect::<Vec<_>>();
        let columns = [Column {
            heading: "Value",
            width: 8,
            alignment: Alignment::Right,
            sortable: true,
            format: u8::to_string,
            target: ListTarget::Applications,
        }];
        let mouse = MouseRows::default();
        let frame_area = Rect::new(0, 0, 20, 6);
        mouse.begin(frame_area);
        let mut terminal = Terminal::new(TestBackend::new(20, 6)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &mouse,
                    frame.area(),
                    &Page::from_rows(&rows, 49),
                    Presentation {
                        title: " Values ".into(),
                        context: String::new(),
                        detail: None,
                        empty: "nothing",
                        columns: &columns,
                        sort: 0,
                        descending: false,
                        selected: 49,
                        focused: true,
                        target: ListTarget::Applications,
                        style: |_, _| Style::default(),
                    },
                );
            })
            .unwrap();
        assert_eq!(mouse.at(frame_area, 2, 2), Some((ListTarget::Applications, 47)));
        assert_eq!(mouse.at(frame_area, 2, 4), Some((ListTarget::Applications, 49)));
    }

    #[test]
    fn table_selection_and_header_hit_boxes_use_exact_coordinates() {
        let rows = [10_u8, 20, 30];
        let columns = [
            Column {
                heading: "A",
                width: 3,
                alignment: Alignment::Left,
                sortable: true,
                format: u8::to_string,
                target: ListTarget::Applications,
            },
            Column {
                heading: "B",
                width: 3,
                alignment: Alignment::Left,
                sortable: true,
                format: u8::to_string,
                target: ListTarget::InfoThreads,
            },
        ];
        let mouse = MouseRows::default();
        let frame_area = Rect::new(0, 0, 16, 7);
        mouse.begin(frame_area);
        let mut terminal = Terminal::new(TestBackend::new(16, 7)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &mouse,
                    frame.area(),
                    &Page::from_rows(&rows, 0),
                    Presentation {
                        title: " Values ".into(),
                        context: String::new(),
                        detail: None,
                        empty: "nothing",
                        columns: &columns,
                        sort: 0,
                        descending: false,
                        selected: 1,
                        focused: true,
                        target: ListTarget::Applications,
                        style: |_, _| Style::default(),
                    },
                );
            })
            .unwrap();
        let selected = table_ui::selection_style(true);
        assert_eq!(
            (
                terminal.backend().buffer()[(2, 3)].style().fg,
                terminal.backend().buffer()[(2, 3)].style().bg,
            ),
            (selected.fg, selected.bg)
        );
        assert_ne!(terminal.backend().buffer()[(2, 4)].style().bg, selected.bg);

        assert_eq!(mouse.at(frame_area, 4, 1), None);
        assert_eq!(mouse.at(frame_area, 5, 1), Some((ListTarget::InfoThreads, 0)));
    }

    #[test]
    fn empty_and_message_rendering_keep_focus_and_wrapping() {
        let mouse = MouseRows::default();
        let columns = [Column {
            heading: "Value",
            width: 8,
            alignment: Alignment::Left,
            sortable: true,
            format: |value: &u8| value.to_string(),
            target: ListTarget::Applications,
        }];
        let mut terminal = Terminal::new(TestBackend::new(24, 5)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &mouse,
                    frame.area(),
                    &Page::from_rows(&[], 0),
                    Presentation {
                        title: " Empty ".into(),
                        context: String::new(),
                        detail: None,
                        empty: "no retained rows",
                        columns: &columns,
                        sort: 0,
                        descending: false,
                        selected: 0,
                        focused: true,
                        target: ListTarget::Applications,
                        style: |_, _| Style::default(),
                    },
                );
            })
            .unwrap();
        let text = buffer_text(&terminal);
        assert!(text.contains("Empty · 0 of 0"), "{text}");
        assert!(text.contains("no retained rows"), "{text}");
        assert_eq!(terminal.backend().buffer()[(0, 0)].style().fg, Some(ratatui::style::Color::Cyan));

        terminal
            .draw(|frame| draw_message(frame, frame.area(), " Message ".into(), "  one two three four five", false))
            .unwrap();
        let text = buffer_text(&terminal);
        assert!(text.contains("Message"), "{text}");
        assert!(text.contains("one two three four"), "{text}");
        assert!(text.contains("five"), "{text}");
        assert_eq!(
            terminal.backend().buffer()[(0, 0)].style().fg,
            Some(ratatui::style::Color::DarkGray)
        );
        assert_eq!(terminal.backend().buffer()[(1, 1)].symbol(), " ");
        assert_eq!(terminal.backend().buffer()[(2, 1)].symbol(), " ");
    }

    #[test]
    fn navigation_handles_empty_lists_and_ignores_other_keys() {
        let mut selected = 7;
        assert!(navigate(KeyCode::Down, &mut selected, 0));
        assert_eq!(selected, 0);
        assert!(navigate(KeyCode::Up, &mut selected, 0));
        assert_eq!(selected, 0);
        assert!(!navigate(KeyCode::Enter, &mut selected, 10));
        assert_eq!(selected, 0);

        selected = 2;
        assert!(navigate(KeyCode::Up, &mut selected, 3));
        assert_eq!(selected, 1);
        assert!(navigate(KeyCode::Up, &mut selected, 2));
        assert_eq!(selected, 0);
        assert!(navigate(KeyCode::Down, &mut selected, 2));
        assert_eq!(selected, 1);
        assert!(navigate(KeyCode::Down, &mut selected, 2));
        assert_eq!(selected, 1);
        selected = 0;
        assert!(navigate(KeyCode::PageDown, &mut selected, 26));
        assert_eq!(selected, 25);
        selected = 1;
        assert!(navigate(KeyCode::PageDown, &mut selected, 26));
        assert_eq!(selected, 25);
    }
}
