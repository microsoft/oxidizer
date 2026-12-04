// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Findings and copy-ready agent instructions for the Hotspots tab.

use ratatui::layout::{Constraint, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState, Wrap};
use seismograph_model::hotspot::{Finding, Report, Severity};

use super::super::app::{HotspotSort, HotspotViewState};
use super::super::data::CapturedSnapshot;
use super::super::mouse::{ListTarget, MouseRows};
use super::super::table_ui;
use super::draw_empty_panel_with_message;

pub(super) fn draw(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    [findings_area, details_area]: [Rect; 2],
    snapshot: Option<&CapturedSnapshot>,
    unavailable: Option<&str>,
    view: HotspotViewState,
) {
    if findings_area.is_empty() && details_area.is_empty() {
        return;
    }
    let Some(snapshot) = snapshot else {
        draw_empty_panel_with_message(frame, findings_area, " Hotspots ", unavailable);
        draw_empty_panel_with_message(frame, details_area, " Finding Details ", unavailable);
        return;
    };
    let report = match snapshot.hotspots() {
        Ok(report) => report,
        Err(error) => {
            draw_empty_panel_with_message(frame, findings_area, " Hotspots ", Some(error));
            draw_empty_panel_with_message(frame, details_area, " Finding Details ", Some(error));
            return;
        }
    };
    let findings = sorted_findings(report, view);
    draw_findings(frame, mouse, findings_area, report, &findings, view);
    let selected = view.selected.min(findings.len().saturating_sub(1));
    draw_details(frame, details_area, findings.get(selected).copied(), report);
}

fn sorted_findings(report: &Report, view: HotspotViewState) -> Vec<&Finding> {
    let mut findings = report.findings.iter().enumerate().collect::<Vec<_>>();
    findings.sort_unstable_by(|(left_index, left), (right_index, right)| {
        let ordering = match view.sort {
            HotspotSort::Severity => left.severity.cmp(&right.severity),
            HotspotSort::Category => left.kind.category().label().cmp(right.kind.category().label()),
            HotspotSort::Finding => left.title.cmp(&right.title),
            HotspotSort::Location => left.location.cmp(&right.location),
        };
        let ordering = table_ui::directed(ordering, view.descending);
        ordering
            .then_with(|| right.severity.cmp(&left.severity))
            .then_with(|| left_index.cmp(right_index))
    });
    findings.into_iter().map(|(_, finding)| finding).collect()
}

fn draw_findings(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    report: &Report,
    findings: &[&Finding],
    view: HotspotViewState,
) {
    // #[gamma::skip(cond.always_false, reason = "Ratatui ignores every widget rendered into an empty rectangle, so continuing produces the same empty output")]
    if area.is_empty() {
        return;
    }
    let selected = view.selected.min(findings.len().saturating_sub(1));
    // #[gamma::skip(literal.int_decrement, literal.int_to_one, literal.int_to_zero, reason = "Larger row windows are clipped by the table viewport and its state offset restores the same first rendered and mouse-registered row")]
    let visible = usize::from(area.height.saturating_sub(3));
    let first = selected.saturating_sub(visible.saturating_sub(1));
    let (headers, sorts, widths) = columns(area.width);
    let targets = sorts.iter().copied().map(ListTarget::HotspotHeader).collect::<Vec<_>>();
    let rows = findings.iter().skip(first).take(visible).map(|finding| {
        let values = if
        // #[gamma::skip(literal.int_decrement, reason = "At width 75 the column layout still has only three columns, so Ratatui discards the extra location cell and renders the same row")]
        area.width >= 76 {
            vec![
                finding.severity.label().to_owned(),
                finding.kind.category().label().to_owned(),
                finding.title.clone(),
                finding.location.clone(),
            ]
        } else if area.width >= 52 {
            vec![
                finding.severity.label().to_owned(),
                finding.kind.category().label().to_owned(),
                finding.title.clone(),
            ]
        } else {
            vec![finding.severity.label().to_owned(), finding.title.clone()]
        };
        Row::new(values.into_iter().enumerate().map(|(index, value)| {
            let cell = Cell::from(value);
            if index == 0 {
                cell.style(severity_style(&finding.severity))
            } else {
                cell
            }
        }))
    });
    let title = Line::from(if report.omitted == 0 {
        format!(" Hotspots · {} findings ", findings.len())
    } else {
        format!(" Hotspots · {} shown · {} hidden by limits ", findings.len(), report.omitted)
    });
    let empty = findings.is_empty().then_some(Row::new(vec![if report.omitted == 0 {
        "No actionable hotspots met the evidence thresholds."
    } else {
        "Report limits hide all findings."
    }]));
    let rows = rows.chain(empty);
    let table = Table::new(rows, widths.clone())
        .header(
            Row::new(table_ui::sort_headers(headers, &sorts, view.sort, view.descending))
                .style(Style::default().add_modifier(Modifier::BOLD)),
        )
        .column_spacing(1)
        .row_highlight_style(table_ui::selection_style(true))
        .block(
            Block::default()
                .title(title)
                .title_bottom(if report.capture_warning.is_some() {
                    " Capture loss limits evidence; see Finding Details. "
                } else {
                    " Retained evidence only; absence does not prove no issue. "
                })
                .borders(Borders::ALL),
        );
    let mut state = TableState::default().with_selected((!findings.is_empty()).then_some(selected.saturating_sub(first)));
    frame.render_stateful_widget(table, area, &mut state);
    mouse.register(
        area,
        1,
        first.saturating_add(state.offset()),
        findings.len(),
        ListTarget::HotspotFindings,
    );
    table_ui::register_headers(mouse, area, &widths, &targets);
}

