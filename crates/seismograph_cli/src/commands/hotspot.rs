// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use clap::Args;
use seismograph_model::Model;
use seismograph_model::hotspot::{Analyzer, Config, Report};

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
    let model = Model::from_snapshot(decoded).map_err(|error| file_error("snapshot", &args.snapshot_file, error))?;
    let report = Analyzer::new(config).analyze(&model);
    write_report(&report, &mut io::stdout().lock())?;
    Ok(())
}

fn file_error(kind: &str, path: &Path, error: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("{kind} file '{}': {error}", path.display()))
}

fn write_report(report: &Report, output: &mut impl Write) -> io::Result<()> {
    writeln!(output, "# Hotspot report\n")?;
    writeln!(
        output,
        "This report uses retained evidence. An empty report does not rule out performance problems.\n"
    )?;
    if let Some(warning) = &report.capture_warning {
        writeln!(output, "## Capture warning\n")?;
        write_text(output, warning)?;
        writeln!(output, "\n")?;
    }
    if report.findings.is_empty() {
        writeln!(output, "No actionable hotspots met the evidence thresholds.")?;
    }
    for (index, finding) in report.findings.iter().enumerate() {
        write!(output, "## {}. ", index + 1)?;
        write_text(output, &finding.title)?;
        writeln!(output, "\n")?;
        for (label, text) in [
            ("Severity", finding.severity.caption()),
            ("Category", finding.category.caption()),
            ("Location", finding.location.as_str()),
            ("Evidence", finding.evidence.as_str()),
            ("Explanation", finding.explanation.as_str()),
            ("Agent instruction", finding.agent_instruction.as_str()),
        ] {
            write!(output, "{label}: ")?;
            write_text(output, text)?;
            writeln!(output, "\n")?;
        }
    }
    output.flush()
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
    use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::snapshot::DecodedSnapshot;
    use seismograph_model::hotspot::{Category, Finding, FindingKind, Severity};

    use super::*;

    fn markdown(report: &Report) -> String {
        let mut output = Vec::new();
        write_report(report, &mut output).unwrap();
        String::from_utf8(output).unwrap()
    }

    #[test]
    fn partial_configuration_changes_findings_and_preserves_other_defaults() {
        let model = Model::from_snapshot(DecodedSnapshot {
            events: Events {
                total_events: 2,
                lost_events: 1,
                events: vec![Event {
                    thread_id: ThreadId::new(1),
                    sequence: EventSequence::new(1),
                    timestamp: EventTimestamp::from_ticks(1),
                    kind: EventKind::MutexContention,
                    payload: EventPayload::Object(ObjectId::new(1)),
                    call_stack: vec![Address::new(1)],
                }],
                ..Events::default()
            },
            ..DecodedSnapshot::default()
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
            category: Category::AsyncRuntime,
            kind: FindingKind::LongAsyncPoll,
            title: "Slow <task>\n# injected".into(),
            evidence: "3 polls * 10 ms".into(),
            location: r"C:\src\my_task.rs:42 [task]".into(),
            explanation: "Work delays `other` tasks.".into(),
            agent_instruction: "Reduce the measured work.".into(),
            score: 100,
            source: None,
        };
        let mut second = finding.clone();
        second.title = "Second finding".into();
        let output = markdown(&Report {
            findings: vec![finding, second],
            capture_warning: Some("Lost <events>".into()),
        });
        insta::assert_snapshot!("hotspot_markdown_escaping", output);
    }

    #[test]
    fn report_propagates_output_errors() {
        let mut output = io::Cursor::new([0_u8; 8]);
        insta::assert_debug_snapshot!(write_report(&Report::default(), &mut output).unwrap_err().kind(), @"WriteZero");
    }
}
