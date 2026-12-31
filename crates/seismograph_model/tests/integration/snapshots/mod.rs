// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(not(miri))]
macro_rules! assert_debug_snapshot {
    ($module:literal, $name:literal, $value:expr $(,)?) => {
        // `$module` retains the former suite filename prefix. Both native and
        // Miri branches must use the same `<module>__<name>.snap` basename;
        // changing the prefix requires renaming the checked-in snapshots.
        insta::with_settings!({ prepend_module_to_snapshot => false }, {
            insta::assert_debug_snapshot!(concat!($module, "__", $name), $value);
        });
    };
}

#[cfg(not(miri))]
pub(super) use assert_debug_snapshot;

// Insta discovers the workspace with a subprocess. Compare the same snapshot in memory under Miri.
#[cfg(miri)]
macro_rules! assert_debug_snapshot {
    ($module:literal, $name:literal, $value:expr $(,)?) => {{
        // `include_str!` resolves relative to the macro invocation site (`tests/integration/*.rs`).
        let snapshot = include_str!(concat!("snapshots/", $module, "__", $name, ".snap")).replace("\r\n", "\n");
        let (_, expected) = snapshot.split_once("\n---\n").unwrap();
        assert_eq!(format!("{:#?}\n", $value), expected);
    }};
}

#[cfg(miri)]
pub(super) use assert_debug_snapshot;