fn columns(width: u16) -> (Vec<&'static str>, Vec<HotspotSort>, Vec<Constraint>) {
    if width >= 76 {
        (
            vec!["Severity", "Category", "Finding", "Location"],
            vec![
                HotspotSort::Severity,
                HotspotSort::Category,
                HotspotSort::Finding,
                HotspotSort::Location,
            ],
            vec![
                Constraint::Length(9),
                Constraint::Length(16),
                Constraint::Length(28),
                Constraint::Min(18),
            ],
        )
    } else if width >= 52 {
        (
            vec!["Severity", "Category", "Finding"],
            vec![HotspotSort::Severity, HotspotSort::Category, HotspotSort::Finding],
            vec![Constraint::Length(9), Constraint::Length(16), Constraint::Min(20)],
        )
    } else {
        (
            vec!["Severity", "Finding"],
            vec![HotspotSort::Severity, HotspotSort::Finding],
            vec![Constraint::Length(9), Constraint::Min(16)],
        )
    }
}

fn draw_details(frame: &mut ratatui::Frame<'_>, area: Rect, finding: Option<&Finding>, report: &Report) {
    // #[gamma::skip(cond.always_false, reason = "Ratatui ignores every widget rendered into an empty rectangle, so continuing produces the same empty output")]
    if area.is_empty() {
        return;
    }
    let mut lines = finding.map_or_else(
        || {
            vec![Line::from(if report.omitted == 0 {
                "No actionable hotspot met the current evidence thresholds."
            } else {
                "Findings met the thresholds. Increase the report limits to show them."
            })]
        },
        |finding| {
            vec![
                Line::from(vec![
                    Span::styled(
                        finding.severity.label(),
                        severity_style(&finding.severity).add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(format!(" · {}", finding.kind.category().label())),
                ]),
                Line::from(Span::styled(&finding.title, Style::default().add_modifier(Modifier::BOLD))),
                Line::from(format!("Location: {}", finding.location)),
                Line::from(format!("Evidence: {}", finding.evidence)),
                Line::from(""),
                Line::from(Span::styled("Why it matters", Style::default().add_modifier(Modifier::BOLD))),
                Line::from(finding.explanation.as_str()),
                Line::from(""),
                Line::from(Span::styled(
                    "Next step",
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                )),
                Line::from(finding.next_step.as_str()),
            ]
        },
    );
    if let Some(warning) = report.capture_warning.as_deref() {
        lines.extend([
            Line::from(""),
            Line::from(Span::styled(
                "Evidence limit",
                Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            )),
            Line::from(warning),
        ]);
    }
    let style = if finding.is_none() {
        Style::default().fg(Color::DarkGray)
    } else {
        Style::default()
    };
    frame.render_widget(
        Paragraph::new(lines)
            .style(style)
            .block(Block::default().title(" Finding Details ").borders(Borders::ALL))
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn severity_style(severity: &Severity) -> Style {
    Style::default().fg(match severity {
        Severity::High => Color::LightRed,
        Severity::Medium => Color::Yellow,
    })
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use seismograph_model::hotspot::FindingKind;

    use super::*;

    fn finding(severity: Severity, kind: FindingKind, title: &str) -> Finding {
        Finding {
            severity,
            kind,
            title: title.into(),
            evidence: format!("{title} evidence"),
            location: format!("src/{title}.rs:1:1"),
            explanation: format!("{title} explanation"),
            next_step: format!("{title} instruction"),
            score: 1,
            source: None,
        }
    }

    fn output(terminal: &Terminal<TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect()
    }

    fn rows(terminal: &Terminal<TestBackend>) -> Vec<String> {
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(usize::from(buffer.area.width))
            .map(|row| row.iter().map(ratatui::buffer::Cell::symbol).collect())
            .collect()
    }

    fn capture_with_hotspots(result: Result<Report, String>) -> Box<CapturedSnapshot> {
        let capture = crate::commands::monitor::snapshot::prepare(seismograph::snapshot::DecodedSnapshot::default()).unwrap();
        capture.hotspots.set(result).unwrap();
        capture
    }

    fn fingerprint(text: &str) -> u64 {
        text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        })
    }

    #[test]
    fn sorting_keeps_high_severity_findings_first_by_default() {
        let report = Report {
            findings: vec![
                finding(Severity::Medium, FindingKind::CacheMisses, "cache"),
                finding(Severity::High, FindingKind::Allocation, "allocation"),
            ],
            ..Report::default()
        };

        let sorted = sorted_findings(
            &report,
            HotspotViewState {
                selected: 0,
                sort: HotspotSort::Severity,
                descending: true,
            },
        );

        assert_eq!(sorted[0].title, "allocation");
    }

    #[test]
    fn category_sort_uses_visible_labels_and_keeps_severity_as_the_secondary_key() {
        let report = Report {
            findings: vec![
                finding(Severity::Medium, FindingKind::Contention, "contended"),
                finding(Severity::Medium, FindingKind::LongAsyncPoll, "async medium"),
                finding(Severity::High, FindingKind::LongAsyncPoll, "async high"),
            ],
            ..Report::default()
        };
        let view = HotspotViewState {
            selected: 0,
            sort: HotspotSort::Category,
            descending: false,
        };
        let titles = |view| {
            sorted_findings(&report, view)
                .into_iter()
                .map(|finding| finding.title.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(titles(view), ["async high", "async medium", "contended"]);
        assert_eq!(
            titles(HotspotViewState { descending: true, ..view }),
            ["contended", "async high", "async medium"]
        );
    }

    #[test]
    fn hidden_hotspots_panes_do_not_initialize_the_report() {
        let capture = crate::commands::monitor::snapshot::prepare(seismograph::snapshot::DecodedSnapshot::default()).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    [Rect::default(); 2],
                    Some(&capture),
                    None,
                    HotspotViewState {
                        selected: 0,
                        sort: HotspotSort::Severity,
                        descending: true,
                    },
                );
            })
            .unwrap();
        assert!(capture.hotspots.get().is_none());
    }

    #[test]
    fn either_visible_pane_still_renders_when_the_other_is_hidden() {
        for (areas, title) in [
            ([Rect::new(0, 0, 80, 12), Rect::default()], "Hotspots"),
            ([Rect::default(), Rect::new(0, 0, 80, 12)], "Finding Details"),
        ] {
            let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
            terminal
                .draw(|frame| {
                    draw(
                        frame,
                        &MouseRows::default(),
                        areas,
                        None,
                        Some("snapshot unavailable"),
                        HotspotViewState {
                            selected: 0,
                            sort: HotspotSort::Severity,
                            descending: true,
                        },
                    );
                })
                .unwrap();
            let rendered = output(&terminal);
            assert!(rendered.contains(title), "{title} pane was not rendered: {rendered}");
            assert_eq!(rendered.matches("snapshot unavailable").count(), 1);
        }
    }

    #[test]
    fn hotspot_analysis_errors_render_in_both_panes() {
        let capture = capture_with_hotspots(Err("hotspot analysis failed".into()));
        let mouse = MouseRows::default();
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
        terminal
            .draw(|frame| {
                let [left, right] =
                    ratatui::layout::Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(frame.area());
                draw(
                    frame,
                    &mouse,
                    [left, right],
                    Some(&capture),
                    None,
                    HotspotViewState {
                        selected: 0,
                        sort: HotspotSort::Severity,
                        descending: true,
                    },
                );
            })
            .unwrap();
        let rendered = output(&terminal);
        assert!(rendered.contains("Hotspots"), "{rendered}");
        assert!(rendered.contains("Finding Details"), "{rendered}");
        assert_eq!(rendered.matches("hotspot analysis failed").count(), 2);
    }

    #[test]
    fn full_draw_sorts_findings_and_clamps_the_details_selection() {
        let capture = capture_with_hotspots(Ok(Report {
            findings: vec![
                finding(Severity::Medium, FindingKind::CacheMisses, "cache"),
                finding(Severity::High, FindingKind::Allocation, "allocation"),
                finding(Severity::Medium, FindingKind::Contention, "contention"),
            ],
            ..Report::default()
        }));
        let mut terminal = Terminal::new(TestBackend::new(120, 20)).unwrap();
        terminal
            .draw(|frame| {
                let [top, bottom] = ratatui::layout::Layout::vertical([Constraint::Length(8), Constraint::Min(1)]).areas(frame.area());
                draw(
                    frame,
                    &MouseRows::default(),
                    [top, bottom],
                    Some(&capture),
                    None,
                    HotspotViewState {
                        selected: usize::MAX,
                        sort: HotspotSort::Severity,
                        descending: true,
                    },
                );
            })
            .unwrap();
        let rendered = output(&terminal);
        let allocation = rendered.find("allocation").unwrap();
        let cache = rendered.find("cache").unwrap();
        let contention = rendered.find("contention").unwrap();
        assert!(allocation < cache && cache < contention, "{rendered}");
        assert!(rendered.contains("contention instruction"), "{rendered}");
        assert!(!rendered.contains("No actionable hotspot"), "{rendered}");
    }

    #[test]
    fn findings_and_next_step_render_with_sort_targets() {
        let report = Report {
            findings: vec![finding(Severity::High, FindingKind::Allocation, "large allocation")],
            capture_warning: Some("10.0% overwritten".into()),
            omitted: 0,
        };
        let view = HotspotViewState {
            selected: 0,
            sort: HotspotSort::Severity,
            descending: true,
        };
        let findings = sorted_findings(&report, view);
        let mouse = MouseRows::default();
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
        terminal
            .draw(|frame| {
                mouse.begin(frame.area());
                let [left, right] =
                    ratatui::layout::Layout::horizontal([Constraint::Percentage(45), Constraint::Min(1)]).areas(frame.area());
                draw_findings(frame, &mouse, left, &report, &findings, view);
                draw_details(frame, right, findings.first().copied(), &report);
            })
            .unwrap();
        let output = output(&terminal);

        assert!(output.contains("Next step"));
        assert!(output.contains("10.0% overwritten"));
        assert!(matches!(
            mouse.at(terminal.backend().buffer().area, 1, 1),
            Some((ListTarget::HotspotHeader(HotspotSort::Severity), 0))
        ));
    }

    #[test]
    fn empty_details_include_the_capture_warning() {
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|frame| {
                draw_details(
                    frame,
                    frame.area(),
                    None,
                    &Report {
                        capture_warning: Some("25.0% overwritten; counts are lower bounds".into()),
                        ..Report::default()
                    },
                );
            })
            .unwrap();
        let output = output(&terminal);

        assert!(output.contains("No actionable hotspot"));
        assert!(output.contains("Evidence limit"));
        assert!(output.contains("25.0% overwritten"));
    }

    #[test]
    fn responsive_findings_render_every_visible_field_in_column_order() {
        let report = Report {
            findings: vec![finding(Severity::High, FindingKind::Allocation, "allocation")],
            ..Report::default()
        };
        let view = HotspotViewState {
            selected: 0,
            sort: HotspotSort::Finding,
            descending: false,
        };
        let findings = sorted_findings(&report, view);
        for (width, expected, absent) in [
            (
                100,
                vec![
                    "Severity",
                    "Category",
                    "Finding",
                    "Location",
                    "High",
                    "Allocation",
                    "allocation",
                    "src/allocation.rs:1:1",
                ],
                vec![],
            ),
            (
                76,
                vec![
                    "Severity",
                    "Category",
                    "Finding",
                    "Location",
                    "High",
                    "Allocation",
                    "allocation",
                    "src/allocation.rs:",
                ],
                vec![],
            ),
            (
                75,
                vec!["Severity", "Category", "Finding", "High", "Allocation", "allocation"],
                vec!["Location", "src/allocation.rs:1:1"],
            ),
            (
                60,
                vec!["Severity", "Category", "Finding", "High", "Allocation", "allocation"],
                vec!["Location", "src/allocation.rs:1:1"],
            ),
            (
                52,
                vec!["Severity", "Category", "Finding", "High", "Allocation", "allocation"],
                vec!["Location", "src/allocation.rs:1:1"],
            ),
            (
                51,
                vec!["Severity", "Finding", "High", "allocation"],
                vec!["Category", "Location", "Allocation", "src/allocation.rs:1:1"],
            ),
            (
                45,
                vec!["Severity", "Finding", "High", "allocation"],
                vec!["Category", "Location", "Allocation", "src/allocation.rs:1:1"],
            ),
        ] {
            let mut terminal = Terminal::new(TestBackend::new(width, 8)).unwrap();
            terminal
                .draw(|frame| {
                    draw_findings(frame, &MouseRows::default(), frame.area(), &report, &findings, view);
                })
                .unwrap();
            let rendered = output(&terminal);
            if let Some(expected_fingerprint) = match width {
                100 => Some(2_169_857_546_676_228_795),
                60 => Some(17_505_124_583_559_742_176),
                45 => Some(13_431_825_627_986_897_240),
                _ => None,
            } {
                assert_eq!(fingerprint(&rendered), expected_fingerprint, "width {width}");
            }
            let mut previous = 0;
            for value in expected {
                let position = rendered
                    .find(value)
                    .unwrap_or_else(|| panic!("{value} missing at width {width}: {rendered}"));
                assert!(position >= previous, "{value} rendered out of order at width {width}");
                previous = position;
            }
            for value in absent {
                assert!(!rendered.contains(value), "{value} should be hidden at width {width}");
            }
        }
    }

    #[test]
    fn findings_scroll_to_the_selection_and_register_only_rendered_rows() {
        let report = Report {
            findings: ["a", "b", "c", "d", "e", "f"]
                .into_iter()
                .map(|title| finding(Severity::Medium, FindingKind::Contention, title))
                .collect(),
            ..Report::default()
        };
        let view = HotspotViewState {
            selected: usize::MAX,
            sort: HotspotSort::Finding,
            descending: false,
        };
        let findings = sorted_findings(&report, view);
        let mouse = MouseRows::default();
        let mut terminal = Terminal::new(TestBackend::new(80, 6)).unwrap();
        terminal
            .draw(|frame| {
                mouse.begin(frame.area());
                draw_findings(frame, &mouse, frame.area(), &report, &findings, view);
            })
            .unwrap();
        let rendered = output(&terminal);
        for title in ["src/d.rs", "src/e.rs", "src/f.rs"] {
            assert!(rendered.contains(title), "{title} missing: {rendered}");
        }
        for title in ["src/a.rs", "src/b.rs", "src/c.rs"] {
            assert!(!rendered.contains(title), "{title} should be above the viewport: {rendered}");
        }
        let area = terminal.backend().buffer().area;
        assert_eq!(mouse.at(area, 1, 2), Some((ListTarget::HotspotFindings, 3)));
        assert_eq!(mouse.at(area, 1, 3), Some((ListTarget::HotspotFindings, 4)));
        assert_eq!(mouse.at(area, 1, 4), Some((ListTarget::HotspotFindings, 5)));
        assert_eq!(mouse.at(area, 1, 5), None);

        let short_report = Report {
            findings: vec![
                finding(Severity::Medium, FindingKind::Contention, "a"),
                finding(Severity::Medium, FindingKind::Contention, "b"),
            ],
            ..Report::default()
        };
        let short_findings = sorted_findings(&short_report, view);
        terminal
            .draw(|frame| {
                mouse.begin(frame.area());
                draw_findings(frame, &mouse, frame.area(), &short_report, &short_findings, view);
            })
            .unwrap();
        assert_eq!(mouse.at(area, 1, 2), Some((ListTarget::HotspotFindings, 0)));
        assert_eq!(mouse.at(area, 1, 3), Some((ListTarget::HotspotFindings, 1)));
        assert_eq!(mouse.at(area, 1, 4), None);
    }

    #[test]
    fn finding_cells_keep_severity_and_selection_styles_separate() {
        let report = Report {
            findings: vec![
                finding(Severity::High, FindingKind::Allocation, "allocation"),
                finding(Severity::Medium, FindingKind::Contention, "contention"),
            ],
            ..Report::default()
        };
        let view = HotspotViewState {
            selected: 1,
            sort: HotspotSort::Finding,
            descending: false,
        };
        let findings = sorted_findings(&report, view);
        let mut terminal = Terminal::new(TestBackend::new(80, 6)).unwrap();
        terminal
            .draw(|frame| {
                draw_findings(frame, &MouseRows::default(), frame.area(), &report, &findings, view);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(1, 2)].style().fg, Some(Color::LightRed));
        assert_eq!(buffer[(11, 2)].style().fg, Some(Color::Reset));
        let selected = table_ui::selection_style(true);
        assert_eq!((buffer[(1, 3)].style().fg, buffer[(1, 3)].style().bg), (selected.fg, selected.bg));
    }

    #[test]
    fn finding_details_render_complete_evidence_in_reading_order() {
        let finding = finding(Severity::Medium, FindingKind::Contention, "mutex");
        let report = Report {
            findings: vec![finding.clone()],
            capture_warning: Some("warning text".into()),
            omitted: 0,
        };
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal
            .draw(|frame| draw_details(frame, frame.area(), Some(&finding), &report))
            .unwrap();
        let rendered = output(&terminal);
        assert_eq!(fingerprint(&rendered), 7_502_924_593_282_068_675);
        let expected = [
            "Medium",
            "Contention",
            "mutex",
            "src/mutex.rs:1:1",
            "mutex evidence",
            "Why it matters",
            "mutex explanation",
            "Next step",
            "mutex instruction",
            "Evidence limit",
            "warning text",
        ];
        let mut previous = 0;
        for value in expected {
            let position = rendered.find(value).unwrap_or_else(|| panic!("{value} missing: {rendered}"));
            assert!(position >= previous, "{value} rendered out of order");
            previous = position;
        }
        assert_eq!(severity_style(&Severity::High).fg, Some(Color::LightRed));
        assert_eq!(severity_style(&Severity::Medium).fg, Some(Color::Yellow));
    }

    #[test]
    fn finding_details_preserve_leading_whitespace_and_nonempty_style() {
        let mut finding = finding(Severity::Medium, FindingKind::Contention, "mutex");
        finding.explanation = "  indented explanation that wraps onto another line".into();
        let report = Report {
            findings: vec![finding.clone()],
            ..Report::default()
        };
        let mut terminal = Terminal::new(TestBackend::new(32, 18)).unwrap();
        terminal
            .draw(|frame| draw_details(frame, frame.area(), Some(&finding), &report))
            .unwrap();
        let rendered_rows = rows(&terminal);
        assert!(
            rendered_rows.iter().any(|row| row.starts_with("│  indented explanation")),
            "{rendered_rows:#?}"
        );
        assert_eq!(terminal.backend().buffer()[(0, 0)].style().fg, Some(Color::Reset));

        terminal
            .draw(|frame| draw_details(frame, frame.area(), None, &Report::default()))
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(0, 0)].style().fg, Some(Color::DarkGray));
    }

    #[test]
    fn omitted_and_unavailable_reports_have_distinct_messages() {
        let report = Report {
            omitted: 3,
            ..Report::default()
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 16)).unwrap();
        terminal
            .draw(|frame| {
                let [top, bottom] = ratatui::layout::Layout::vertical([Constraint::Length(8), Constraint::Length(8)]).areas(frame.area());
                draw_findings(
                    frame,
                    &MouseRows::default(),
                    top,
                    &report,
                    &[],
                    HotspotViewState {
                        selected: 0,
                        sort: HotspotSort::Severity,
                        descending: true,
                    },
                );
                draw_details(frame, bottom, None, &report);
            })
            .unwrap();
        let rendered = output(&terminal);
        assert_eq!(fingerprint(&rendered), 14_406_502_671_242_246_636);
        assert!(rendered.contains("3 hidden by limits"));
        assert!(rendered.contains("Report li"));
        assert!(rendered.contains("Increase the report limits"));

        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|frame| {
                let [left, right] =
                    ratatui::layout::Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(frame.area());
                draw(
                    frame,
                    &MouseRows::default(),
                    [left, right],
                    None,
                    Some("snapshot unavailable"),
                    HotspotViewState {
                        selected: 0,
                        sort: HotspotSort::Severity,
                        descending: true,
                    },
                );
            })
            .unwrap();
        let rendered = output(&terminal);
        assert_eq!(fingerprint(&rendered), 12_742_385_617_433_332_102);
        assert_eq!(rendered.matches("snapshot unavailable").count(), 2);
    }
}
