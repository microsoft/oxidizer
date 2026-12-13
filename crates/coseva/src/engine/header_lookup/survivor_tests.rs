// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;

#[test]
fn header_tables_remain_at_most_half_full_across_the_power_of_two_boundary() {
    let names: Vec<_> = (0..9).map(|index| name_hashing_to(u64::MAX - index)).collect();
    let mut lookup = HeaderLookup::default();
    for columns in [7, 8, 9, 7] {
        lookup.rebuild_with(columns, |column| &names[column]);
        assert!(!lookup.sorted);
        assert!(lookup.entries.len() >= 2 * columns);
        assert!(lookup.entries.len() < 4 * columns);
        for (column, name) in names[..columns].iter().enumerate() {
            assert_eq!(lookup.get_with(name, |index| &names[index]), [column]);
        }
    }
}

#[test]
fn the_last_allowed_collision_probe_is_inserted_and_found_before_sorting() {
    let names: Vec<_> = (0..65).map(|index| name_hashing_to(u64::MAX - index)).collect();
    let mut lookup = HeaderLookup::default();
    for columns in [63, 64, 65] {
        lookup.rebuild_with(columns, |column| &names[column]);
        assert_eq!(lookup.sorted, columns > 64);
        for (column, name) in names[..columns].iter().enumerate() {
            assert_eq!(lookup.get_with(name, |index| &names[index]), [column]);
        }
        assert_eq!(lookup.get_with(b"absent", |index| &names[index]), [] as [usize; 0]);
    }
}

#[test]
fn short_name_comparisons_reject_a_difference_at_every_byte_and_length() {
    for len in 0..=33 {
        let name = vec![b'a'; len];
        assert!(short_eq(&name, &name), "length {len}");
        let mut longer = name.clone();
        longer.push(b'z');
        assert!(!short_eq(&name, &longer), "length {len}");
        assert!(!short_eq(&longer, &name), "length {len}");
        for position in 0..len {
            let mut different = name.clone();
            different[position] ^= 0x80;
            assert!(!short_eq(&name, &different), "length {len}, byte {position}");
            assert!(!short_eq(&different, &name), "length {len}, byte {position}");
        }
    }
}

fn name_hashing_to(hash: u64) -> [u8; 8] {
    let mut inverse = SEED;
    for _ in 0..5 {
        inverse = inverse.wrapping_mul(2_u64.wrapping_sub(SEED.wrapping_mul(inverse)));
    }
    let state = (hash.wrapping_mul(inverse) ^ 8).rotate_right(5);
    let name = state.wrapping_mul(inverse).to_le_bytes();
    assert_eq!(hash_name(&name), hash);
    name
}

#[test]
fn sorted_fallback_orders_two_distinct_names_with_identical_raw_hashes() {
    let zero = name_hashing_to(0);
    let names = [zero.as_slice(), b"".as_slice(), b"duplicate".as_slice(), b"duplicate".as_slice()];
    let mut lookup = HeaderLookup::default();
    lookup.rebuild_with(names.len(), |column| names[column]);
    assert!(lookup.sorted);
    assert_eq!(lookup.get_with(&zero, |column| names[column]), [0]);
    assert_eq!(lookup.get_with(b"", |column| names[column]), [1]);
    assert_eq!(lookup.get_with(b"duplicate", |column| names[column]), [2, 3]);
    assert_eq!(lookup.get_with(b"absent", |column| names[column]), [] as [usize; 0]);
}

#[test]
fn zero_hash_and_vacant_key_alias_remain_distinct_through_rebuilds() {
    let one = name_hashing_to(1);
    let names = [b"".as_slice(), one.as_slice(), b"other".as_slice()];
    let mut lookup = HeaderLookup::default();
    lookup.rebuild_with(names.len(), |column| names[column]);
    assert!(!lookup.sorted);
    assert_eq!(lookup.get_with(b"", |column| names[column]), [0]);
    assert_eq!(lookup.get_with(&one, |column| names[column]), [1]);
    assert_eq!(lookup.get_with(b"missing", |column| names[column]), [] as [usize; 0]);

    let duplicates = [one.as_slice(), b"".as_slice(), one.as_slice(), b"".as_slice()];
    lookup.rebuild_with(duplicates.len(), |column| duplicates[column]);
    assert!(lookup.sorted);
    assert_eq!(lookup.get_with(&one, |column| duplicates[column]), [0, 2]);
    assert_eq!(lookup.get_with(b"", |column| duplicates[column]), [1, 3]);

    lookup.rebuild_with(1, |_| b"new");
    assert!(!lookup.sorted);
    assert_eq!(lookup.order, [] as [usize; 0]);
    assert_eq!(lookup.get_with(b"new", |_| b"new"), [0]);
    assert_eq!(lookup.get_with(b"", |_| b"new"), [] as [usize; 0]);
    assert_eq!(lookup.get_with(&one, |_| b"new"), [] as [usize; 0]);
}

#[test]
fn colliding_home_slots_wrap_past_the_end_and_rebuild_without_stale_entries() {
    let names: Vec<_> = (0..8).map(|offset| name_hashing_to(u64::MAX - offset)).collect();
    let mut lookup = HeaderLookup::default();
    for columns in [7, 3, 7] {
        lookup.rebuild_with(columns, |column| &names[column]);
        assert!(!lookup.sorted);
        for (column, name) in names[..columns].iter().enumerate() {
            assert_eq!(lookup.get_with(name, |index| &names[index]), [column]);
        }
        for name in &names[columns..] {
            assert_eq!(lookup.get_with(name, |index| &names[index]), [] as [usize; 0]);
        }
    }
}
