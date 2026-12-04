// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use clap::Args;
use seismograph_model::Model;
use seismograph_model::hotspot::{Analyzer, Category, Config, Report, Severity};

#[derive(Args, Debug)]
pub(crate) struct VerbArgs {
    /// Native .seismograph file to analyze.
    #[arg(value_name = "SNAPSHOT-FILE")]
    pub(crate) snapshot_file: PathBuf,
    /// JSON file with analyzer threshold and report limit overrides.
    #[arg(long, value_name = "CONFIG-FILE")]
    pub(crate) config: Option<PathBuf>,
}

pub(crate) fn verb(args: VerbArgs) -> Result<(), Box<dyn Error>> {
    run(args, &mut io::stdout().lock())
}

fn run(args: VerbArgs, output: &mut impl Write) -> Result<(), Box<dyn Error>> {
    let config = match args.config {
        Some(path) => {
            let bytes = std::fs::read(&path).map_err(|error| file_error("configuration", &path, error))?;
            serde_json::from_slice(&bytes).map_err(|error| file_error("configuration", &path, error))?
        }
        None => Config::default(),
    };
    let bytes = std::fs::read(&args.snapshot_file).map_err(|error| file_error("snapshot", &args.snapshot_file, error))?;
    let decoded = seismograph::snapshot::decode(&bytes).map_err(|error| file_error("snapshot", &args.snapshot_file, error))?;
    drop(bytes);
    analyze_snapshot(config, &args.snapshot_file, decoded, output)
}

fn analyze_snapshot(
    config: Config,
    snapshot_file: &Path,
    decoded: seismograph::snapshot::DecodedSnapshot,
    output: &mut impl Write,
) -> Result<(), Box<dyn Error>> {
    let model = Model::from_snapshot(decoded).map_err(|error| file_error("snapshot", snapshot_file, error))?;
    let report = Analyzer::new(config).analyze(&model);
    write_report(&report, output)?;
    Ok(())
}

fn file_error(kind: &str, path: &Path, error: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("{kind} file '{}': {error}", path.display()))
}

fn write_report(report: &Report, output: &mut impl Write) -> io::Result<()> {
    writeln!(output, "# Hotspot report\n")?;
    let high = report.findings.iter().filter(|finding| finding.severity == Severity::High).count();
    writeln!(
        output,
        "Findings shown: {} (high: {high}, medium: {}).",
        report.findings.len(),
        report.findings.len() - high
    )?;
    if report.omitted != 0 {
        writeln!(output, "Additional findings hidden by the report limits: {}.", report.omitted)?;
    }
    if let Some(warning) = &report.capture_warning {
        write!(output, "\n> **Capture loss:** ")?;
        write_text(output, warning)?;
        writeln!(output)?;
    }
    if report.findings.is_empty() {
        if report.omitted == 0 {
            writeln!(
                output,
                "\nNo retained evidence met the thresholds. This does not rule out performance problems."
            )?;
        } else {
            writeln!(
                output,
                "\nIncrease the report or category limits to see the findings that met the thresholds."
            )?;
        }
    }
    for (index, finding) in report.findings.iter().enumerate() {
        write!(output, "\n## {}. ", index + 1)?;
        write_text(output, &finding.title)?;
        let category = finding.kind.category();
        let site = match category {
            Category::AsyncRuntime | Category::BlockingRuntime => "Task origin",
            Category::Cache => "Tier",
            Category::Io => "Resource",
            _ => "Location",
        };
        write!(output, "\n\n**{} · {}**\n\n- {site}: ", finding.severity.label(), category.label())?;
        write_location(output, &finding.location)?;
        writeln!(output)?;
        for (label, text) in [
            ("Observed", finding.evidence.as_str()),
            ("Why it matters", finding.explanation.as_str()),
            ("Next step", finding.next_step.as_str()),
        ] {
            write!(output, "- {label}: ")?;
            write_text(output, text)?;
            writeln!(output)?;
        }
    }
    output.flush()
}

// A code span preserves Windows paths and Rust symbols without Markdown escapes.
fn write_location(output: &mut impl Write, location: &str) -> io::Result<()> {
    // str::split always yields at least one segment, including for the empty string.
    // #[gamma::skip(literal.int_increment, reason = "The max iterator is never empty because str::split always yields at least one segment, so unwrap_or is unreachable.")]
    let longest = location.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    let padding = if location.starts_with('`') || location.ends_with('`') {
        " "
    } else {
        ""
    };
    write!(output, "{fence}{padding}{}{padding}{fence}", location.replace(['\r', '\n'], " "))
}

