// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

pub(crate) const BYTE_BOUNDARIES: &[u8] = b"\0\t\n\r\x1f !\"#$%&'()*+,-./09:;<=>?@AZ[\\]^_`az{|}~\x7f\x80\xff";

pub(crate) fn lane_bytes(length: usize, lane: usize) -> impl Iterator<Item = u8> {
    probe_bytes(length, lane, cfg!(miri))
}

pub(crate) fn lanes(length: usize) -> impl Iterator<Item = usize> {
    probe_lanes(length, cfg!(miri))
}

pub(crate) fn probe_lanes(length: usize, reduced: bool) -> impl Iterator<Item = usize> {
    let boundaries = [0, length.saturating_sub(1), 15, 16, 31, 32, 63, 64];
    (0..length).filter(move |lane| !reduced || boundaries.contains(lane))
}

pub(crate) fn probe_bytes(length: usize, lane: usize, reduced: bool) -> impl Iterator<Item = u8> {
    // Separate byte classification from lane placement under Miri. Native runs
    // retain the Cartesian product; Miri retains every byte across two blocks
    // and every lane with the byte-class and scanner-state boundaries.
    let exhaustive = !reduced || matches!(length, 16 | 32 | 33) && matches!(lane, 0 | 15 | 16 | 31 | 32);
    (u8::MIN..=u8::MAX)
        .take(if exhaustive { 256 } else { 0 })
        .chain(
            BYTE_BOUNDARIES
                .iter()
                .copied()
                .take(if exhaustive { 0 } else { BYTE_BOUNDARIES.len() }),
        )
}

pub(crate) fn case_partners(left: u8) -> impl Iterator<Item = u8> {
    let reduced = cfg!(miri);
    (u8::MIN..=u8::MAX).take(if reduced { 0 } else { 256 }).chain(
        [
            left,
            left.to_ascii_lowercase(),
            left.to_ascii_uppercase(),
            left.wrapping_add(1),
            left ^ 0x80,
        ]
        .into_iter()
        .take(if reduced { 5 } else { 0 }),
    )
}
