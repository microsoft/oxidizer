// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(not(miri))]
macro_rules! assert_debug_snapshot {
    ($module:literal, $name:literal, $value:expr $(,)?) => {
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
        let snapshot = include_str!(concat!("snapshots/", $module, "__", $name, ".snap")).replace("\r\n", "\n");
        let (_, expected) = snapshot.split_once("\n---\n").unwrap();
        assert_eq!(format!("{:#?}\n", $value), expected);
    }};
}

#[cfg(miri)]
pub(super) use assert_debug_snapshot;
