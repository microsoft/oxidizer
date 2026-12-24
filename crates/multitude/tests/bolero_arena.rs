// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Lifecycle and panic-safety property tests.
//!
//! Fixed scripts cover the unsafe lifecycle paths under Miri, while native
//! Bolero campaigns retain corpus replay.

use multitude_testing as common;

mod bolero_lifecycle {
    #![allow(clippy::std_instead_of_core, reason = "test code uses std")]
    #![allow(clippy::std_instead_of_alloc, reason = "test code uses std")]
    #![allow(clippy::missing_panics_doc, reason = "test code")]
    #![allow(clippy::unwrap_used, reason = "test code")]
    #![allow(clippy::collection_is_never_read, reason = "tests retain handles to keep chunks alive")]
    #![allow(clippy::missing_assert_message, reason = "test assertions are self-explanatory")]
    #![allow(clippy::min_ident_chars, reason = "short names in test loops")]
    #![allow(clippy::single_match_else, reason = "test code")]
    #![allow(clippy::cast_possible_truncation, reason = "test indices are bounded")]
    #![allow(clippy::similar_names, reason = "str_boxes / str_arcs are parallel container names")]
    #![allow(clippy::clone_on_ref_ptr, reason = "tests prefer concise method-call form")]
    #![allow(clippy::too_many_lines, reason = "fuzz driver dispatches over a wide Op enum")]
    #![allow(
        clippy::large_stack_arrays,
        reason = "oversized payload deliberately stresses the oversized-chunk path"
    )]
    #![allow(clippy::large_enum_variant, reason = "Op variants vary deliberately to stress allocation paths")]
    use std::sync::Arc as StdArc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use bolero::TypeGenerator;
    use multitude::{Arc, Arena, Box as ArenaBox};

    #[expect(unused_imports, reason = "common helpers are feature-dependent")]
    use crate::common;

    /// Counter shared between the test driver and every [`Tracker`].
    /// A fresh pair is allocated per iteration so concurrent runs don't
    /// contaminate each other.
    type Counter = StdArc<AtomicUsize>;

    /// Payload that increments `created` on construction and `dropped` on
    /// drop. After a full sequence + arena drop, `created == dropped` must
    /// hold.
    struct Tracker {
        dropped: Counter,
        allocation_dropped: Counter,
        payload: u64,
    }

    impl Tracker {
        fn new(created: &Counter, dropped: &Counter, payload: u64) -> Self {
            let _ = created.fetch_add(1, Ordering::Relaxed);
            Self {
                dropped: dropped.clone(),
                allocation_dropped: StdArc::new(AtomicUsize::new(0)),
                payload,
            }
        }
    }

    impl Drop for Tracker {
        fn drop(&mut self) {
            let _ = self.dropped.fetch_add(1, Ordering::Relaxed);
            let _ = self.allocation_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Zero-sized payload that still records create/drop events. Exercises the
    /// ZST allocation path (no backing bytes, but `DropEntry` still required).
    struct ZstTracker {
        dropped: Counter,
    }

    impl ZstTracker {
        fn new(created: &Counter, dropped: &Counter) -> Self {
            let _ = created.fetch_add(1, Ordering::Relaxed);
            Self { dropped: dropped.clone() }
        }
    }

    impl Drop for ZstTracker {
        fn drop(&mut self) {
            let _ = self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// 256-byte aligned payload. Stresses alignment padding inside chunks.
    #[repr(align(256))]
    struct AlignedTracker {
        dropped: Counter,
        _payload: [u8; 64],
    }

    impl AlignedTracker {
        fn new(created: &Counter, dropped: &Counter) -> Self {
            let _ = created.fetch_add(1, Ordering::Relaxed);
            Self {
                dropped: dropped.clone(),
                _payload: [0; 64],
            }
        }
    }

    impl Drop for AlignedTracker {
        fn drop(&mut self) {
            let _ = self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// 32 KiB payload — exceeds the default `max_normal_alloc`,
    /// forcing routing through the oversized-chunk path.
    struct LargeTracker {
        dropped: Counter,
        _payload: [u8; 32 * 1024],
    }

    impl LargeTracker {
        fn new(created: &Counter, dropped: &Counter) -> Self {
            let _ = created.fetch_add(1, Ordering::Relaxed);
            Self {
                dropped: dropped.clone(),
                _payload: [0; 32 * 1024],
            }
        }
    }

    impl Drop for LargeTracker {
        fn drop(&mut self) {
            let _ = self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Operations the property test can issue against the arena. Bolero
    /// generates random `Vec<Op>` and runs them in order; the test
    /// asserts the lifecycle invariants at the end.
    ///
    /// The `idx` fields are interpreted modulo the relevant container
    /// length, so any value is meaningful (no rejection sampling needed).
    #[derive(Clone, Copy, Debug, TypeGenerator)]
    enum Op {
        /// `alloc_box(Tracker)` — Box path, has a [`DropEntry`].
        AllocBox(u64),
        /// `alloc_arc(Tracker)` — Arc, deferred-reconciliation
        /// refcount.
        AllocArc(u64),
        /// `Arc::clone` — atomic increment on a `Shared` chunk.
        CloneArc {
            idx: u8,
        },
        /// Drop the `Box<Tracker>` at this index.
        DropBox {
            idx: u8,
        },
        /// Drop the `Arc<Tracker>` at this index.
        DropArc {
            idx: u8,
        },
        /// `Arena::reset` — drains slots + pinned list. Smart pointers
        /// outlive reset (their +1 keeps the chunk alive).
        Reset,
        /// `alloc_str_box` — exercises the str path.
        AllocStrBox {
            len: u8,
        },
        /// `alloc_str_arc` — Shared str refcount.
        AllocStrArc {
            len: u8,
        },
        /// Drop a `Box<str>` at this index.
        DropStrBox {
            idx: u8,
        },
        /// Drop an `Arc<str>` at this index.
        DropStrArc {
            idx: u8,
        },

        AllocZstBox,
        AllocZstArc,
        DropZstBox {
            idx: u8,
        },
        DropZstArc {
            idx: u8,
        },

        AllocAlignedBox,
        AllocAlignedArc,
        DropAlignedBox {
            idx: u8,
        },
        DropAlignedArc {
            idx: u8,
        },

        AllocLargeBox,
        AllocLargeArc,
        DropLargeBox {
            idx: u8,
        },
        DropLargeArc {
            idx: u8,
        },

        /// `arena.alloc_vec()` then push a sequence of trackers, then
        /// freeze into `Arc<[Tracker]>`. `count` controls how many
        /// elements to push (capped to keep state bounded).
        BuildVecArc {
            count: u8,
            payload: u64,
        },
        /// Drop an `Arc<[Tracker]>` previously built.
        DropVecArc {
            idx: u8,
        },

        /// `arena.alloc_vec()` then push, then freeze into
        /// `Box<[Tracker]>`.
        BuildVecBox {
            count: u8,
            payload: u64,
        },
        /// Drop a `Box<[Tracker]>` previously built.
        DropVecBox {
            idx: u8,
        },

        /// `arena.alloc_string()`, push bytes, freeze to `Box<str>`.
        BuildStringBox {
            len: u8,
        },
        DropBuiltStringBox {
            idx: u8,
        },

        #[cfg(feature = "utf16")]
        AllocUtf16StrBox {
            len: u8,
        },
        #[cfg(feature = "utf16")]
        AllocUtf16StrArc {
            len: u8,
        },
        #[cfg(feature = "utf16")]
        DropUtf16StrBox {
            idx: u8,
        },
        #[cfg(feature = "utf16")]
        DropUtf16StrArc {
            idx: u8,
        },
        #[cfg(feature = "utf16")]
        BuildUtf16StringBox {
            len: u8,
        },
        #[cfg(feature = "utf16")]
        DropBuiltUtf16StringBox {
            idx: u8,
        },
    }

    fn run_ops(ops: &[Op]) {
        let created: Counter = StdArc::new(AtomicUsize::new(0));
        let dropped: Counter = StdArc::new(AtomicUsize::new(0));

        let mut arena = Arena::new();
        let mut boxes: Vec<ArenaBox<Tracker>> = Vec::new();
        let mut arcs: Vec<Arc<Tracker>> = Vec::new();
        let mut str_boxes: Vec<multitude::Box<str>> = Vec::new();
        let mut str_arcs: Vec<multitude::Arc<str>> = Vec::new();

        let mut zst_boxes: Vec<ArenaBox<ZstTracker>> = Vec::new();
        let mut zst_arcs: Vec<Arc<ZstTracker>> = Vec::new();

        let mut aligned_boxes: Vec<ArenaBox<AlignedTracker>> = Vec::new();
        let mut aligned_arcs: Vec<Arc<AlignedTracker>> = Vec::new();

        let mut large_boxes: Vec<ArenaBox<LargeTracker>> = Vec::new();
        let mut large_arcs: Vec<Arc<LargeTracker>> = Vec::new();

        let mut vec_arcs: Vec<(Arc<[Tracker]>, Vec<u64>)> = Vec::new();
        let mut vec_boxes: Vec<(ArenaBox<[Tracker]>, Vec<u64>)> = Vec::new();
        let mut built_str_boxes: Vec<multitude::Box<str>> = Vec::new();

        #[cfg(feature = "utf16")]
        let mut utf16_str_boxes: Vec<multitude::Box<multitude::strings::Utf16Str>> = Vec::new();
        #[cfg(feature = "utf16")]
        let mut utf16_str_arcs: Vec<multitude::Arc<multitude::strings::Utf16Str>> = Vec::new();
        #[cfg(feature = "utf16")]
        let mut built_utf16_str_boxes: Vec<multitude::Box<multitude::strings::Utf16Str>> = Vec::new();

        for op in ops {
            match *op {
                Op::AllocBox(payload) => {
                    boxes.push(arena.alloc_box(Tracker::new(&created, &dropped, payload)));
                }
                Op::AllocArc(payload) => {
                    arcs.push(arena.alloc_arc(Tracker::new(&created, &dropped, payload)));
                }
                Op::CloneArc { idx } => {
                    if !arcs.is_empty() {
                        let i = (idx as usize) % arcs.len();
                        let cloned = arcs[i].clone();
                        arcs.push(cloned);
                    }
                }
                Op::DropBox { idx } => {
                    if !boxes.is_empty() {
                        let i = (idx as usize) % boxes.len();
                        drop(boxes.swap_remove(i));
                    }
                }
                Op::DropArc { idx } => {
                    if !arcs.is_empty() {
                        let i = (idx as usize) % arcs.len();
                        let removed = arcs.swap_remove(i);
                        let allocation_dropped = removed.allocation_dropped.clone();
                        let has_other_owner = arcs.iter().any(|other| Arc::ptr_eq(other, &removed));
                        drop(removed);
                        assert_eq!(
                            allocation_dropped.load(Ordering::Relaxed),
                            usize::from(!has_other_owner),
                            "the Arc payload must drop at its final generated owner",
                        );
                    }
                }
                Op::Reset => {
                    assert!(
                        arcs.iter().all(|arc| arc.allocation_dropped.load(Ordering::Relaxed) == 0),
                        "reset must not destroy a live Arc payload",
                    );
                    for (handle, expected) in &vec_arcs {
                        assert_eq!(
                            handle.iter().map(|item| item.payload).collect::<Vec<_>>(),
                            *expected,
                            "reset must preserve a frozen Arc slice",
                        );
                    }
                    for (handle, expected) in &vec_boxes {
                        assert_eq!(
                            handle.iter().map(|item| item.payload).collect::<Vec<_>>(),
                            *expected,
                            "reset must preserve a frozen Box slice",
                        );
                    }
                    arena.reset();
                    for (handle, expected) in &vec_arcs {
                        assert_eq!(
                            handle.iter().map(|item| item.payload).collect::<Vec<_>>(),
                            *expected,
                            "frozen Arc contents must survive a reset",
                        );
                    }
                    for (handle, expected) in &vec_boxes {
                        assert_eq!(
                            handle.iter().map(|item| item.payload).collect::<Vec<_>>(),
                            *expected,
                            "frozen Box contents must survive a reset",
                        );
                    }
                }
                Op::AllocStrBox { len } => {
                    let s = make_str(usize::from(len));
                    str_boxes.push(arena.alloc_str_box(&s));
                }
                Op::AllocStrArc { len } => {
                    let s = make_str(usize::from(len));
                    str_arcs.push(arena.alloc_str_arc(&s));
                }
                Op::DropStrBox { idx } => {
                    if !str_boxes.is_empty() {
                        let i = (idx as usize) % str_boxes.len();
                        drop(str_boxes.swap_remove(i));
                    }
                }
                Op::DropStrArc { idx } => {
                    if !str_arcs.is_empty() {
                        let i = (idx as usize) % str_arcs.len();
                        drop(str_arcs.swap_remove(i));
                    }
                }

                Op::AllocZstBox => {
                    zst_boxes.push(arena.alloc_box(ZstTracker::new(&created, &dropped)));
                }
                Op::AllocZstArc => {
                    zst_arcs.push(arena.alloc_arc(ZstTracker::new(&created, &dropped)));
                }
                Op::DropZstBox { idx } => {
                    if !zst_boxes.is_empty() {
                        let i = (idx as usize) % zst_boxes.len();
                        drop(zst_boxes.swap_remove(i));
                    }
                }
                Op::DropZstArc { idx } => {
                    if !zst_arcs.is_empty() {
                        let i = (idx as usize) % zst_arcs.len();
                        drop(zst_arcs.swap_remove(i));
                    }
                }

                Op::AllocAlignedBox => {
                    aligned_boxes.push(arena.alloc_box(AlignedTracker::new(&created, &dropped)));
                }
                Op::AllocAlignedArc => {
                    aligned_arcs.push(arena.alloc_arc(AlignedTracker::new(&created, &dropped)));
                }
                Op::DropAlignedBox { idx } => {
                    if !aligned_boxes.is_empty() {
                        let i = (idx as usize) % aligned_boxes.len();
                        drop(aligned_boxes.swap_remove(i));
                    }
                }
                Op::DropAlignedArc { idx } => {
                    if !aligned_arcs.is_empty() {
                        let i = (idx as usize) % aligned_arcs.len();
                        drop(aligned_arcs.swap_remove(i));
                    }
                }

                Op::AllocLargeBox => {
                    large_boxes.push(arena.alloc_box(LargeTracker::new(&created, &dropped)));
                }
                Op::AllocLargeArc => {
                    large_arcs.push(arena.alloc_arc(LargeTracker::new(&created, &dropped)));
                }
                Op::DropLargeBox { idx } => {
                    if !large_boxes.is_empty() {
                        let i = (idx as usize) % large_boxes.len();
                        drop(large_boxes.swap_remove(i));
                    }
                }
                Op::DropLargeArc { idx } => {
                    if !large_arcs.is_empty() {
                        let i = (idx as usize) % large_arcs.len();
                        drop(large_arcs.swap_remove(i));
                    }
                }

                Op::BuildVecArc { count, payload } => {
                    let n = (count as usize).min(16);
                    let mut v = arena.alloc_vec::<Tracker>();
                    for i in 0..n {
                        v.push(Tracker::new(&created, &dropped, payload.wrapping_add(i as u64)));
                    }
                    let expected = (0..n).map(|i| payload.wrapping_add(i as u64)).collect::<Vec<_>>();
                    vec_arcs.push((multitude::Arc::from(v), expected));
                }
                Op::DropVecArc { idx } => {
                    if !vec_arcs.is_empty() {
                        let i = (idx as usize) % vec_arcs.len();
                        let (handle, expected) = vec_arcs.swap_remove(i);
                        assert_eq!(handle.iter().map(|item| item.payload).collect::<Vec<_>>(), expected);
                        drop(handle);
                    }
                }

                Op::BuildVecBox { count, payload } => {
                    let n = (count as usize).min(16);
                    let mut v = arena.alloc_vec::<Tracker>();
                    for i in 0..n {
                        v.push(Tracker::new(&created, &dropped, payload.wrapping_add(i as u64)));
                    }
                    let expected = (0..n).map(|i| payload.wrapping_add(i as u64)).collect::<Vec<_>>();
                    vec_boxes.push((v.into_boxed_slice(), expected));
                }
                Op::DropVecBox { idx } => {
                    if !vec_boxes.is_empty() {
                        let i = (idx as usize) % vec_boxes.len();
                        let (handle, expected) = vec_boxes.swap_remove(i);
                        assert_eq!(handle.iter().map(|item| item.payload).collect::<Vec<_>>(), expected);
                        drop(handle);
                    }
                }

                Op::BuildStringBox { len } => {
                    let mut s = arena.alloc_string();
                    let target = usize::from(len).min(1024);
                    for i in 0..target {
                        s.push(char::from(b'a' + ((i % 26) as u8)));
                    }
                    if target > 4 {
                        s.truncate(target - 1);
                        s.push('!');
                        s.shrink_to_fit();
                    }
                    built_str_boxes.push(s.into_boxed_str());
                }
                Op::DropBuiltStringBox { idx } => {
                    if !built_str_boxes.is_empty() {
                        let i = (idx as usize) % built_str_boxes.len();
                        drop(built_str_boxes.swap_remove(i));
                    }
                }

                #[cfg(feature = "utf16")]
                Op::AllocUtf16StrBox { len } => {
                    let s = make_utf16_str(usize::from(len));
                    utf16_str_boxes.push(arena.alloc_utf16_str_box(&s));
                }
                #[cfg(feature = "utf16")]
                Op::AllocUtf16StrArc { len } => {
                    let s = make_utf16_str(usize::from(len));
                    utf16_str_arcs.push(arena.alloc_utf16_str_arc(&s));
                }
                #[cfg(feature = "utf16")]
                Op::DropUtf16StrBox { idx } => {
                    if !utf16_str_boxes.is_empty() {
                        let i = (idx as usize) % utf16_str_boxes.len();
                        drop(utf16_str_boxes.swap_remove(i));
                    }
                }
                #[cfg(feature = "utf16")]
                Op::DropUtf16StrArc { idx } => {
                    if !utf16_str_arcs.is_empty() {
                        let i = (idx as usize) % utf16_str_arcs.len();
                        drop(utf16_str_arcs.swap_remove(i));
                    }
                }
                #[cfg(feature = "utf16")]
                Op::BuildUtf16StringBox { len } => {
                    let mut s = arena.alloc_utf16_string();
                    let target = usize::from(len).min(1024);
                    for i in 0..target {
                        s.push(char::from(b'a' + ((i % 26) as u8)));
                    }
                    if target > 4 {
                        s.truncate(target - 1);
                        s.push('!');
                        s.shrink_to_fit();
                    }
                    built_utf16_str_boxes.push(s.into_boxed_utf16_str());
                }
                #[cfg(feature = "utf16")]
                Op::DropBuiltUtf16StringBox { idx } => {
                    if !built_utf16_str_boxes.is_empty() {
                        let i = (idx as usize) % built_utf16_str_boxes.len();
                        drop(built_utf16_str_boxes.swap_remove(i));
                    }
                }
            }
        }

        drop(boxes);
        drop(str_boxes);
        while let Some(handle) = arcs.pop() {
            let allocation_dropped = handle.allocation_dropped.clone();
            let has_other_owner = arcs.iter().any(|other| Arc::ptr_eq(other, &handle));
            if has_other_owner {
                assert_eq!(allocation_dropped.load(Ordering::Relaxed), 0);
            }
            drop(handle);
            assert_eq!(allocation_dropped.load(Ordering::Relaxed), usize::from(!has_other_owner));
        }
        drop(str_arcs);

        drop(zst_boxes);
        drop(zst_arcs);
        drop(aligned_boxes);
        drop(aligned_arcs);
        drop(large_boxes);
        drop(large_arcs);
        for (handle, expected) in vec_arcs {
            assert_eq!(handle.iter().map(|item| item.payload).collect::<Vec<_>>(), expected);
        }
        for (handle, expected) in vec_boxes {
            assert_eq!(handle.iter().map(|item| item.payload).collect::<Vec<_>>(), expected);
        }
        drop(built_str_boxes);
        #[cfg(feature = "utf16")]
        {
            drop(utf16_str_boxes);
            drop(utf16_str_arcs);
            drop(built_utf16_str_boxes);
        }

        #[cfg(feature = "stats")]
        let stats_before_drop = arena.stats();

        drop(arena);

        let created_n = created.load(Ordering::Relaxed);
        let dropped_n = dropped.load(Ordering::Relaxed);
        assert_eq!(
            created_n, dropped_n,
            "every Tracker created must be dropped exactly once (created={created_n}, dropped={dropped_n})"
        );

        #[cfg(feature = "stats")]
        {
            let s = stats_before_drop;
            if created_n > 0 {
                let total_chunks = s.normal_chunks_allocated + s.oversized_chunks_allocated;
                assert!(
                    total_chunks >= 1,
                    "at least one chunk must have been allocated (created={created_n}, stats={s:?})",
                );
            }
        }
    }

    fn make_str(len: usize) -> String {
        let len = len.min(1024);
        let mut s = String::with_capacity(len);
        for i in 0..len {
            s.push(char::from(b'a' + ((i % 26) as u8)));
        }
        s
    }

    #[cfg(feature = "utf16")]
    fn make_utf16_str(len: usize) -> widestring::Utf16String {
        let len = len.min(1024);
        let mut s = widestring::Utf16String::with_capacity(len);
        for i in 0..len {
            s.push(char::from(b'a' + ((i % 26) as u8)));
        }
        s
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "Bolero reads and writes corpus files, which Miri isolation blocks; native campaigns and fixed lifecycle scripts cover this target"
    )]
    fn lifecycle_invariants() {
        bolero::check!().with_type::<Vec<Op>>().for_each(|ops: &Vec<Op>| {
            run_ops(ops);
        });
    }

    /// LIFO drop pattern: rewrite every `idx` to 0 so drops always pop
    /// the head, exercising stack-discipline ordering.
    #[test]
    #[cfg_attr(
        miri,
        ignore = "Bolero reads and writes corpus files, which Miri isolation blocks; native campaigns and fixed LIFO scripts cover this target"
    )]
    fn lifecycle_invariants_lifo_drops() {
        bolero::check!().with_type::<Vec<Op>>().for_each(|ops: &Vec<Op>| {
            let normalized: Vec<Op> = ops
                .iter()
                .map(|op| match *op {
                    Op::CloneArc { .. } => Op::CloneArc { idx: 0 },
                    Op::DropBox { .. } => Op::DropBox { idx: 0 },
                    Op::DropArc { .. } => Op::DropArc { idx: 0 },
                    Op::DropStrBox { .. } => Op::DropStrBox { idx: 0 },
                    Op::DropStrArc { .. } => Op::DropStrArc { idx: 0 },
                    Op::DropZstBox { .. } => Op::DropZstBox { idx: 0 },
                    Op::DropZstArc { .. } => Op::DropZstArc { idx: 0 },
                    Op::DropAlignedBox { .. } => Op::DropAlignedBox { idx: 0 },
                    Op::DropAlignedArc { .. } => Op::DropAlignedArc { idx: 0 },
                    Op::DropLargeBox { .. } => Op::DropLargeBox { idx: 0 },
                    Op::DropLargeArc { .. } => Op::DropLargeArc { idx: 0 },
                    Op::DropVecArc { .. } => Op::DropVecArc { idx: 0 },
                    Op::DropVecBox { .. } => Op::DropVecBox { idx: 0 },
                    Op::DropBuiltStringBox { .. } => Op::DropBuiltStringBox { idx: 0 },
                    #[cfg(feature = "utf16")]
                    Op::DropUtf16StrBox { .. } => Op::DropUtf16StrBox { idx: 0 },
                    #[cfg(feature = "utf16")]
                    Op::DropUtf16StrArc { .. } => Op::DropUtf16StrArc { idx: 0 },
                    #[cfg(feature = "utf16")]
                    Op::DropBuiltUtf16StringBox { .. } => Op::DropBuiltUtf16StringBox { idx: 0 },
                    other => other,
                })
                .collect();
            run_ops(&normalized);
        });
    }

    /// Inject `Op::Reset` between every operation to stress the
    /// eviction + cache-pop interleavings.
    #[test]
    #[cfg_attr(
        miri,
        ignore = "Bolero reads and writes corpus files, which Miri isolation blocks; native campaigns and fixed reset scripts cover this target"
    )]
    fn lifecycle_invariants_interleaved_reset() {
        bolero::check!().with_type::<Vec<Op>>().for_each(|ops: &Vec<Op>| {
            let mut interleaved = Vec::with_capacity(ops.len() * 2);
            for op in ops {
                interleaved.push(*op);
                interleaved.push(Op::Reset);
            }
            run_ops(&interleaved);
        });
    }

    #[test]
    fn fixed_lifecycle_invariants_run_under_miri() {
        run_ops(&[
            Op::AllocBox(1),
            Op::AllocArc(2),
            Op::CloneArc { idx: 0 },
            Op::DropBox { idx: 0 },
            Op::DropArc { idx: 0 },
            Op::AllocZstBox,
            Op::AllocAlignedArc,
            Op::BuildVecBox { count: 3, payload: 9 },
            Op::BuildStringBox { len: 8 },
        ]);
    }

    #[test]
    fn fixed_lifo_drops_run_under_miri() {
        run_ops(&[
            Op::AllocBox(1),
            Op::AllocBox(2),
            Op::DropBox { idx: 1 },
            Op::DropBox { idx: 0 },
            Op::AllocArc(3),
            Op::CloneArc { idx: 0 },
            Op::DropArc { idx: 1 },
            Op::DropArc { idx: 0 },
        ]);
    }

    #[test]
    fn fixed_interleaved_reset_run_under_miri() {
        run_ops(&[
            Op::AllocBox(1),
            Op::Reset,
            Op::AllocArc(2),
            Op::BuildVecArc { count: 2, payload: 4 },
            Op::BuildVecBox { count: 2, payload: 5 },
            Op::Reset,
            Op::DropArc { idx: 0 },
        ]);
    }
}

mod bolero_budget {
    #![allow(clippy::std_instead_of_core, reason = "test code uses std")]
    #![allow(clippy::std_instead_of_alloc, reason = "test code uses std")]
    #![allow(clippy::missing_panics_doc, reason = "test code")]
    #![allow(clippy::unwrap_used, reason = "bounded test fixtures require successful retry")]
    #![allow(clippy::cast_possible_truncation, reason = "generated indices are bounded")]
    #![allow(clippy::single_match_else, reason = "the match keeps allocation and recovery branches together")]

    use bolero::TypeGenerator;
    use multitude::{Arc, Arena, LocalArena, LocalRc};

    #[derive(Clone, Copy, Debug, TypeGenerator)]
    enum BudgetOp {
        Allocate(u8),
        Drop(u8),
        Reset,
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "Bolero reads and writes corpus files, which Miri isolation blocks; native campaigns cover this target"
    )]
    fn bounded_budget_exhaustion_and_recovery() {
        bolero::check!().with_type::<Vec<BudgetOp>>().for_each(|ops: &Vec<BudgetOp>| {
            let mut arena = Arena::builder().max_normal_alloc(4096).byte_budget(24 * 1024).build();
            let mut owners: Vec<(u8, Arc<[u8; 8 * 1024]>)> = Vec::new();

            for op in ops.iter().take(32) {
                match *op {
                    BudgetOp::Allocate(marker) => {
                        assert!(owners.len() <= 2);
                        if owners.len() < 2 {
                            let owner = arena.try_alloc_arc([marker; 8 * 1024]).unwrap();
                            owners.push((marker, owner));
                        } else {
                            _ = arena.try_alloc_arc([marker; 8 * 1024]).unwrap_err();
                            let index = usize::from(marker) % owners.len();
                            _ = owners.swap_remove(index);
                            let recovered = arena.try_alloc_arc([marker; 8 * 1024]).unwrap();
                            assert_eq!(recovered[0], marker);
                            owners.push((marker, recovered));
                        }
                    }
                    BudgetOp::Drop(index) => {
                        if !owners.is_empty() {
                            _ = owners.swap_remove(usize::from(index) % owners.len());
                        }
                    }
                    BudgetOp::Reset => arena.reset(),
                }
            }

            for (marker, owner) in owners {
                assert_eq!(owner[0], marker);
                assert_eq!(owner[owner.len() - 1], marker);
            }
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "Bolero reads and writes corpus files, which Miri isolation blocks; native campaigns cover this target"
    )]
    fn bounded_local_budget_exhaustion_and_recovery() {
        bolero::check!().with_type::<Vec<BudgetOp>>().for_each(|ops: &Vec<BudgetOp>| {
            let mut arena = LocalArena::builder().max_normal_alloc(4096).byte_budget(24 * 1024).build();
            let mut owners: Vec<(u8, LocalRc<[u8; 8 * 1024]>)> = Vec::new();

            for op in ops.iter().take(32) {
                match *op {
                    BudgetOp::Allocate(marker) => {
                        assert!(owners.len() <= 2);
                        if owners.len() < 2 {
                            let owner = arena.try_alloc_rc([marker; 8 * 1024]).unwrap();
                            owners.push((marker, owner));
                        } else {
                            _ = arena.try_alloc_rc([marker; 8 * 1024]).unwrap_err();
                            let index = usize::from(marker) % owners.len();
                            _ = owners.swap_remove(index);
                            let recovered = arena.try_alloc_rc([marker; 8 * 1024]).unwrap();
                            assert_eq!(recovered[0], marker);
                            owners.push((marker, recovered));
                        }
                    }
                    BudgetOp::Drop(index) => {
                        if !owners.is_empty() {
                            _ = owners.swap_remove(usize::from(index) % owners.len());
                        }
                    }
                    BudgetOp::Reset => arena.reset(),
                }
            }

            for (marker, owner) in owners {
                assert_eq!(owner[0], marker);
                assert_eq!(owner[owner.len() - 1], marker);
            }
        });
    }
}

mod bolero_allocator_resize {
    #![allow(clippy::std_instead_of_core, reason = "test code uses std")]
    #![allow(clippy::std_instead_of_alloc, reason = "test code uses std")]
    #![allow(clippy::missing_panics_doc, reason = "test code")]
    #![allow(clippy::unwrap_used, reason = "bounded test fixtures require valid layouts")]
    #![allow(clippy::cast_possible_truncation, reason = "generated sizes are bounded")]
    #![allow(clippy::multiple_unsafe_ops_per_block, reason = "allocator checks group one operation's contract")]
    #![allow(clippy::single_match_else, reason = "success and failure validate different ownership states")]

    use core::alloc::Layout;
    use core::ptr::NonNull;

    use allocator_api2::alloc::Allocator;
    use bolero::TypeGenerator;
    use multitude::{Arena, LocalArena};

    #[derive(Clone, Copy, Debug, TypeGenerator)]
    enum ResizeOp {
        Allocate { size: u8, aligned: bool, fill: u8 },
        Grow { index: u8, delta: u8, aligned: bool },
        GrowZeroed { index: u8, delta: u8, aligned: bool },
        Shrink { index: u8, amount: u8 },
        Drop { index: u8 },
    }

    struct Block {
        pointer: NonNull<u8>,
        layout: Layout,
        bytes: Vec<u8>,
    }

    /// Runs one bounded resize sequence against either arena family so their
    /// allocator-adapter behavior uses the same oracle and operation bounds.
    fn run_resize_ops<A: Allocator>(allocator: A, ops: &[ResizeOp]) {
        let mut blocks: Vec<Block> = Vec::new();

        for op in ops.iter().take(48) {
            match *op {
                ResizeOp::Allocate { size, aligned, fill } => {
                    let layout = Layout::from_size_align(usize::from(size) % 32 + 1, if aligned { 8 } else { 1 }).unwrap();
                    let bytes = vec![fill; layout.size()];
                    let pointer: NonNull<u8> = allocator.allocate(layout).unwrap().cast();
                    // SAFETY: pointer came from allocator for layout and has
                    // layout.size() writable bytes.
                    unsafe { pointer.as_ptr().copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) };
                    blocks.push(Block { pointer, layout, bytes });
                }
                ResizeOp::Grow { index, delta, aligned } | ResizeOp::GrowZeroed { index, delta, aligned } => {
                    if blocks.is_empty() {
                        continue;
                    }
                    let block_index = usize::from(index) % blocks.len();
                    let block = &mut blocks[block_index];
                    let new = Layout::from_size_align(
                        block.layout.size() + usize::from(delta) % 16 + 1,
                        if aligned { 8 } else { block.layout.align() },
                    )
                    .unwrap();
                    let zeroed = matches!(*op, ResizeOp::GrowZeroed { .. });
                    let grown = if zeroed {
                        // SAFETY: block owns its current layout and new is
                        // larger.
                        unsafe { Allocator::grow_zeroed(&allocator, block.pointer, block.layout, new) }.unwrap()
                    } else {
                        // SAFETY: block owns its current layout and new is
                        // larger.
                        unsafe { Allocator::grow(&allocator, block.pointer, block.layout, new) }.unwrap()
                    };
                    let old_bytes = block.bytes.clone();
                    let old_size = old_bytes.len();
                    block.pointer = grown.cast();
                    block.layout = new;
                    block.bytes.resize(new.size(), 0);
                    let inspected_size = if zeroed { new.size() } else { old_size };
                    // SAFETY: `grow` preserves the old initialized prefix.
                    // `grow_zeroed` additionally initializes the extension.
                    let actual = unsafe { core::slice::from_raw_parts(grown.as_ptr().cast::<u8>(), inspected_size) };
                    assert_eq!(&actual[..old_size], old_bytes);
                    if zeroed {
                        assert!(actual[old_size..].iter().all(|&byte| byte == 0));
                    } else {
                        // The allocator does not promise values in a
                        // nonzeroed extension. Initialize that part
                        // before the model observes it again.
                        // SAFETY: grown contains a writable extension
                        // after old_size.
                        unsafe {
                            grown.cast::<u8>().as_ptr().add(old_size).write_bytes(0xA5, new.size() - old_size);
                        }
                        block.bytes[old_size..].fill(0xA5);
                    }
                }
                ResizeOp::Shrink { index, amount } => {
                    if blocks.is_empty() {
                        continue;
                    }
                    let block_index = usize::from(index) % blocks.len();
                    let block = &mut blocks[block_index];
                    let new_size = block.layout.size().saturating_sub(usize::from(amount) % 16).max(1);
                    let new = Layout::from_size_align(new_size, block.layout.align()).unwrap();
                    // SAFETY: block owns the old layout and new is not
                    // larger.
                    let shrunk = unsafe { Allocator::shrink(&allocator, block.pointer, block.layout, new) }.unwrap();
                    block.pointer = shrunk.cast();
                    block.layout = new;
                    block.bytes.truncate(new.size());
                    // SAFETY: shrink returns at least new.size()
                    // preserved bytes.
                    let actual = unsafe { core::slice::from_raw_parts(block.pointer.as_ptr(), new.size()) };
                    assert_eq!(actual, block.bytes);
                }
                ResizeOp::Drop { index } => {
                    if !blocks.is_empty() {
                        let block = blocks.swap_remove(usize::from(index) % blocks.len());
                        // SAFETY: block retained the pointer and layout
                        // from its last successful operation.
                        unsafe { allocator.deallocate(block.pointer, block.layout) };
                    }
                }
            }
        }

        for block in blocks {
            // SAFETY: the block's pointer and layout still describe its
            // live allocation.
            unsafe { allocator.deallocate(block.pointer, block.layout) };
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "Bolero reads and writes corpus files, which Miri isolation blocks; native campaigns cover this target"
    )]
    fn generated_interleaved_resizes_preserve_allocations() {
        bolero::check!().with_type::<Vec<ResizeOp>>().for_each(|ops: &Vec<ResizeOp>| {
            run_resize_ops(&Arena::new(), ops);
            run_resize_ops(&LocalArena::new(), ops);
        });
    }

    /// Verifies that controlled resize failures retain the caller's original
    /// allocation and initialized bytes.
    #[test]
    fn failed_resizes_preserve_original_allocation() {
        let arena = Arena::builder().byte_budget(512).with_capacity(512).build();
        let allocator = &arena;
        let old = Layout::from_size_align(16, 1).unwrap();
        let pointer = allocator.allocate(old).unwrap().cast::<u8>();
        let expected = [0x71; 16];
        // SAFETY: `pointer` identifies writable storage for `old.size()` bytes.
        unsafe { pointer.as_ptr().copy_from_nonoverlapping(expected.as_ptr(), expected.len()) };

        let grown = Layout::from_size_align(9000, 1).unwrap();
        // SAFETY: `pointer` was allocated from `allocator` with `old`. The byte
        // budget makes the replacement allocation fail without consuming it.
        _ = unsafe { Allocator::grow(&allocator, pointer, old, grown) }.unwrap_err();
        // SAFETY: a failed grow retains `pointer` and all initialized bytes.
        assert_eq!(unsafe { core::slice::from_raw_parts(pointer.as_ptr(), old.size()) }, expected);

        // SAFETY: `pointer` was retained by the failed grow with `old`. The byte
        // budget makes the replacement zeroed allocation fail without consuming it.
        _ = unsafe { Allocator::grow_zeroed(&allocator, pointer, old, grown) }.unwrap_err();
        // SAFETY: a failed grow retains `pointer` and all initialized bytes.
        assert_eq!(unsafe { core::slice::from_raw_parts(pointer.as_ptr(), old.size()) }, expected);

        let realigned = Layout::from_size_align(8, 32 * 1024).unwrap();
        // SAFETY: `pointer` still has layout `old`. The stricter unsupported
        // alignment forces reallocation, which must fail and retain `pointer`.
        _ = unsafe { Allocator::shrink(&allocator, pointer, old, realigned) }.unwrap_err();
        // SAFETY: the failed shrink retains `pointer` and all original bytes.
        assert_eq!(unsafe { core::slice::from_raw_parts(pointer.as_ptr(), old.size()) }, expected);

        // SAFETY: all failed resize attempts retained `pointer` with layout `old`.
        unsafe { allocator.deallocate(pointer, old) };
    }
}

mod bolero_vector_edits {
    #![allow(clippy::std_instead_of_core, reason = "test code uses std")]
    #![allow(clippy::std_instead_of_alloc, reason = "test code uses std")]
    #![allow(clippy::missing_panics_doc, reason = "test code")]
    #![allow(clippy::cast_possible_truncation, reason = "generated indices are bounded")]
    #![allow(clippy::range_plus_one, reason = "the explicit extra step makes attempted iteration clear")]

    use bolero::TypeGenerator;
    use multitude::{Arena, LocalArena};

    #[derive(Clone, Copy, Debug, TypeGenerator)]
    enum EditOp {
        Drain {
            start: u8,
            end: u8,
            front: u8,
            back: u8,
        },
        Splice {
            start: u8,
            end: u8,
            front: u8,
            back: u8,
            replacement: u8,
        },
    }

    macro_rules! run_edits {
        ($arena:expr, $ops:expr) => {{
            let arena = $arena;
            let mut actual = arena.alloc_vec();
            let mut expected: Vec<u32> = (0_u32..12).collect();
            actual.extend(expected.iter().copied());

            for op in $ops.iter().take(24) {
                let (start, end, front, back) = match *op {
                    EditOp::Drain { start, end, front, back }
                    | EditOp::Splice {
                        start, end, front, back, ..
                    } => {
                        let start = usize::from(start) % (actual.len() + 1);
                        let end = start + usize::from(end) % (actual.len() - start + 1);
                        (start, end, front, back)
                    }
                };
                match *op {
                    EditOp::Drain { .. } => {
                        let mut actual_drain = actual.drain(start..end);
                        let mut expected_drain = expected.drain(start..end);
                        let mut actual_removed = Vec::new();
                        let mut expected_removed = Vec::new();
                        for step in 0..(front as usize + back as usize + 1) {
                            let take_back = step < back as usize;
                            actual_removed.push(if take_back { actual_drain.next_back() } else { actual_drain.next() });
                            expected_removed.push(if take_back {
                                expected_drain.next_back()
                            } else {
                                expected_drain.next()
                            });
                        }
                        assert_eq!(actual_removed, expected_removed);
                    }
                    EditOp::Splice { replacement, .. } => {
                        let replacements: Vec<_> = (0..(replacement as usize % 12)).map(|index| 1000 + index as u32).collect();
                        let mut actual_splice = actual.splice(start..end, replacements.iter().copied());
                        let mut expected_splice = expected.splice(start..end, replacements.iter().copied());
                        let mut actual_removed = Vec::new();
                        let mut expected_removed = Vec::new();
                        for step in 0..(front as usize + back as usize + 1) {
                            let take_back = step < back as usize;
                            actual_removed.push(if take_back {
                                actual_splice.next_back()
                            } else {
                                actual_splice.next()
                            });
                            expected_removed.push(if take_back {
                                expected_splice.next_back()
                            } else {
                                expected_splice.next()
                            });
                        }
                        assert_eq!(actual_removed, expected_removed);
                    }
                }
                assert_eq!(actual.as_slice(), expected);
            }

            assert_eq!(actual.as_slice(), expected);
        }};
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "Bolero reads and writes corpus files, which Miri isolation blocks; native campaigns cover this target"
    )]
    fn generated_drain_and_splice_match_std_vec() {
        bolero::check!().with_type::<Vec<EditOp>>().for_each(|ops: &Vec<EditOp>| {
            run_edits!(Arena::new(), ops);
            run_edits!(LocalArena::new(), ops);
        });
    }
}

