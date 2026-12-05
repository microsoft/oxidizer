// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

/// Returns terminal dimensions and visible symbols for text-only snapshots.
///
/// Cell styles are not included. Tests for focus, color, or selection must inspect the buffer.
pub(super) fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    let area = buffer.area;
    let lines = (area.y..area.bottom())
        .map(|y| {
            (area.x..area.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{}x{}\n{lines}", area.width, area.height)
}