fn write_text(output: &mut impl Write, text: &str) -> io::Result<()> {
    for character in text.chars() {
        match character {
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '|' => write!(output, "\\{character}")?,
            '\r' | '\n' => write!(output, " ")?,
            _ => write!(output, "{character}")?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::snapshot::DecodedSnapshot;
    use seismograph_model::hotspot::{Finding, FindingKind};

    use super::*;

    fn markdown(report: &Report) -> String {
        let mut output = Vec::new();
        write_report(report, &mut output).unwrap();
        String::from_utf8(output).unwrap()
    }

    #[test]
    fn partial_configuration_changes_findings_and_preserves_other_defaults() {
        let model = Model::from_snapshot({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.total_events = 2;
                value.lost_events = 1;
                value.events = vec![
                    Event::new(
                        ThreadId::new(1),
                        EventSequence::new(1),
                        EventKind::MutexContention,
                        EventPayload::Object(ObjectId::new(1)),
                    )
                    .timestamp(EventTimestamp::from_ticks(1))
                    .call_stack(vec![Address::new(1)]),
                ];
                value
            };
            value
        })
        .unwrap();
        let default_report = Analyzer::default().analyze(&model);
        insta::assert_snapshot!("hotspot_empty", markdown(&default_report));
        let config = serde_json::from_slice(br#"{"contention_events": 1}"#).unwrap();
        let report = Analyzer::new(config).analyze(&model);
        insta::assert_snapshot!("hotspot_contention", markdown(&report));
        let config = serde_json::from_slice(br#"{"contention_events": 1, "max_findings": 0}"#).unwrap();
        insta::assert_snapshot!("hotspot_capped", markdown(&Analyzer::new(config).analyze(&model)));
    }

    #[test]
    fn report_preserves_finding_order_details_and_escapes_snapshot_text() {
        let finding = Finding {
            severity: Severity::High,
            kind: FindingKind::LongAsyncPoll,
            title: "Slow <task>\n# injected".into(),
            evidence: "3 polls * 10 ms".into(),
            location: "C:\\src\\my_task.rs:42 [task] `generated`\n# next".into(),
            explanation: "Work delays `other` tasks.".into(),
            next_step: "Reduce the measured work.".into(),
            score: 100,
            source: None,
        };
        let mut second = finding.clone();
        second.title = "Second finding".into();
        let output = markdown(&Report {
            findings: vec![finding, second],
            omitted: 0,
            capture_warning: Some("Lost <events>".into()),
        });
        insta::assert_snapshot!("hotspot_markdown_escaping", output);
    }

    #[test]
    fn report_propagates_output_errors() {
        let mut output = io::Cursor::new([0_u8; 8]);
        insta::assert_debug_snapshot!(write_report(&Report::default(), &mut output).unwrap_err().kind(), @"WriteZero");
    }

    struct CountingWriter {
        writes: usize,
        fail_at: Option<usize>,
    }

    impl Write for CountingWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.fail_at == Some(self.writes) {
                return Err(io::Error::other("scripted write failure"));
            }
            self.writes += 1;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn detailed_report() -> Report {
        let finding = |kind, title: &str| Finding {
            severity: Severity::High,
            kind,
            title: title.into(),
            evidence: "observed".into(),
            location: "`edge`".into(),
            explanation: "matters".into(),
            next_step: "act".into(),
            score: 1,
            source: None,
        };
        Report {
            findings: vec![
                finding(FindingKind::CacheErrors, "Cache finding"),
                finding(FindingKind::IoFailures, "I/O finding"),
            ],
            omitted: 2,
            capture_warning: Some("events lost".into()),
        }
    }

    #[test]
    fn every_report_write_error_is_returned_without_panicking() {
        fn assert_failures(report: &Report) {
            let mut complete = CountingWriter { writes: 0, fail_at: None };
            write_report(report, &mut complete).unwrap();
            assert!(complete.writes > 2);

            for fail_at in 0..complete.writes {
                let mut output = CountingWriter {
                    writes: 0,
                    fail_at: Some(fail_at),
                };
                let error = write_report(report, &mut output).unwrap_err();
                assert_eq!(error.to_string(), "scripted write failure", "write {fail_at}");
            }
        }

        assert_failures(&detailed_report());
        assert_failures(&Report::default());
        assert_failures(&Report {
            omitted: 1,
            ..Report::default()
        });
    }

    #[test]
    fn every_text_escape_write_error_is_returned_without_panicking() {
        let text = "\\\nA";
        let mut complete = CountingWriter { writes: 0, fail_at: None };
        write_text(&mut complete, text).unwrap();
        assert!(complete.writes >= 3);

        for fail_at in 0..complete.writes {
            let mut output = CountingWriter {
                writes: 0,
                fail_at: Some(fail_at),
            };
            let error = write_text(&mut output, text).unwrap_err();
            assert_eq!(error.to_string(), "scripted write failure", "write {fail_at}");
        }
    }

    #[test]
    fn report_uses_domain_specific_location_labels() {
        let output = markdown(&detailed_report());

        assert!(output.contains("**High · Cache**\n\n- Tier:"));
        assert!(output.contains("**High · I/O**\n\n- Resource:"));
    }

    #[test]
    fn location_code_spans_handle_edge_and_embedded_backticks() {
        let render = |location| {
            let mut output = Vec::new();
            write_location(&mut output, location).unwrap();
            String::from_utf8(output).unwrap()
        };

        assert_eq!(render("plain"), "`plain`");
        assert_eq!(render("`edge"), "`` `edge ``");
        assert_eq!(render("edge`"), "`` edge` ``");
        assert_eq!(render("a``b"), "```a``b```");
        assert_eq!(render("line\r\nbreak"), "`line  break`");
    }

    fn test_directory(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("hotspot-{name}-{}", std::process::id()))
    }

    #[test]
    fn hotspot_file_and_configuration_errors_include_kind_and_path() {
        let directory = test_directory("errors");
        fs::create_dir_all(&directory).unwrap();
        let snapshot = directory.join("capture.seismograph");
        let configuration = directory.join("thresholds.json");

        let missing_configuration = run(
            VerbArgs {
                snapshot_file: snapshot.clone(),
                config: Some(configuration.clone()),
            },
            &mut Vec::new(),
        )
        .unwrap_err()
        .to_string();
        assert!(missing_configuration.contains("configuration file"));
        assert!(missing_configuration.contains(&configuration.display().to_string()));

        fs::write(&configuration, b"{invalid").unwrap();
        let invalid_configuration = run(
            VerbArgs {
                snapshot_file: snapshot.clone(),
                config: Some(configuration.clone()),
            },
            &mut Vec::new(),
        )
        .unwrap_err()
        .to_string();
        assert!(invalid_configuration.contains("configuration file"));
        assert!(invalid_configuration.contains(&configuration.display().to_string()));

        fs::write(&configuration, b"{}").unwrap();
        let missing_snapshot = run(
            VerbArgs {
                snapshot_file: snapshot.clone(),
                config: Some(configuration),
            },
            &mut Vec::new(),
        )
        .unwrap_err()
        .to_string();
        assert!(missing_snapshot.contains("snapshot file"));
        assert!(missing_snapshot.contains(&snapshot.display().to_string()));

        fs::write(&snapshot, b"not a snapshot").unwrap();
        let invalid_snapshot = run(
            VerbArgs {
                snapshot_file: snapshot.clone(),
                config: None,
            },
            &mut Vec::new(),
        )
        .unwrap_err()
        .to_string();
        assert!(invalid_snapshot.contains("snapshot file"));
        assert!(invalid_snapshot.contains(&snapshot.display().to_string()));

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn verb_returns_file_errors_instead_of_reporting_success() {
        let missing = test_directory("missing").join("capture.seismograph");
        let error = verb(VerbArgs {
            snapshot_file: missing.clone(),
            config: None,
        })
        .unwrap_err()
        .to_string();

        assert!(error.contains("snapshot file"));
        assert!(error.contains(&missing.display().to_string()));
    }

    #[test]
    fn model_and_report_errors_keep_snapshot_context_and_propagate() {
        let snapshot = Path::new("capture.seismograph");
        let invalid = {
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.events = vec![
                    Event::new(
                        ThreadId::new(1),
                        EventSequence::new(1),
                        EventKind::IoReadFinished,
                        EventPayload::Object(ObjectId::new(1)),
                    )
                    .timestamp(EventTimestamp::from_ticks(1)),
                ];
                value
            };
            value
        };
        let error = analyze_snapshot(Config::default(), snapshot, invalid, &mut Vec::new())
            .unwrap_err()
            .to_string();
        assert!(error.contains("snapshot file 'capture.seismograph'"), "{error}");
        assert!(error.contains("retained I/O event does not contain an I/O payload"), "{error}");

        let mut output = CountingWriter {
            writes: 0,
            fail_at: Some(0),
        };
        let error = analyze_snapshot(Config::default(), snapshot, DecodedSnapshot::default(), &mut output).unwrap_err();
        assert_eq!(error.to_string(), "scripted write failure");
    }
}