mod bolero_panic_safety {
    #![allow(clippy::std_instead_of_core, reason = "test code uses std")]
    #![allow(clippy::std_instead_of_alloc, reason = "test code uses std")]
    #![allow(clippy::missing_panics_doc, reason = "test code")]
    #![allow(clippy::unwrap_used, reason = "test code")]
    #![allow(clippy::missing_assert_message, reason = "test assertions are self-explanatory")]
    #![allow(clippy::min_ident_chars, reason = "short names in test loops")]
    #![allow(clippy::cast_possible_truncation, reason = "test indices are bounded")]
    #![allow(clippy::clone_on_ref_ptr, reason = "tests prefer concise method-call form")]
    #![allow(clippy::panic, reason = "test deliberately injects panics to verify recovery")]
    #![allow(clippy::manual_assert, reason = "panic-injection sites are clearer with explicit panic!")]
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Arc as StdArc;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

    use bolero::TypeGenerator;
    use multitude::Arena;

    #[expect(unused_imports, reason = "common helpers are feature-dependent")]
    use crate::common;

    type Counter = StdArc<AtomicUsize>;

    struct Tracker {
        dropped: Counter,
        _payload: u64,
    }

    impl Tracker {
        fn new(created: &Counter, dropped: &Counter, payload: u64) -> Self {
            let _ = created.fetch_add(1, Ordering::Relaxed);
            Self {
                dropped: dropped.clone(),
                _payload: payload,
            }
        }
    }

