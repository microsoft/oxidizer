// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Regression contract for literal search anchor selection and short-needle
//! scan paths.
//!
//! # Standing regression contract
//!
//! `find_literal` (backing both raw-input pushdown and [`Predicate::contains`])
//! selects a SIMD candidate anchor via `rare_byte_offset` — defaulting to the
//! needle's *last* byte unless an earlier byte ranks rarer by at least
//! `RANK_MARGIN` in the static byte-frequency table — rather than always
//! anchoring on byte zero.
//!
//! The `absent_needle` group pins that invariant down over a 1 MiB haystack of
//! `'a'`: two ten-byte absent needles that end in the same rare byte (`'z'`)
//! and differ only in whether their *leading* byte is common or rare must cost
//! the same:
//!
//! - [`COMMON_LEADING`]: `b"aaaaaaaaaz"` — leading byte common in the haystack.
//! - [`RARE_LEADING`]: `b"zaaaaaaaaz"` — leading byte rare in the haystack.
//!
//! Both needles anchor on their trailing `'z'` in `rare_byte_offset`: `'z'`
//! ranks rarer than `'a'`, and in `RARE_LEADING` the leading `'z'` ties the
//! final `'z'` rather than beating it by `RANK_MARGIN`, so reverse scanning
//! keeps the trailing offset.
//!
//! As a motivating counterexample, a naive first-byte anchor turns every byte
//! of the haystack into a candidate for `COMMON_LEADING` (measured at 99.6M
//! instructions against 1.57M for `RARE_LEADING`, a 63× spread driven purely
//! by the leading byte).
//!
//! # Results
//!
//! Callgrind instruction counts for one [`Predicate::contains`] search of a
//! 1 MiB haystack.
//!
//! | Case             | Instructions | vs `rare_leading` |
//! |------------------|--------------|--------------------|
//! | `rare_leading`   |      262,606 |                    |
//! | `common_leading` |      262,606 |              1.00× |
//!
//! # What the numbers say
//!
//! The two cases are indistinguishable, at the same count to the
//! instruction. Nothing about the search's cost depends on the needle's
//! leading byte, because the leading byte is not what selects candidates. Both
//! cases anchor on the shared trailing `'z'` — the SIMD scan for that one byte
//! across the whole haystack finds nothing, and neither case ever confirms a
//! candidate or constructs a two-way factorization.
//!
//! This suite is the standing regression guard that the two cases stay
//! indistinguishable: a search whose cost depends on the needle's leading
//! byte would separate them again.
//!
//! The `positioned_search` group covers the one-shot `find_literal` paths that
//! relationship cannot:
//! - `present_early` (offset 64) and `present_late` (64 bytes from the end of
//!   the 1 MiB input) search for 9-byte [`MATCH_NEEDLE`]. Because its sole
//!   trailing `'z'` hits on the exact match, `find_literal` confirms the slice
//!   directly on that first anchor hit and returns without building `TwoWay`.
//! - `near_hit_absent` searches an all-`'a'` 1 MiB haystack for 19-byte
//!   [`NEAR_HIT_NEEDLE`] (`b"aaaaaaaaaeaaaaaaaaa"`). Because `'e'` ranks more
//!   common than `'a'` in the static frequency table, `rare_byte_offset` keeps
//!   the anchor on the final `'a'`; the first anchor hit at offset 0 fails
//!   direct confirmation, so `find_literal` lazily constructs `TwoWay` and
//!   runs repeated candidate confirmation across the entire haystack.
//!
//! Teardown checks the exact leftmost offset (or exact absence), while each
//! path has its own instruction baseline rather than an invalid ratio between
//! unlike selectivities.
//!
//! The `short_absent` group proves short needles absent from the same 1 MiB
//! haystack, one case per search path the ten-byte needles above never reach:
//! a one-byte literal (`b"z"`), three-byte literals whose final byte is rare
//! (`b"zaz"`) or present at every offset (`b"zaa"`), a two-byte literal whose
//! byte the frequency rank rates rarer is the one at every offset (`b"ae"`),
//! and the three-byte set `find3_near` searches for while splitting fields.
//! Each scans the whole haystack, so its count divided by 1,048,576 is that
//! path's cost per byte:
//!
//! | Case                 | Instructions | Per byte |
//! |----------------------|--------------|----------|
//! | `single_byte`        |      262,533 |     0.25 |
//! | `rare_final_byte`    |      262,647 |     0.25 |
//! | `dense_final_byte`   |      262,648 |     0.25 |
//! | `common_ranked_byte` |      262,643 |     0.25 |
//! | `byte_set_near`      |      426,537 |     0.41 |
//!
//! A short needle anchors on its final byte unless a static byte-frequency
//! rank rates another of its bytes clearly rarer. `zaa` anchors on its `z`
//! and costs what the one-byte scan does; anchored on its final `a`, every
//! offset was a candidate and it cost 26,214,426, 25 per byte. `ae` is the
//! case where the rank is wrong about the data: `a` ranks rarer than `e` but
//! fills the haystack. The rank's margin keeps the anchor on `e`; without
//! it, the search anchors on `a` and costs 28,311,656.
//!
//! [`Predicate::contains`]: coseva::Predicate::contains

