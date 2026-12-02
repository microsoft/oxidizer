// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;

use seismograph::recorder::event::Address;
use seismograph::snapshot::Symbol;

#[derive(Clone, Copy)]
pub(super) enum StackKind {
    Allocation,
    Contention,
}

pub(super) struct Frames<'a> {
    symbols: HashMap<Address, &'a Symbol>,
    duplicate_files: HashMap<&'a str, usize>,
}

impl<'a> Frames<'a> {
    pub(super) fn new(symbols: &'a [Symbol]) -> Self {
        let files = symbols
            .iter()
            .filter_map(|symbol| symbol.filename.as_deref())
            .collect::<BTreeSet<_>>();
        let mut by_label = HashMap::<&str, Vec<&str>>::new();
        for file in files {
            by_label.entry(display_path(file)).or_default().push(file);
        }
        let duplicate_files = by_label
            .into_values()
            .filter(|files| files.len() > 1)
            .flat_map(|files| files.into_iter().enumerate().map(|(index, file)| (file, index + 1)))
            .collect();
        Self {
            symbols: symbols.iter().map(|symbol| (symbol.address, symbol)).collect(),
            duplicate_files,
        }
    }

    pub(super) fn application(&self, stack: &[Address], kind: StackKind) -> Option<String> {
        stack.iter().find_map(|address| {
            let symbol = self.symbols.get(address)?;
            let name = symbol.name.as_deref().unwrap_or_default();
            let file = symbol.filename.as_deref().unwrap_or_default();
            if (name.is_empty() && file.is_empty()) || internal(name, file, kind) {
                return None;
            }
            if file.is_empty() {
                return Some(name.to_owned());
            }
            let label = display_path(file);
            let mut location = symbol.line.map_or_else(|| label.to_owned(), |line| format!("{label}:{line}"));
            if label != file
                && let Some(number) = self.duplicate_files.get(file)
            {
                write!(location, " [source {number}]").expect("formatting into a String cannot fail");
            }
            Some(if name.is_empty() {
                location
            } else {
                format!("{name} ({location})")
            })
        })
    }
}

// Only retain directories when they form a Cargo workspace source path.
fn display_path(file: &str) -> &str {
    if !file.starts_with(['/', '\\']) && file.as_bytes().get(1) != Some(&b':') {
        return file;
    }
    let basename = file.rsplit(['/', '\\', ':']).next().unwrap_or(file);
    // A network server or share can also be named "crates".
    if file.starts_with(r"\\") || file.starts_with("//") {
        return basename;
    }
    for (index, _) in file.rmatch_indices(['/', '\\']) {
        let tail = &file[index + 1..];
        let mut parts = tail.split(['/', '\\']);
        if parts.next() == Some("crates")
            && parts.next().is_some_and(|name| !name.is_empty() && name != ".." && name != ".")
            && matches!(parts.next(), Some("src" | "tests" | "examples" | "benches"))
            && parts.clone().next().is_some()
            && parts.all(|part| !matches!(part, "" | "." | ".."))
        {
            return tail;
        }
    }
    basename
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
