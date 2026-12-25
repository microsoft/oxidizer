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

#[test]
fn local_string_exposes_standard_path_traits() {
    use std::ffi::OsStr;
    use std::path::Path;

    use multitude::LocalArena;

    let arena = LocalArena::new();
    let mut text = arena.alloc_string();
    text.push_str("path");
    text[0..1].make_ascii_uppercase();
    let os: &OsStr = text.as_ref();
    let path: &Path = text.as_ref();
    assert_eq!(os, OsStr::new("Path"));
    assert_eq!(path, Path::new("Path"));
}
mod arena_vec {
    use core::cmp::Ordering;

    use multitude::Arena;
    use multitude::vec::{CollectIn, Vec};
    use multitude_testing::{FailingAllocator, hash_of};
    mod io_write {
        use std::io::Write as _;

        use multitude::Arena;

        #[test]
        fn write_returns_buf_len() {
            let arena = Arena::new();
            let mut v = arena.alloc_vec::<u8>();
            let n = v.write(b"hello").unwrap();
            assert_eq!(n, 5);
            assert_eq!(v.as_slice(), b"hello");
        }

        #[test]
        fn write_all_appends_full_buffer() {
            let arena = Arena::new();
            let mut v = arena.alloc_vec::<u8>();
            v.write_all(b"hello, ").unwrap();
            v.write_all(b"world").unwrap();
            assert_eq!(v.as_slice(), b"hello, world");
        }

        #[test]
        fn flush_is_a_noop() {
            let arena = Arena::new();
            let mut v = arena.alloc_vec::<u8>();
            v.write_all(b"x").unwrap();
            v.flush().unwrap();
            assert_eq!(v.as_slice(), b"x");
        }

        #[test]
        fn write_zero_length_buffer() {
            let arena = Arena::new();
            let mut v = arena.alloc_vec::<u8>();
            let n = v.write(&[]).unwrap();
            assert_eq!(n, 0);
            assert!(v.is_empty());
            v.write_all(&[]).unwrap();
            assert!(v.is_empty());
        }

        #[test]
        fn write_macro_formats_into_vec() {
            let arena = Arena::new();
            let mut v = arena.alloc_vec::<u8>();
            let s = String::from("hi");
            write!(&mut v, "x={} y={}", 7, s).unwrap();
            assert_eq!(v.as_slice(), b"x=7 y=hi");
        }

        #[test]
        fn write_macro_with_only_args() {
            let arena = Arena::new();
            let mut v = arena.alloc_vec::<u8>();
            let n: u32 = 100;
            write!(&mut v, "n={n}").unwrap();
            assert_eq!(v.as_slice(), b"n=100");
        }

        #[test]
        fn writeln_macro_appends_newline() {
            let arena = Arena::new();
            let mut v = arena.alloc_vec::<u8>();
            writeln!(&mut v, "line").unwrap();
            assert_eq!(v.as_slice(), b"line\n");
        }

        #[test]
        fn std_io_copy_into_arena_vec() {
            let arena = Arena::new();
            let mut v = arena.alloc_vec::<u8>();
            let src = b"copy me through std::io::copy";
            let mut reader: &[u8] = src;
            let n = std::io::copy(&mut reader, &mut v).unwrap();
            assert_eq!(usize::try_from(n).unwrap(), src.len());
            assert_eq!(v.as_slice(), src);
        }

        #[test]
        fn many_small_writes_grow_the_buffer() {
            let arena = Arena::new();
            let mut v = arena.alloc_vec::<u8>();
            let n = 32;
            for _ in 0..n {
                v.write_all(b"abcdefgh").unwrap();
            }
            assert_eq!(v.len(), 8 * n);
            assert_eq!(&v.as_slice()[..8], b"abcdefgh");
            assert_eq!(&v.as_slice()[(8 * n - 8)..], b"abcdefgh");
        }

        #[test]
        fn serde_json_writes_into_arena_vec() {
            let arena = Arena::new();
            let mut v = arena.alloc_vec::<u8>();
            let value = serde_json::json!({ "a": 1, "b": [true, false] });
            serde_json::to_writer(&mut v, &value).unwrap();
            let s = std::str::from_utf8(v.as_slice()).unwrap();
            let parsed: serde_json::Value = serde_json::from_str(s).unwrap();
            assert_eq!(parsed, value);
        }
    }
}
mod local_vec_coverage {
    use core::borrow::{Borrow, BorrowMut};
    use core::cmp::Ordering;
    use core::ops::Bound;
    use core::ptr::NonNull;
    use std::borrow::Cow;
    use std::cell::Cell;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;