use std::hint::black_box;

use coseva::Predicate;
use coseva_unsafe::search::{find_literal, find3_near};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const LITERAL_SEARCH: &str = "literal_search";

/// A haystack that contains neither case's needle anywhere, so both searches
/// must scan to the end to prove absence rather than stopping at a match.
static HAYSTACK: [u8; 1024 * 1024] = [b'a'; 1024 * 1024];

const HAYSTACK_LEN: usize = 1024 * 1024;
const MATCH_NEEDLE: &[u8] = b"aaaaaaaaz";
const EARLY_OFFSET: usize = 64;
const LATE_OFFSET: usize = HAYSTACK_LEN - MATCH_NEEDLE.len() - 64;
/// Periodic absent needle whose sole mismatch byte (`'e'`) ranks more common
/// than `'a'` in `BYTE_RANK`, so `rare_byte_offset` keeps the anchor on the
/// trailing `'a'` and forces `find_literal` through `TwoWay` candidate
/// confirmation across the all-`'a'` haystack.
const NEAR_HIT_NEEDLE: &[u8] = b"aaaaaaaaaeaaaaaaaaa";

/// The case whose leading byte (`'a'`) is common in [`HAYSTACK`], so every
/// position looks like a candidate under a first-byte
/// anchor. Ends in the same rare byte as [`RARE_LEADING`].
const COMMON_LEADING: &[u8] = b"aaaaaaaaaz";

/// The case whose leading byte is the same rare byte the needle already ends
/// in. Everything after the first byte,
/// including the length and the trailing `'z'`, is identical to
/// [`COMMON_LEADING`].
const RARE_LEADING: &[u8] = b"zaaaaaaaaz";

fn check(found: bool) -> bool {
    assert!(!found, "benchmark needle must be absent from the haystack");
    found
}

fn predicate_state(needle: &'static [u8]) -> Predicate {
    Predicate::contains(0, needle)
}

fn drop_it<T>(value: T) {
    drop(value);
}

#[derive(Clone, Copy)]
enum SearchFixture {
    PresentEarly,
    PresentLate,
    NearHitAbsent,
}

struct SearchState {
    haystack: Vec<u8>,
    needle: &'static [u8],
    expected: Option<usize>,
}

fn search_state(fixture: SearchFixture) -> SearchState {
    let mut haystack = vec![b'a'; HAYSTACK_LEN];
    let (needle, expected) = match fixture {
        SearchFixture::PresentEarly => {
            haystack[EARLY_OFFSET..EARLY_OFFSET + MATCH_NEEDLE.len()].copy_from_slice(MATCH_NEEDLE);
            (MATCH_NEEDLE, Some(EARLY_OFFSET))
        }
        SearchFixture::PresentLate => {
            haystack[LATE_OFFSET..LATE_OFFSET + MATCH_NEEDLE.len()].copy_from_slice(MATCH_NEEDLE);
            (MATCH_NEEDLE, Some(LATE_OFFSET))
        }
        SearchFixture::NearHitAbsent => (NEAR_HIT_NEEDLE, None),
    };
    SearchState {
        haystack,
        needle,
        expected,
    }
}

