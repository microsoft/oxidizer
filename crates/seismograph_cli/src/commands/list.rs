// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error;
use std::io::{self, Write};

use clap::Args;
use seismograph_model::recording::Client;

/// Arguments for listing monitored process instances.
#[derive(Args, Clone, Copy, Debug)]
pub(crate) struct VerbArgs;

pub(crate) fn verb(_args: VerbArgs) -> Result<(), Box<dyn Error>> {
    let discovery = Client::new().discover()?;
    let mut output = io::stdout().lock();
    writeln!(output, "PROCESS ID\tNAME\tINSTANCE")?;
    for process in discovery.processes() {
        writeln!(
            output,
            "{}\t{}\t{}",
            process.process_id(),
            field(process.name()),
            field(process.instance().unwrap_or(""))
        )?;
    }
    output.flush()?;
    for warning in discovery.warnings() {
        eprintln!("seismograph: discovery warning: {warning}");
    }
    Ok(())
}

fn field(value: &str) -> String {
    value.replace(['\t', '\r', '\n'], " ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn fields_cannot_add_rows_or_columns() {
        assert_eq!(super::field("worker\tblue\r\nnext"), "worker blue  next");
    }
}