    use multitude::vec::{LocalCollectIn as _, LocalFromIteratorIn, LocalVec};
    use multitude::{LocalArena, LocalFromIn as _};
    use multitude_testing::FailingAllocator;
    #[test]
    fn std_write_trait_appends_flushes_and_accepts_empty_input() {
        use std::io::Write as _;

        let arena = LocalArena::new();
        let mut values = arena.alloc_vec::<u8>();
        assert_eq!(values.write(b"hello").unwrap(), 5);
        values.write_all(b" world").unwrap();
        assert_eq!(values.write(&[]).unwrap(), 0);
        values.write_all(&[]).unwrap();
        values.flush().unwrap();
        assert_eq!(values.as_slice(), b"hello world");
    }
}
mod multitude_arena {
    use allocator_api2::alloc::Global;
    use multitude::Arena;
    use multitude_testing as common;
    #[test]
    fn try_alloc_arc_with_needs_drop_value_runs_drop_on_arena_teardown() {
        use std::sync::Mutex;

        struct D(&'static Mutex<u32>);
        impl Drop for D {
            fn drop(&mut self) {
                *self.0.lock().unwrap() += 1;
            }
        }

        static DROPS: Mutex<u32> = Mutex::new(0);
        let baseline = *DROPS.lock().unwrap();
        let arena = Arena::<Global>::new();
        let a = arena.try_alloc_arc(D(&DROPS)).unwrap();
        drop(a);
        drop(arena);
        assert_eq!(
            *DROPS.lock().unwrap() - baseline,
            1,
            "needs-drop arc fast path must install a real drop shim"
        );
    }
    #[test]
    #[cfg_attr(
        miri,
        ignore = "crosses the u16 drop-count boundary; native and cargo careful runs cover the full length, while shorter slice ownership tests run under Miri"
    )]
    fn alloc_slice_fill_with_arc_drop_long_succeeds() {
        #[derive(Clone)]
        struct D;
        #[expect(clippy::empty_drop, reason = "Drop impl makes needs_drop::<D>() true")]
        impl Drop for D {
            fn drop(&mut self) {}
        }
        let arena = Arena::<Global>::new();
        let arc = arena.alloc_slice_fill_with_arc(u16::MAX as usize + 1, |_| D);
        assert_eq!(arc.len(), u16::MAX as usize + 1);
    }
    #[test]
    fn alloc_with_closure_induced_eviction_commits_drop_entry() {
        use std::sync::Arc as StdArc;
        use std::sync::atomic::{AtomicU32, Ordering};

        // `Send` drop type (the deferred-drop `alloc_with` path requires
        // `T: Send`; a `!Send` value here would be a soundness hazard at
        // cross-thread arena teardown).
        struct D(StdArc<AtomicU32>);
        impl Drop for D {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let drops = StdArc::new(AtomicU32::new(0));
        let arena = Arena::builder().max_normal_alloc(4096).build();
        // Warm up so the outer `alloc_with` below takes the fast path
        // (the cold slow path bypasses the eviction-commit branch).
        let _ = arena.alloc::<u64>(0);
        let counter = drops.clone();
        let arena_ref = &arena;
        let outer = arena.alloc_with(move || {
            // Fill the current chunk so the OUTER allocation's
            // reserved slot ends up in a chunk that gets evicted before
            // the closure returns. The outer must then take the
            // `commit_alloc_after_eviction` branch.
            #[cfg(miri)]
            {
                // This normal uninitialized allocation exceeds the warmed
                // starter chunk's remaining capacity but remains below the
                // oversized-allocation cutover, forcing a normal refill that
                // evicts the reserved chunk.
                let _evict = arena_ref.alloc_uninit::<[u8; 1024]>();
            }
            #[cfg(not(miri))]
            {
                for _ in 0..2048_u32 {
                    let _ = arena_ref.alloc::<u64>(0);
                }
            }
            D(counter)
        });
        drop(outer);
        drop(arena);
        assert_eq!(drops.load(Ordering::Relaxed), 1, "outer D's drop must run via eviction commit path");
    }
    #[test]
    #[should_panic(expected = "multitude: allocation failed:")]
    fn alloc_slice_copy_panics_when_refill_fails() {
        let alloc = common::FailingAllocator::new(1);
        let arena = Arena::new_in(alloc);
        // Consume the first chunk's bump space, then force a refill that
        // the exhausted allocator cannot satisfy.
        let _filler = arena.alloc_slice_fill_with::<u8, _>(256, |_| 0);
        let src: std::vec::Vec<u8> = std::vec![0_u8; 4096];
        let _ = arena.alloc_slice_copy(&*src);
    }
}
