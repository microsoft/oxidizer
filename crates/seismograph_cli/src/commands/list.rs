// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error;
use std::io::{self, Write};

use clap::Args;
use seismograph_protocol::io::MonitorIo;

use super::{control, terminal_text};

/// Arguments for listing monitored process instances.
#[derive(Args, Clone, Copy, Debug)]
pub(crate) struct VerbArgs;

// #[gamma::skip(fn_value.ok, reason = "list injects mocked discovery and writers; native stdout and registry access are application boundaries")]
pub(crate) fn verb(_args: VerbArgs) -> Result<(), Box<dyn Error>> {
    let mut output = io::stdout().lock();
    let mut warnings = io::stderr().lock();
    list(&MonitorIo::new_native(), &mut output, &mut warnings)
}

fn list(client: &MonitorIo, output: &mut impl Write, warnings: &mut impl Write) -> Result<(), Box<dyn Error>> {
    let discovery = control::discover(client)?;
    write_listing(discovery, output, warnings)?;
    Ok(())
}

fn write_listing(discovery: control::Discovery, output: &mut impl Write, warnings: &mut impl Write) -> io::Result<()> {
    writeln!(output, "PROCESS ID\tNAME\tINSTANCE")?;
    for monitor in discovery.monitors {
        let process = monitor.descriptor;
        write_process(output, process.process_id, &process.name, process.instance.as_deref())?;
    }
    output.flush()?;
    for warning in discovery.warnings {
        writeln!(warnings, "seismograph: discovery warning: {}", terminal_text(&warning))?;
    }
    Ok(())
}

fn write_process(output: &mut impl Write, process_id: u32, name: &str, instance: Option<&str>) -> io::Result<()> {
    writeln!(
        output,
        "{process_id}\t{}\t{}",
        terminal_text(name),
        terminal_text(instance.unwrap_or(""))
    )
}

#[cfg(test)]
mod tests {
    use seismograph_protocol::io::IoOperation;

    use super::*;

    #[test]
    fn fields_cannot_add_rows_or_columns() {
        assert_eq!(terminal_text("worker\tblue\r\nnext"), "worker blue  next");
        assert_eq!(terminal_text("worker\u{1b}[2J\u{7}"), "worker [2J ");
    }

    #[test]
    fn process_rows_preserve_identity_and_escape_columns() {
        let mut output = Vec::new();
        write_process(&mut output, 42, "worker\twest", Some("blue\nnext")).unwrap();
        assert_eq!(String::from_utf8(output).unwrap(), "42\tworker west\tblue next\n");
    }

    #[test]
    fn list_propagates_discovery_and_output_failures() {
        let (io, control) = MonitorIo::new_mocked();
        control.fail_next(IoOperation::DiscoverDirectories, io::Error::other("discovery failed"));
        let mut output = Vec::new();
        let mut warnings = Vec::new();
        assert!(
            list(&io, &mut output, &mut warnings)
                .unwrap_err()
                .to_string()
                .contains("discovery failed")
        );

        let (io, _) = MonitorIo::new_mocked();
        assert_eq!(
            list(&io, &mut FailingWriter, &mut warnings).unwrap_err().to_string(),
            "write failed"
        );

        let mut output = FailingWriter;
        assert_eq!(
            write_listing(control::Discovery::default(), &mut output, &mut warnings)
                .unwrap_err()
                .to_string(),
            "write failed"
        );

        let (io, _) = MonitorIo::new_mocked();
        let (descriptor, _listener) = crate::commands::test_support::publish_monitor(&io);
        let with_monitor = control::Discovery {
            monitors: vec![control::Monitor {
                descriptor,
                recording: seismograph_protocol::message::RecordingConfiguration::default(),
            }],
            warnings: Vec::new(),
        };
        assert_eq!(
            write_listing(with_monitor, &mut FailOnSecondWrite { writes: 0 }, &mut warnings)
                .unwrap_err()
                .to_string(),
            "row write failed"
        );

        assert_eq!(
            write_process(&mut FailingWriter, 42, "worker", None).unwrap_err().to_string(),
            "write failed"
        );
        assert_eq!(
            write_listing(control::Discovery::default(), &mut FlushFailingWriter, &mut warnings)
                .unwrap_err()
                .to_string(),
            "flush failed"
        );

        let discovery = control::Discovery {
            warnings: vec!["invalid monitor".into()],
            ..control::Discovery::default()
        };
        assert_eq!(
            write_listing(discovery, &mut Vec::new(), &mut FailingWriter)
                .unwrap_err()
                .to_string(),
            "write failed"
        );
    }

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("write failed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("flush failed"))
        }
    }

    struct FlushFailingWriter;

    impl Write for FlushFailingWriter {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("flush failed"))
        }
    }

    struct FailOnSecondWrite {
        writes: usize,
    }

    impl Write for FailOnSecondWrite {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            if self.writes > 1 {
                Err(io::Error::other("row write failed"))
            } else {
                Ok(buffer.len())
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
}