    impl Drop for Tracker {
        fn drop(&mut self) {
            let _ = self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    struct ClonePanicTracker {
        created: Counter,
        dropped: Counter,
        remaining_before_panic: StdArc<AtomicI32>,
        payload: u64,
        armed: bool,
    }

    impl Clone for ClonePanicTracker {
        fn clone(&self) -> Self {
            let remaining = self.remaining_before_panic.load(Ordering::Relaxed);
            assert!(remaining > 0, "clone-panic-injection");
            self.remaining_before_panic.store(remaining - 1, Ordering::Relaxed);
            let _ = self.created.fetch_add(1, Ordering::Relaxed);
            Self {
                created: StdArc::clone(&self.created),
                dropped: StdArc::clone(&self.dropped),
                remaining_before_panic: StdArc::clone(&self.remaining_before_panic),
                payload: self.payload,
                armed: true,
            }
        }
    }

    impl Drop for ClonePanicTracker {
        fn drop(&mut self) {
            if self.armed {
                let _ = self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    impl ClonePanicTracker {
        fn unarmed_dup(&self) -> Self {
            Self {
                created: StdArc::clone(&self.created),
                dropped: StdArc::clone(&self.dropped),
                remaining_before_panic: StdArc::clone(&self.remaining_before_panic),
                payload: self.payload,
                armed: false,
            }
        }
    }

    #[derive(Clone, Copy, Debug, TypeGenerator)]
    enum Op {
        /// `alloc_slice_fill_with(len, f)` where `f` panics on iteration
        /// `panic_at` (capped to `len`). All trackers initialized before
        /// the panic must drop exactly once when the arena drops.
        FillWithPanic { len: u8, panic_at: u8, payload: u64 },
        /// `alloc_slice_clone(&[seed; len])` where the seed's `Clone`
        /// panics on the `panic_at`-th invocation.
        CloneSlicePanic { len: u8, panic_at: u8, payload: u64 },
        /// Successful `alloc_slice_fill_with`.
        FillWithOk { len: u8, payload: u64 },
        /// Successful `alloc_box`.
        AllocBox(u64),
        /// `arena.reset()`.
        Reset,
    }

    fn run_ops(ops: &[Op]) {
        let created: Counter = StdArc::new(AtomicUsize::new(0));
        let dropped: Counter = StdArc::new(AtomicUsize::new(0));

        let mut arena = Arena::new();
        for op in ops {
            match *op {
                Op::FillWithPanic { len, panic_at, payload } => {
                    let n = usize::from(len).min(32);
                    if n == 0 {
                        continue;
                    }
                    let panic_idx = usize::from(panic_at) % n;
                    let baseline_created = created.load(Ordering::Relaxed);
                    let baseline_dropped = dropped.load(Ordering::Relaxed);
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        let _slice = arena.alloc_slice_fill_with::<Tracker, _>(n, |i| {
                            if i == panic_idx {
                                panic!("fill-panic-injection");
                            }
                            Tracker::new(&created, &dropped, payload.wrapping_add(i as u64))
                        });
                    }));
                    assert_eq!(result.unwrap_err().downcast_ref::<&str>(), Some(&"fill-panic-injection"));
                    assert_eq!(created.load(Ordering::Relaxed) - baseline_created, panic_idx);
                    assert_eq!(dropped.load(Ordering::Relaxed) - baseline_dropped, panic_idx);
                }
                Op::CloneSlicePanic { len, panic_at, payload } => {
                    let n = usize::from(len).min(32);
                    if n == 0 {
                        continue;
                    }
                    let panic_idx = usize::from(panic_at) % n;
                    let panic_idx_i32 = i32::try_from(panic_idx).unwrap_or(i32::MAX);
                    let seed = ClonePanicTracker {
                        created: StdArc::clone(&created),
                        dropped: StdArc::clone(&dropped),
                        remaining_before_panic: StdArc::new(AtomicI32::new(panic_idx_i32)),
                        payload,
                        armed: false,
                    };
                    let src: Vec<ClonePanicTracker> = (0..n).map(|_| seed.unarmed_dup()).collect();
                    let baseline_created = created.load(Ordering::Relaxed);
                    let baseline_dropped = dropped.load(Ordering::Relaxed);
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        let _slice = arena.alloc_slice_clone::<ClonePanicTracker>(&src);
                    }));
                    assert_eq!(result.unwrap_err().downcast_ref::<&str>(), Some(&"clone-panic-injection"));
                    let after_created = created.load(Ordering::Relaxed);
                    let after_dropped = dropped.load(Ordering::Relaxed);
                    assert_eq!(after_created - baseline_created, panic_idx);
                    assert_eq!(after_dropped - baseline_dropped, panic_idx);
                    drop(src);
                }
                Op::FillWithOk { len, payload } => {
                    let n = usize::from(len).min(32);
                    if n == 0 {
                        continue;
                    }
                    let _slice =
                        arena.alloc_slice_fill_with::<Tracker, _>(n, |i| Tracker::new(&created, &dropped, payload.wrapping_add(i as u64)));
                }
                Op::AllocBox(payload) => {
                    let _b = arena.alloc_box(Tracker::new(&created, &dropped, payload));
                }
                Op::Reset => {
                    arena.reset();
                }
            }
        }

        drop(arena);

        let created_n = created.load(Ordering::Relaxed);
        let dropped_n = dropped.load(Ordering::Relaxed);
        assert_eq!(
            created_n, dropped_n,
            "every Tracker created must be dropped exactly once (created={created_n}, dropped={dropped_n})",
        );
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "Bolero reads and writes corpus files, which Miri isolation blocks; native campaigns and fixed panic scripts cover this target"
    )]
    fn panic_safety_invariants() {
        bolero::check!().with_type::<Vec<Op>>().for_each(|ops: &Vec<Op>| {
            run_ops(ops);
        });
    }

    #[test]
    fn fixed_panic_safety_invariants_run_under_miri() {
        run_ops(&[
            Op::FillWithPanic {
                len: 4,
                panic_at: 2,
                payload: 1,
            },
            Op::CloneSlicePanic {
                len: 4,
                panic_at: 2,
                payload: 2,
            },
            Op::FillWithOk { len: 3, payload: 3 },
            Op::AllocBox(4),
            Op::Reset,
        ]);
    }
}
