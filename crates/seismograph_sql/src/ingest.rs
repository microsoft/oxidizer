// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

mod events;
mod frames;

use duckdb::{Appender, Connection, params};
use seismograph::recorder::event::EventClass;
use seismograph::recorder::{Policies, Policy};
use seismograph_model::Model;

use crate::{Error, names, storage};

pub(crate) fn model(connection: &mut Connection, model: &Model) -> Result<(), Error> {
    storage::transaction(connection, |connection| {
        ensure_empty(connection)?;
        let capture = model.capture();
        let event_summary = capture.events().summary();
        let total_events = event_summary
            .reported
            .ok_or_else(|| Error::message("model capture is missing source event totals"))?;
        let lost_events = event_summary
            .lost
            .ok_or_else(|| Error::message("model capture is missing source lost-event totals"))?;
        connection
            .execute(
                "INSERT INTO snapshot VALUES (?, ?, ?, ?, ?)",
                params![
                    capture.capture_duration_nanos(),
                    names::clock(capture.clock())?,
                    capture.clock().ticks_per_second(),
                    total_events,
                    lost_events,
                ],
            )
            .map_err(Error::database)?;
        append_policies(connection, capture.recording())?;
        append(connection, "threads", |appender| {
            for thread in capture.thread_logs() {
                appender
                    .append_row(params![
                        thread.thread_id.get(),
                        thread.name,
                        thread.total_events,
                        thread.lost_events
                    ])
                    .map_err(Error::database)?;
            }
            Ok(())
        })?;
        let stacks = events::append(connection, capture.events())?;
        frames::append(connection, stacks)?;
        append(connection, "symbols", |appender| {
            for symbol in capture.symbols() {
                appender
                    .append_row(params![
                        symbol.address.get(),
                        symbol.name,
                        symbol.filename,
                        symbol.line,
                        symbol.column
                    ])
                    .map_err(Error::database)?;
            }
            Ok(())
        })?;
        append(connection, "sources", |appender| {
            for source in capture.sources() {
                appender
                    .append_row(params![source.id.get(), source.name, source.schema_version, source.data])
                    .map_err(Error::database)?;
            }
            Ok(())
        })?;
        crate::enums::append_catalog(connection)?;
        connection
            .execute_batch(include_str!("indexes.sql"))
            .map_err(|source| Error::caused("failed to create query indexes", source))?;
        Ok(())
    })
}

fn ensure_empty(connection: &Connection) -> Result<(), Error> {
    let imported: bool = connection
        .query_row("SELECT EXISTS(SELECT 1 FROM snapshot)", [], |row| row.get(0))
        .map_err(Error::database)?;
    if imported {
        return Err(Error::message("database already contains a snapshot"));
    }
    Ok(())
}

fn append_policies(connection: &Connection, policies: Policies) -> Result<(), Error> {
    let mut appender = connection.appender("recording_policies").map_err(Error::database)?;
    for (class, policy) in [
        (EventClass::Allocation, policies.allocations),
        (EventClass::General, policies.general_events),
        (EventClass::ArcDereference, policies.arc_dereferences),
        (EventClass::RuntimeTask, policies.runtime_tasks),
        (EventClass::Io, policies.io),
        (EventClass::Cache, policies.cache),
    ] {
        append_policy(&mut appender, class, policy)?;
    }
    appender
        .flush()
        .map_err(|source| Error::caused("failed to flush recording policies", source))
}

fn append_policy(appender: &mut Appender<'_>, class: EventClass, policy: Policy) -> Result<(), Error> {
    appender
        .append_row(params![
            names::class(class)?,
            policy.enabled,
            policy.capture_backtraces,
            u64::try_from(policy.event_sampling.get())
                .map_err(|source| Error::caused("event sampling denominator exceeds 64 bits", source))?,
        ])
        .map_err(Error::database)
}

fn append(connection: &Connection, table: &str, action: impl FnOnce(&mut Appender<'_>) -> Result<(), Error>) -> Result<(), Error> {
    let mut appender = connection.appender(table).map_err(Error::database)?;
    action(&mut appender)?;
    appender
        .flush()
        .map_err(|source| Error::caused(format!("failed to flush {table}"), source))
}

fn index(index: usize) -> Result<u64, Error> {
    u64::try_from(index).map_err(|source| Error::caused("snapshot index exceeds 64 bits", source))
}
