// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Feature-scoped integration tests.

#![allow(unused_imports, dead_code, reason = "feature suites contain focused moved fixtures")]
#![allow(clippy::unwrap_used, reason = "test code")]
#![allow(
    clippy::assertions_on_result_states,
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_ptr_alignment,
    clippy::clone_on_ref_ptr,
    clippy::collection_is_never_read,
    clippy::empty_drop,
    clippy::items_after_statements,
    clippy::large_stack_arrays,
    clippy::multiple_unsafe_ops_per_block,
    clippy::needless_pass_by_value,
    clippy::ptr_as_ptr,
    clippy::renamed_function_params,
    clippy::undocumented_unsafe_blocks,
    reason = "moved integration-test fixtures preserve focused setup"
)]
use multitude_testing as common;
mod multitude_arena_collections {
    use core::alloc::Layout;
    use core::cmp::Ordering;
    use std::sync::Arc as Shared;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    use allocator_api2::alloc::Allocator;
    use multitude::{Arena, Cow};
    use multitude_testing as common;
    fn check_allocation_hint_boundary<const N: usize>() {
        use std::boxed::Box as HostBox;

        for family in (0..if cfg!(feature = "dst") { 31 } else { 25 }).chain([31]) {
            let arena = Arena::builder().max_normal_alloc(4096).build();
            let word = core::mem::size_of::<usize>();
            let hint = match family {
                0..=3 | 6..=9 | 28 => N + 1,
                4 | 29 => N + 5,
                5 | 30 => N + 8,
                16 => N + word,
                10..=11 | 25 => N + word + 1,
                12 | 14 | 17 | 26 => N + word + 5,
                13 | 15 | 18 | 27 => N + word + 8,
                19 | 22 => 2 * N + word,
                20 | 23 => 2 * N + word + 6,
                31 => 16 * N + 32,
                _ => 2 * N + word + 8,
            };
            let source = [7_u8; N];
            let utf8 = std::str::from_utf8(&source).expect("the fixture contains only ASCII byte 7");
            let units = [7_u16; N];
            let wide = widestring::Utf16Str::from_slice(&units).expect("unit 7 is a valid non-surrogate scalar");
            let slice_layout = Layout::array::<u8>(N).expect("every fixture length is at most 4109 bytes");
            let initialize_slice = |pointer: *mut [u8]| {
                // SAFETY: each caller supplies a fresh N-byte reservation disjoint from source.
                unsafe { pointer.cast::<u8>().copy_from_nonoverlapping(source.as_ptr(), N) };
            };
            let initialize_sized = |pointer: *mut [u8; N]| {
                // SAFETY: each caller supplies fresh exclusive storage of the matching array layout.
                unsafe { pointer.write(source) };
            };
            let allocation: HostBox<dyn core::fmt::Debug + '_> = match family {
                0 => HostBox::new(arena.alloc(source)),
                1 => HostBox::new(arena.alloc_with(|| source)),
                2 => HostBox::new(arena.alloc_box(source)),
                3 => HostBox::new(arena.alloc_box_with(|| source)),
                4 => HostBox::new(arena.alloc_rc(source)),
                5 => HostBox::new(arena.alloc_arc(source)),
                6 => HostBox::new(arena.alloc_slice_copy(source)),
                7 => HostBox::new(arena.alloc_slice_clone(source)),
                8 => HostBox::new(arena.alloc_slice_fill_with(N, |_| 7_u8)),
                9 => HostBox::new(arena.alloc_slice_fill_iter((0..N).map(|_| 7_u8))),
                10 => HostBox::new(arena.alloc_slice_copy_box(source)),
                11 => HostBox::new(arena.alloc_slice_fill_with_box(N, |_| 7_u8)),
                12 => HostBox::new(arena.alloc_slice_copy_rc(source)),
                13 => HostBox::new(arena.alloc_slice_copy_arc(source)),
                14 => HostBox::new(arena.alloc_slice_fill_with_rc(N, |_| 7_u8)),
                15 => HostBox::new(arena.alloc_slice_fill_with_arc(N, |_| 7_u8)),
                16 => HostBox::new(arena.alloc_str_box(utf8)),
                17 => HostBox::new(arena.alloc_str_rc(utf8)),
                18 => HostBox::new(arena.alloc_str_arc(utf8)),
                19 => HostBox::new(arena.alloc_utf16_str_box_from_str(utf8)),
                20 => HostBox::new(arena.alloc_utf16_str_rc_from_str(utf8)),
                21 => HostBox::new(arena.alloc_utf16_str_arc_from_str(utf8)),
                22 => HostBox::new(arena.alloc_utf16_str_box(wide)),
                23 => HostBox::new(arena.alloc_utf16_str_rc(wide)),
                24 => HostBox::new(arena.alloc_utf16_str_arc(wide)),
                25 => {
                    // SAFETY: layout and metadata describe N bytes; the initializer writes all of them.
                    HostBox::new(unsafe { arena.alloc_dst_box::<[u8]>(slice_layout, N, initialize_slice) })
                }
                26 => {
                    // SAFETY: layout and metadata describe N bytes; the initializer writes all of them.
                    HostBox::new(unsafe { arena.alloc_dst_rc::<[u8]>(slice_layout, N, initialize_slice) })
                }
                27 => {
                    // SAFETY: layout and metadata describe N bytes; the initializer writes all of them.
                    HostBox::new(unsafe { arena.alloc_dst_arc::<[u8]>(slice_layout, N, initialize_slice) })
                }
                28 => {
                    // SAFETY: sized metadata is (); writing source initializes the complete matching layout.
                    HostBox::new(unsafe { arena.alloc_dst_box::<[u8; N]>(Layout::new::<[u8; N]>(), (), initialize_sized) })
                }
                29 => {
                    // SAFETY: sized metadata is (); writing source initializes the complete matching layout.
                    HostBox::new(unsafe { arena.alloc_dst_rc::<[u8; N]>(Layout::new::<[u8; N]>(), (), initialize_sized) })
                }
                30 => {
                    // SAFETY: sized metadata is (); writing source initializes the complete matching layout.
                    HostBox::new(unsafe { arena.alloc_dst_arc::<[u8; N]>(Layout::new::<[u8; N]>(), (), initialize_sized) })
                }
                31 => HostBox::new(arena.alloc_vec_with_capacity::<u128>(N)),
                _ => unreachable!("the family range includes only the allocation cases above"),
            };
            let stats = arena.stats();
            let oversized = hint > 4096;
            assert_eq!(stats.normal_chunks_allocated, u64::from(!oversized), "family {family}, N {N}");
            assert_eq!(stats.oversized_chunks_allocated, u64::from(oversized), "family {family}, N {N}");
            let header = 5 * word + core::mem::size_of::<u32>();
            let expected = if oversized {
                (header + (hint + word - 1).div_ceil(word) * word).div_ceil(word) * word
            } else {
                (header + hint).next_power_of_two().max(512)
            };
            let expected_bytes = u64::try_from(expected).expect("all fixture backing allocations fit in u64");
            assert_eq!(stats.total_bytes_allocated, expected_bytes, "family {family}, N {N}");
            drop(allocation);
        }
    }
    #[test]
    #[cfg_attr(
        miri,
        ignore = "checks stats byte-rounding arithmetic across 40 sizes x 32 families; the same allocation families run under Miri in all_slice_paths_keep_values_lengths_and_ownership and tests/arena.rs"
    )]
    fn allocation_hint_routing_and_word_rounding_boundaries() {
        check_allocation_hint_boundary::<28>();
        check_allocation_hint_boundary::<29>();
        check_allocation_hint_boundary::<226>();
        check_allocation_hint_boundary::<227>();
        check_allocation_hint_boundary::<230>();
        check_allocation_hint_boundary::<254>();
        check_allocation_hint_boundary::<255>();
        check_allocation_hint_boundary::<256>();
        check_allocation_hint_boundary::<452>();
        check_allocation_hint_boundary::<453>();
        check_allocation_hint_boundary::<455>();
        check_allocation_hint_boundary::<456>();
        check_allocation_hint_boundary::<459>();
        check_allocation_hint_boundary::<460>();
        check_allocation_hint_boundary::<461>();
        check_allocation_hint_boundary::<463>();
        check_allocation_hint_boundary::<464>();
        check_allocation_hint_boundary::<467>();
        check_allocation_hint_boundary::<468>();
        check_allocation_hint_boundary::<2040>();
        check_allocation_hint_boundary::<2041>();
        check_allocation_hint_boundary::<2042>();
        check_allocation_hint_boundary::<2044>();
        check_allocation_hint_boundary::<2045>();
        check_allocation_hint_boundary::<4080>();
        check_allocation_hint_boundary::<4081>();
        check_allocation_hint_boundary::<4083>();
        check_allocation_hint_boundary::<4084>();
        check_allocation_hint_boundary::<4087>();
        check_allocation_hint_boundary::<4088>();
        check_allocation_hint_boundary::<4089>();
        check_allocation_hint_boundary::<4091>();
        check_allocation_hint_boundary::<4092>();
        check_allocation_hint_boundary::<4095>();
        check_allocation_hint_boundary::<4096>();
        check_allocation_hint_boundary::<4104>();
        check_allocation_hint_boundary::<4105>();
        check_allocation_hint_boundary::<4106>();
        check_allocation_hint_boundary::<4108>();
        check_allocation_hint_boundary::<4109>();
    }
}
