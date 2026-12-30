// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

pub(super) const BYTE_BOUNDARIES: &[u8] = b"\0\t\n\r\x1f !\"#$%&'()*+,-./09:;<=>?@AZ[\\]^_`az{|}~\x7f\x80\xff";
const EXHAUSTIVE_BYTE_LANES: &[usize] = &[0, 15, 16, 31, 32];
const EXTRA_SAMPLE_LANES: &[usize] = &[63, 64];

/// Iterates bytes for one lane, using exhaustive native coverage.
///
/// Under Miri, this samples representative byte classes, while selected lane
/// and length pairs retain exhaustive coverage through `probe_bytes`.
pub fn lane_bytes(length: usize, lane: usize) -> impl Iterator<Item = u8> {
    probe_bytes(length, lane, reduce_miri_probes())
}

/// Iterates lanes, using exhaustive native coverage.
///
/// Under Miri, this samples representative transitions through
/// `probe_lanes` rather than visiting every lane.
pub fn lanes(length: usize) -> impl Iterator<Item = usize> {
    probe_lanes(length, reduce_miri_probes())
}

#[must_use]
pub(super) const fn reduce_miri_probes() -> bool {
    cfg!(miri)
}

/// Selects every lane unless `reduced` requests representative transitions.
pub(super) fn probe_lanes(length: usize, reduced: bool) -> impl Iterator<Item = usize> {
    // Keep the first and final lanes, both sides of one- and two-vector
    // boundaries, and the 64-byte boundary used by the longer overlap cases.
    let final_lane = length.saturating_sub(1);
    (0..length)
        .filter(move |lane| !reduced || *lane == final_lane || EXHAUSTIVE_BYTE_LANES.contains(lane) || EXTRA_SAMPLE_LANES.contains(lane))
}

pub(super) fn probe_bytes(length: usize, lane: usize, reduced: bool) -> impl Iterator<Item = u8> {
    // Separate byte classification from lane placement under Miri. Native runs
    // retain the Cartesian product; Miri retains every byte across two blocks
    // and every lane with the byte-class and scanner-state boundaries.
    let exhaustive = !reduced || matches!(length, 16 | 32 | 33) && EXHAUSTIVE_BYTE_LANES.contains(&lane);
    (u8::MIN..=u8::MAX)
        .take(if exhaustive { 256 } else { 0 })
        .chain(
            BYTE_BOUNDARIES
                .iter()
                .copied()
                .take(if exhaustive { 0 } else { BYTE_BOUNDARIES.len() }),
        )
}

/// Iterates candidate partners for case-insensitive byte comparisons.
pub fn case_partners(left: u8) -> impl Iterator<Item = u8> {
    let reduced = reduce_miri_probes();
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
