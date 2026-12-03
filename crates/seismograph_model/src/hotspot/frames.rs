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
            // Reports intentionally preserve the recorded path. A capture can
            // therefore contain sensitive user or build-machine directories.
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
    // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "The array is consumed only by any(), so prefix order cannot change the boolean result.")]
    ["std::", "core::", "alloc::", "seismograph::", "backtrace::"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "The array is consumed only by any(), so path-fragment order cannot change the boolean result.")]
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

#[cfg(test)]
mod tests {
    use seismograph::recorder::event::Address;
    use seismograph::snapshot::Symbol;

    use super::{Frames, StackKind, internal};

    #[test]
    fn internal_frames_cover_runtime_names_and_cross_platform_paths() {
        for name in [
            "std::sync::lock",
            "core::task::poll",
            "alloc::alloc::alloc",
            "seismograph::record",
            "backtrace::trace",
            "<std::future::Future>::poll",
        ] {
            assert!(internal(name, "", StackKind::Contention), "{name}");
        }
        for file in [
            "/rust/library/std/src/sync.rs",
            "/rust/library/core/src/task.rs",
            "/rust/library/alloc/src/boxed.rs",
            "/repo/seismograph/src/lib.rs",
            r"C:\RUST\LIBRARY\STD\SRC\SYNC.RS",
        ] {
            assert!(internal("", file, StackKind::Contention), "{file}");
        }
        for (name, file) in [
            ("rallocator::record", ""),
            ("seismograph_rallocator::record", ""),
            ("", "/repo/rallocator/src/lib.rs"),
            ("", r"C:\repo\seismograph_rallocator\src\lib.rs"),
        ] {
            assert!(internal(name, file, StackKind::Allocation), "{name} {file}");
            assert!(!internal(name, file, StackKind::Contention), "{name} {file}");
        }
        for (name, file) in [("performables::mutex::lock", ""), ("", "/repo/performables/src/mutex.rs")] {
            assert!(internal(name, file, StackKind::Contention), "{name} {file}");
            assert!(!internal(name, file, StackKind::Allocation), "{name} {file}");
        }
        assert!(!internal("application::work", "src/work.rs", StackKind::Allocation));
    }

    #[test]
    fn application_uses_the_first_noninternal_symbol_and_formats_locations() {
        let symbols = [
            Symbol {
                address: Address::new(1),
                name: Some("std::alloc::alloc".into()),
                filename: None,
                line: None,
                column: None,
            },
            Symbol {
                address: Address::new(2),
                name: None,
                filename: None,
                line: None,
                column: None,
            },
            Symbol {
                address: Address::new(3),
                name: Some("app::work".into()),
                filename: Some("src/work.rs".into()),
                line: Some(42),
                column: None,
            },
            Symbol {
                address: Address::new(4),
                name: None,
                filename: Some("src/file_only.rs".into()),
                line: None,
                column: None,
            },
            Symbol {
                address: Address::new(5),
                name: Some("app::name_only".into()),
                filename: None,
                line: None,
                column: None,
            },
        ];
        let frames = Frames::new(&symbols);
        assert_eq!(
            frames.application(
                &[Address::new(99), Address::new(1), Address::new(2), Address::new(3)],
                StackKind::Allocation,
            ),
            Some("app::work (src/work.rs:42)".into())
        );
        assert_eq!(
            frames.application(&[Address::new(4)], StackKind::Allocation),
            Some("src/file_only.rs".into())
        );
        assert_eq!(
            frames.application(&[Address::new(5)], StackKind::Allocation),
            Some("app::name_only".into())
        );
        assert_eq!(frames.application(&[Address::new(1), Address::new(2)], StackKind::Allocation), None);
    }
}
