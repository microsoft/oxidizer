// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph::recorder::alloc::HeapKind;
use seismograph::recorder::event::{EventClass, EventClock, EventKind};
use seismograph::recorder::io::{IoOutcome, IoResourceKind};
use seismograph_model::EnumExt;

use crate::Error;

pub(crate) fn append_catalog(connection: &duckdb::Connection) -> Result<(), Error> {
    fn append<E: EnumExt>(appender: &mut duckdb::Appender<'_>) -> Result<(), Error> {
        for code in u8::MIN..=u8::MAX {
            let Ok(value) = E::from_code(code) else {
                continue;
            };
            appender
                .append_row(duckdb::params![E::FAMILY, code, value.name()?, value.caption()?])
                .map_err(Error::database)?;
        }
        Ok(())
    }

    let mut appender = connection.appender("enum_values").map_err(Error::database)?;
    append::<EventClock>(&mut appender)?;
    append::<EventClass>(&mut appender)?;
    append::<HeapKind>(&mut appender)?;
    append::<IoResourceKind>(&mut appender)?;
    append::<IoOutcome>(&mut appender)?;
    append::<EventKind>(&mut appender)?;
    for (code, name, caption) in [
        (1_u8, "object", "Object"),
        (2, "numeric", "Numeric"),
        (3, "allocation", "Allocation"),
        (4, "runtime", "Runtime"),
        (5, "io", "I/O"),
        (6, "reallocation", "Reallocation"),
    ] {
        appender
            .append_row(duckdb::params!["payload_kind", code, name, caption])
            .map_err(Error::database)?;
    }
    appender.flush().map_err(Error::database)
}
