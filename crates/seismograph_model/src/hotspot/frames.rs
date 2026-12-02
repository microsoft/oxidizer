// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::HashMap;

use seismograph::recorder::event::Address;
use seismograph::snapshot::Symbol;

#[derive(Clone, Copy)]
pub(super) enum StackKind {
    Allocation,
    Contention,
}

pub(super) struct Frames<'a>(HashMap<Address, &'a Symbol>);

impl<'a> Frames<'a> {
    pub(super) fn new(symbols: &'a [Symbol]) -> Self {
        Self(symbols.iter().map(|symbol| (symbol.address, symbol)).collect())
    }

    pub(super) fn application(&self, stack: &[Address], kind: StackKind) -> Option<String> {
        stack.iter().find_map(|address| {
            let symbol = self.0.get(address)?;
            let name = symbol.name.as_deref().unwrap_or_default();
            let file = symbol.filename.as_deref().unwrap_or_default();
            if (name.is_empty() && file.is_empty()) || internal(name, file, kind) {
                return None;
            }
            if file.is_empty() {
                return Some(name.to_owned());
            }
            // Keep relative paths usable, but do not publish a build machine's absolute checkout path.
            let file = if file.starts_with(['/', '\\']) || file.as_bytes().get(1) == Some(&b':') {
                file.rsplit(['/', '\\']).next().unwrap_or(file)
            } else {
                file
            };
            let location = symbol.line.map_or_else(|| file.to_owned(), |line| format!("{file}:{line}"));
            Some(if name.is_empty() {
                location
            } else {
                format!("{name} ({location})")
            })
        })
    }
}

fn internal(name: &str, file: &str, kind: StackKind) -> bool {
    let name = name.trim_start_matches('<');
    let file = file.replace('\\', "/").to_ascii_lowercase();
    ["std::", "core::", "alloc::", "seismograph::", "backtrace::"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || ["/library/std/src/", "/library/core/src/", "/library/alloc/src/", "/seismograph/"]
            .iter()
            .any(|part| file.contains(part))
        || match kind {
            StackKind::Allocation => {
                name.starts_with("rallocator::")
                    || name.starts_with("seismograph_rallocator::")
                    || file.contains("/rallocator/")
                    || file.contains("/seismograph_rallocator/")
            }
            StackKind::Contention => name.starts_with("performables::") || file.contains("/performables/"),
        }
}
