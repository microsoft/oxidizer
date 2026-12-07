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

    const DEFAULT_VIEW: HotspotViewState = HotspotViewState {
        selected: 0,
        sort: HotspotSort::Severity,
        descending: true,
    };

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
        super::super::super::test_ui::buffer_text(terminal)
    }

    fn capture_with_hotspots(result: Result<Report, String>) -> Box<CapturedSnapshot> {
        let capture = crate::commands::monitor::snapshot::prepare(seismograph::snapshot::DecodedSnapshot::default()).unwrap();
        capture.hotspots.set(result).unwrap();
        capture
    }

    #[test]
    fn category_sort_uses_visible_labels_and_keeps_severity_as_the_secondary_key() {
        let capture = capture_with_hotspots(Ok(Report {
            findings: vec![
                finding(Severity::Medium, FindingKind::Contention, "contended"),
                finding(Severity::Medium, FindingKind::LongAsyncPoll, "async medium"),
                finding(Severity::High, FindingKind::LongAsyncPoll, "async high"),
            ],
            ..Report::default()
        }));
        let by_category = HotspotViewState {
            sort: HotspotSort::Category,
            descending: false,
            ..DEFAULT_VIEW
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 6)).unwrap();
        for (name, view) in [
            ("hotspots_sorted_by_severity", DEFAULT_VIEW),
            ("hotspots_sorted_by_category", by_category),
            (
                "hotspots_sorted_by_category_descending",
                HotspotViewState {
                    descending: true,
                    ..by_category
                },
            ),
        ] {
            terminal
                .draw(|frame| draw(frame, &MouseRows::default(), [frame.area(), Rect::ZERO], Some(&capture), None, view))
                .unwrap();
            insta::assert_snapshot!(name, output(&terminal));
        }
    }

    #[test]
    fn hidden_hotspots_panes_do_not_initialize_the_report() {
        let capture = crate::commands::monitor::snapshot::prepare(seismograph::snapshot::DecodedSnapshot::default()).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), [Rect::ZERO; 2], Some(&capture), None, DEFAULT_VIEW))
            .unwrap();
        assert!(capture.hotspots.get().is_none());
    }

    #[test]
    fn either_visible_pane_still_renders_when_the_other_is_hidden() {
        for (areas, name) in [
            ([Rect::new(0, 0, 80, 12), Rect::ZERO], "hotspots_unavailable_findings_only"),
            ([Rect::ZERO, Rect::new(0, 0, 80, 12)], "hotspots_unavailable_details_only"),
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
                        DEFAULT_VIEW,
                    );
                })
                .unwrap();
            insta::assert_snapshot!(name, output(&terminal));
        }
    }

    #[test]
    fn hotspot_analysis_errors_render_in_both_panes() {
        let capture = capture_with_hotspots(Err("hotspot analysis failed".into()));
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
        terminal
            .draw(|frame| {
                let [left, right] =
                    ratatui::layout::Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(frame.area());
                draw(frame, &MouseRows::default(), [left, right], Some(&capture), None, DEFAULT_VIEW);
            })
            .unwrap();
        insta::assert_snapshot!("hotspot_analysis_error", output(&terminal));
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
                        ..DEFAULT_VIEW
                    },
                );
            })
            .unwrap();
        insta::assert_snapshot!("hotspots_sorted_and_clamped", output(&terminal));
    }

    #[test]
    fn findings_and_next_step_render_with_sort_targets() {
        let report = Report {
            findings: vec![finding(Severity::High, FindingKind::Allocation, "large allocation")],
            capture_warning: Some("10.0% overwritten".into()),
            omitted: 0,
        };
        let findings = sorted_findings(&report, DEFAULT_VIEW);
        let mouse = MouseRows::default();
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
        terminal
            .draw(|frame| {
                mouse.begin(frame.area());
                let [left, right] =
                    ratatui::layout::Layout::horizontal([Constraint::Percentage(45), Constraint::Min(1)]).areas(frame.area());
                draw_findings(frame, &mouse, left, &report, &findings, DEFAULT_VIEW);
                draw_details(frame, right, findings.first().copied(), &report);
            })
            .unwrap();

        insta::assert_snapshot!("hotspot_finding_and_next_step", output(&terminal));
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
        insta::assert_snapshot!("hotspot_empty_details_with_warning", output(&terminal));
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
        for width in [100, 76, 75, 60, 52, 51, 45] {
            let mut terminal = Terminal::new(TestBackend::new(width, 8)).unwrap();
            terminal
                .draw(|frame| {
                    draw_findings(frame, &MouseRows::default(), frame.area(), &report, &findings, view);
                })
                .unwrap();
            insta::assert_snapshot!(format!("responsive_findings_{width}"), output(&terminal));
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
        insta::assert_snapshot!("hotspot_findings_scrolled", output(&terminal));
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
        insta::assert_snapshot!("hotspot_findings_short_after_scroll", output(&terminal));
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
        insta::assert_snapshot!("hotspot_finding_details", output(&terminal));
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
        insta::assert_snapshot!("hotspot_finding_details_indented", output(&terminal));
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
                draw_findings(frame, &MouseRows::default(), top, &report, &[], DEFAULT_VIEW);
                draw_details(frame, bottom, None, &report);
            })
            .unwrap();
        insta::assert_snapshot!("hotspots_omitted_by_limits", output(&terminal));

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
                    DEFAULT_VIEW,
                );
            })
            .unwrap();
        insta::assert_snapshot!("hotspots_unavailable", output(&terminal));
    }
}
