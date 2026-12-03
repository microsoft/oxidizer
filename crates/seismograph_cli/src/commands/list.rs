// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error;
use std::io::{self, Write};

use clap::Args;
use seismograph_model::recording::Client;

/// Arguments for listing monitored process instances.
#[derive(Args, Clone, Copy, Debug)]
pub(crate) struct VerbArgs;

// #[gamma::skip(fn_value.ok, reason = "list injects mocked discovery and writers; native stdout and registry access are application boundaries")]
pub(crate) fn verb(_args: VerbArgs) -> Result<(), Box<dyn Error>> {
    let mut output = io::stdout().lock();
    let mut warnings = io::stderr().lock();
    list(&Client::new(), &mut output, &mut warnings)
}

fn list(client: &Client, output: &mut impl Write, warnings: &mut impl Write) -> Result<(), Box<dyn Error>> {
    let discovery = client.discover()?;
    writeln!(output, "PROCESS ID\tNAME\tINSTANCE")?;
    for process in discovery.processes() {
        write_process(output, process.process_id(), process.name(), process.instance())?;
    }
    output.flush()?;
    for warning in discovery.warnings() {
        writeln!(warnings, "seismograph: discovery warning: {}", field(warning))?;
    }
    Ok(())
}

fn write_process(output: &mut impl Write, process_id: u32, name: &str, instance: Option<&str>) -> io::Result<()> {
    writeln!(output, "{process_id}\t{}\t{}", field(name), field(instance.unwrap_or("")))
}

fn field(value: &str) -> String {
    value
        .chars()
        .map(|character| if character.is_control() { ' ' } else { character })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::thread;
    use std::time::Duration;

    use seismograph_protocol::discovery::Directory;
    use seismograph_protocol::io::{IoOperation, MonitorIo};
    use seismograph_protocol::message::{RecordingConfiguration, Request, Response};
    use seismograph_protocol::monitor::{InstanceId, MonitorDescriptor, MonitorEndpoint};
    use seismograph_protocol::transport::Listener;
    use seismograph_protocol::{read_request, write_response};

    use super::*;

    #[test]
    fn fields_cannot_add_rows_or_columns() {
        assert_eq!(super::field("worker\tblue\r\nnext"), "worker blue  next");
        assert_eq!(super::field("worker\u{1b}[2J\u{7}"), "worker [2J ");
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
            list(&Client::with_io(io), &mut output, &mut warnings)
                .unwrap_err()
                .to_string()
                .contains("discovery failed")
        );

        let (io, _) = MonitorIo::new_mocked();
        let mut output = FailingWriter;
        assert_eq!(
            list(&Client::with_io(io), &mut output, &mut warnings).unwrap_err().to_string(),
            "write failed"
        );

        assert_eq!(
            write_process(&mut FailingWriter, 42, "worker", None).unwrap_err().to_string(),
            "write failed"
        );
        let (io, _) = MonitorIo::new_mocked();
        assert_eq!(
            list(&Client::with_io(io), &mut FlushFailingWriter, &mut warnings)
                .unwrap_err()
                .to_string(),
            "flush failed"
        );

        let (client, descriptor, listener) = fixture();
        let worker = serve(listener, &descriptor);
        assert_eq!(
            list(&client, &mut HeaderThenFailWriter { header_done: false }, &mut warnings)
                .unwrap_err()
                .to_string(),
            "row failed"
        );
        worker.join().unwrap();

        let (io, control) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        control.put_file(
            &directory.path().join("invalid.monitor"),
            directory.owner().clone(),
            b"invalid".to_vec(),
        );
        assert_eq!(
            list(&Client::with_io(io), &mut Vec::new(), &mut FailingWriter)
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

    struct HeaderThenFailWriter {
        header_done: bool,
    }

    impl Write for HeaderThenFailWriter {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            if self.header_done {
                return Err(io::Error::other("row failed"));
            }
            self.header_done = buffer.contains(&b'\n');
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn fixture() -> (Client, MonitorDescriptor, Listener) {
        let (io, _) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        let owner = directory.owner().clone();
        let instance_id = InstanceId::from_bytes([7; 16]);
        let descriptor = MonitorDescriptor {
            name: "worker".into(),
            instance: Some("blue".into()),
            process_id: 42,
            instance_id,
            endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, 42, instance_id),
            owner,
        };
        io.publish_descriptor(&directory, &descriptor).unwrap();
        let listener = Listener::bind(&io, &descriptor).unwrap();
        (Client::with_io(io), descriptor, listener)
    }

    fn serve(listener: Listener, descriptor: &MonitorDescriptor) -> thread::JoinHandle<()> {
        let instance_id = descriptor.instance_id;
        thread::spawn(move || {
            let mut connection = listener.accept().unwrap();
            connection.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            assert_eq!(read_request(&mut connection).unwrap(), (1, Request::Hello));
            write_response(
                &mut connection,
                1,
                &Response::Hello {
                    instance_id,
                    recording: RecordingConfiguration::default(),
                },
            )
            .unwrap();
            let mut trailing = Vec::new();
            connection.read_to_end(&mut trailing).unwrap();
            assert!(trailing.is_empty());
        })
    }
}
