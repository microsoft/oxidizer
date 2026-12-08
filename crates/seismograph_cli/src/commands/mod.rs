// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

pub(crate) mod capture;
mod control;
pub(crate) mod hotspot;
pub(crate) mod list;
#[cfg(any(test, feature = "monitor"))]
pub(crate) mod monitor;
#[cfg(test)]
mod test_support;

fn terminal_text(value: &str) -> String {
    value.replace(char::is_control, " ")
}