fn check_position((found, state): (Option<usize>, SearchState)) {
    assert_eq!(
        found, state.expected,
        "literal search must return the exact leftmost benchmark position"
    );
    if let Some(offset) = found {
        assert_eq!(
            &state.haystack[offset..offset + state.needle.len()],
            state.needle,
            "reported benchmark position must contain the complete needle"
        );
    }
}

#[apply(benchmark!)]
#[metabench::benchmark(ABSENT_NEEDLE, LITERAL_SEARCH, "absent_needle")]
#[bench::rare_leading(args = (RARE_LEADING), setup = predicate_state, teardown = drop_it)]
#[bench::common_leading(args = (COMMON_LEADING), setup = predicate_state, teardown = drop_it)]
fn absent_needle(predicate: Predicate) -> (bool, Predicate) {
    let found = predicate.matches_field(Some(black_box(HAYSTACK.as_slice())));
    (black_box(check(found)), predicate)
}

#[apply(benchmark!)]
#[metabench::benchmark(POSITIONED_SEARCH, LITERAL_SEARCH, "positioned_search")]
#[bench::present_early(
    args = (SearchFixture::PresentEarly),
    setup = search_state,
    teardown = check_position
)]
#[bench::present_late(
    args = (SearchFixture::PresentLate),
    setup = search_state,
    teardown = check_position
)]
#[bench::near_hit_absent(
    args = (SearchFixture::NearHitAbsent),
    setup = search_state,
    teardown = check_position
)]
fn positioned_search(state: SearchState) -> (Option<usize>, SearchState) {
    let found = find_literal(black_box(state.needle), black_box(state.haystack.as_slice()));
    (black_box(found), state)
}

#[derive(Clone, Copy)]
enum ShortSearch {
    SingleByte,
    RareFinalByte,
    DenseFinalByte,
    CommonRankedByte,
    ByteSetNear,
}

const fn short_search_state(search: ShortSearch) -> ShortSearch {
    search
}

fn check_absent(found: Option<usize>) {
    assert_eq!(found, None, "benchmark needle must be absent from the haystack");
}

#[apply(benchmark!)]
#[metabench::benchmark(SHORT_ABSENT, LITERAL_SEARCH, "short_absent")]
#[bench::single_byte(
    args = (ShortSearch::SingleByte),
    setup = short_search_state,
    teardown = check_absent
)]
#[bench::rare_final_byte(
    args = (ShortSearch::RareFinalByte),
    setup = short_search_state,
    teardown = check_absent
)]
#[bench::dense_final_byte(
    args = (ShortSearch::DenseFinalByte),
    setup = short_search_state,
    teardown = check_absent
)]
#[bench::common_ranked_byte(
    args = (ShortSearch::CommonRankedByte),
    setup = short_search_state,
    teardown = check_absent
)]
#[bench::byte_set_near(
    args = (ShortSearch::ByteSetNear),
    setup = short_search_state,
    teardown = check_absent
)]
fn short_absent(search: ShortSearch) -> Option<usize> {
    let haystack = black_box(HAYSTACK.as_slice());
    let found = match search {
        ShortSearch::SingleByte => find_literal(black_box(b"z"), haystack),
        ShortSearch::RareFinalByte => find_literal(black_box(b"zaz"), haystack),
        ShortSearch::DenseFinalByte => find_literal(black_box(b"zaa"), haystack),
        ShortSearch::CommonRankedByte => find_literal(black_box(b"ae"), haystack),
        ShortSearch::ByteSetNear => find3_near(black_box(b','), black_box(b'"'), black_box(b'\n'), haystack),
    };
    black_box(found)
}

suite!(ABSENT_NEEDLE, POSITIONED_SEARCH, SHORT_ABSENT);
