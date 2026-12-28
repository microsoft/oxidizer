// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared snapshot and symbol fixture builders for integration tests.

#![allow(dead_code, reason = "each integration test binary uses a subset of these helpers")]
#![expect(clippy::unwrap_used, reason = "test fixture helpers unwrap infallible test setup")]

use seismograph::recorder::event::{Address, Event};
use seismograph::recorder::thread::ThreadLog;
use seismograph::snapshot::{DecodedSnapshot, Symbol};
use seismograph_model::Model;

pub(crate) fn snapshot_from_events(events: Vec<Event>) -> DecodedSnapshot {
    let mut snapshot = DecodedSnapshot::new();
    snapshot.events.events = events;
    snapshot
}

pub(crate) fn model_from_events(events: Vec<Event>) -> Model {
    Model::from_snapshot(snapshot_from_events(events)).unwrap()
}

pub(crate) fn model_with_symbols(events: Vec<Event>, symbols: Vec<Symbol>) -> Model {
    let mut snapshot = snapshot_from_events(events);
    snapshot.symbols = symbols;
    Model::from_snapshot(snapshot).unwrap()
}

pub(crate) fn model_with_threads(threads: Vec<ThreadLog>, events: Vec<Event>) -> Model {
    let mut snapshot = snapshot_from_events(events);
    snapshot.events.threads = threads;
    Model::from_snapshot(snapshot).unwrap()
}

pub(crate) fn symbol(address: u64, name: &str) -> Symbol {
    let mut sym = Symbol::new(Address::new(address));
    sym.name = Some(name.into());
    sym
}

pub(crate) fn symbol_with_location(address: u64, name: &str, filename: &str, line: u32, column: Option<u32>) -> Symbol {
    let mut sym = symbol(address, name);
    sym.filename = Some(filename.into());
    sym.line = Some(line);
    sym.column = column;
    sym
}
