// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::HashSet;

use crate::recorder::event::{Address, Events};

/// Symbol information for one recorded instruction address.
///
/// Resolution uses the producing process and its available debug information.
/// Missing fields remain unknown. Reading a file does not resolve addresses in
/// the reader's process or require the original executable.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Symbol {
    /// Recorded return address, unchanged from the corresponding event frames.
    pub address: Address,
    /// Resolved function name, when available.
    pub name: Option<String>,
    /// Resolved source filename, when available.
    pub filename: Option<String>,
    /// Source line number, when available.
    pub line: Option<u32>,
    /// Source column number, when available.
    pub column: Option<u32>,
}

impl Symbol {
    /// Creates an unresolved symbol for a recorded address.
    #[must_use]
    pub const fn new(address: Address) -> Self {
        Self {
            address,
            name: None,
            filename: None,
            line: None,
            column: None,
        }
    }

    /// Sets the resolved function name.
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Sets the resolved source filename.
    #[must_use]
    pub fn filename(mut self, filename: impl Into<String>) -> Self {
        self.filename = Some(filename.into());
        self
    }

    /// Sets the source line number.
    #[must_use]
    pub const fn line(mut self, line: u32) -> Self {
        self.line = Some(line);
        self
    }

    /// Sets the source column number.
    #[must_use]
    pub const fn column(mut self, column: u32) -> Self {
        self.column = Some(column);
        self
    }
}

pub(super) fn capture(events: &Events, mut resolve: impl FnMut(&mut Symbol)) -> Vec<Symbol> {
    let addresses = events
        .events
        .iter()
        .flat_map(|event| &event.call_stack)
        .copied()
        .filter(|address| address.get() != 0)
        .collect::<HashSet<_>>();
    let mut addresses = addresses.into_iter().collect::<Vec<_>>();
    addresses.sort_unstable();
    addresses
        .into_iter()
        .map(|address| {
            let mut symbol = Symbol {
                address,
                name: None,
                filename: None,
                line: None,
                column: None,
            };
            resolve(&mut symbol);
            symbol
        })
        .collect()
}

#[cfg(any(not(miri), test))]
pub(super) struct ResolvedSymbol<'a> {
    pub(super) name: Option<backtrace::SymbolName<'a>>,
    pub(super) filename: Option<&'a std::path::Path>,
    pub(super) line: Option<u32>,
    pub(super) column: Option<u32>,
}

#[cfg(any(not(miri), test))]
pub(super) fn resolve_native(lookup: &mut Symbol) {
    // Defaulting a unit result after the call preserves all of its effects.
    // #[gamma::skip(call_result.default)]
    resolve(lookup, |address, visit| {
        backtrace::resolve(address, |symbol| {
            visit(ResolvedSymbol {
                name: symbol.name(),
                filename: symbol.filename(),
                line: symbol.lineno(),
                column: symbol.colno(),
            });
        });
    });
}

#[cfg(any(not(miri), test))]
pub(super) fn resolve(lookup: &mut Symbol, resolve_address: impl FnOnce(*mut std::ffi::c_void, &mut dyn FnMut(ResolvedSymbol<'_>))) {
    let address = usize::try_from(crate::recorder::symbol_lookup_address(lookup.address).get())
        .expect("native frame addresses originate from pointer-width addresses in this process");
    resolve_address(std::ptr::with_exposed_provenance_mut::<std::ffi::c_void>(address), &mut |symbol| {
        lookup.name = lookup.name.take().or_else(|| symbol.name.map(|name| name.to_string()));
        lookup.filename = lookup
            .filename
            .take()
            .or_else(|| symbol.filename.map(|path| path.to_string_lossy().into_owned()));
        lookup.line = lookup.line.or(symbol.line);
        lookup.column = lookup.column.or(symbol.column);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::event::{Event, EventKind, EventSequence, EventTimestamp, ObjectId};
    use crate::recorder::thread::ThreadId;

    fn unresolved(address: u64) -> Symbol {
        Symbol {
            address: Address::new(address),
            name: None,
            filename: None,
            line: None,
            column: None,
        }
    }

    #[test]
    fn capture_resolves_each_distinct_nonzero_frame_once_across_event_kinds() {
        let event = |kind, stack: &[u64]| {
            Event::new(ThreadId::new(1), EventSequence::new(1), kind, ObjectId::new(1))
                .timestamp(EventTimestamp::from_ticks(1))
                .call_stack(stack.iter().copied().map(Address::new).collect())
        };
        let events = Events {
            events: vec![
                event(EventKind::ArcClone, &[32, 16, 0, 16]),
                event(EventKind::MutexAccess, &[16, 32]),
            ],
            ..Events::default()
        };
        let mut calls = Vec::new();

        let symbols = capture(&events, |lookup| {
            calls.push(lookup.address.get());
            if lookup.address == Address::new(16) {
                lookup.name = Some("application::allocate".into());
            }
        });

        assert_eq!(
            (calls, symbols),
            (
                vec![16, 32],
                vec![
                    Symbol {
                        name: Some("application::allocate".into()),
                        ..unresolved(16)
                    },
                    unresolved(32)
                ]
            )
        );
    }

    #[test]
    fn capture_without_nonzero_frames_does_not_invoke_the_resolver() {
        let symbols = capture(&Events::default(), |_| panic!("no frames require resolution"));

        assert_eq!(symbols, []);
    }

    #[test]
    fn native_resolution_uses_the_lookup_address_without_changing_frame_identity() {
        let mut lookup = unresolved(17);
        let mut calls = Vec::new();

        resolve(&mut lookup, |address, _visit| calls.push(address.addr()));

        let expected = if cfg!(windows) { 16 } else { 17 };
        assert_eq!((calls, lookup), (vec![expected], unresolved(17)));
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[cfg_attr(
        miri,
        ignore = "requires native backtrace symbol lookup for the current executable, which Miri does not support; native and cargo careful retain symbol lookup coverage"
    )]
    #[test]
    #[expect(clippy::allow_attributes, reason = "the cast lint does not fire on every supported toolchain")]
    #[allow(
        clippy::fn_to_numeric_cast_any,
        reason = "native symbol lookup needs the address of this test function"
    )]
    fn native_resolution_finds_a_function_in_the_current_binary() {
        let address = native_resolution_finds_a_function_in_the_current_binary as *const ();
        // Leave room for both Seismograph and backtrace to adjust the return address.
        let address = address.addr() as u64 + 4;
        let mut lookup = unresolved(address);

        resolve_native(&mut lookup);

        assert_eq!(lookup.address, Address::new(address));
        assert!(
            lookup
                .name
                .as_deref()
                .is_some_and(|name| name.contains("native_resolution_finds_a_function_in_the_current_binary")),
            "{lookup:?}"
        );
    }

    #[test]
    fn resolution_retains_the_first_known_value_and_fills_missing_fields() {
        let mut lookup = unresolved(17);

        resolve(&mut lookup, |_, visit| {
            visit(ResolvedSymbol {
                name: Some(backtrace::SymbolName::new(b"application::first")),
                filename: None,
                line: None,
                column: Some(7),
            });
            visit(ResolvedSymbol {
                name: Some(backtrace::SymbolName::new(b"application::second")),
                filename: Some(std::path::Path::new("producer.rs")),
                line: Some(41),
                column: Some(9),
            });
        });

        assert_eq!(
            lookup,
            Symbol {
                name: Some("application::first".into()),
                filename: Some("producer.rs".into()),
                line: Some(41),
                column: Some(7),
                ..unresolved(17)
            }
        );
    }
}
