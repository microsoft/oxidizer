// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.
#![allow(missing_docs, reason = "benchmark code")]
#![allow(
    clippy::allow_attributes,
    clippy::assertions_on_result_states,
    clippy::borrow_as_ptr,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::clone_on_ref_ptr,
    clippy::collection_is_never_read,
    clippy::doc_markdown,
    clippy::items_after_statements,
    clippy::many_single_char_names,
    clippy::missing_panics_doc,
    clippy::unwrap_used,
    missing_debug_implementations,
    reason = "benchmark code"
)]
#![expect(
    clippy::exit,
    clippy::missing_docs_in_private_items,
    unused_qualifications,
    reason = "Triggered by Gungraun macro expansion (emitted for every platform; Gungraun itself only runs on Linux)."
)]

//! Consolidated Criterion and Gungraun benchmark suite for plurality.

use std::hint::black_box;

use criterion::Criterion;
use gungraun::{Callgrind, CallgrindMetrics, LibraryBenchmarkConfig};

#[path = "plurality_ops_common/mod.rs"]
mod ops;

#[cfg(target_os = "linux")]
#[path = "pool_comparison/shared.rs"]
mod pool_shared;

const N: u64 = 1000;

const CHURN_COUNT: u64 = 10_000;

macro_rules! alloc_benchmark {
    ($const_name:ident, $fn_name:ident, $label:literal) => {
        #[metabench::benchmark($const_name, "alloc", $label)]
        #[bench::run(ops::setup_pool(ops::CAP))]
        fn $fn_name(pool: plurality::Pool<ops::Obj>) -> plurality::Pool<ops::Obj> {
            ops::$fn_name(black_box(&pool), 0);
            pool
        }
    };
    ($const_name:ident, $fn_name:ident, $label:literal, $setup:expr, $ty:ty) => {
        #[metabench::benchmark($const_name, "alloc", $label)]
        #[bench::run($setup)]
        fn $fn_name(pool: $ty) -> $ty {
            ops::$fn_name(black_box(&pool), 0);
            pool
        }
    };
}

alloc_benchmark!(ALLOC_BOX_VAL, box_val, "box_val");
alloc_benchmark!(ALLOC_BOX_WITH, box_with, "box_with");
alloc_benchmark!(ALLOC_BOX_UNINIT, box_uninit, "box_uninit");
alloc_benchmark!(ALLOC_BOX_UNSIZE, box_unsize, "box_unsize");
alloc_benchmark!(ALLOC_ARC_UNSIZE, arc_unsize, "arc_unsize");
alloc_benchmark!(ALLOC_ARC_VAL, arc_val, "arc_val");
alloc_benchmark!(ALLOC_ARC_WITH, arc_with, "arc_with");
alloc_benchmark!(ALLOC_ARC_UNINIT, arc_uninit, "arc_uninit");
alloc_benchmark!(ALLOC_ALLOC_VAL, alloc_val, "alloc_val");
alloc_benchmark!(ALLOC_ALLOC_WITH, alloc_with, "alloc_with");
alloc_benchmark!(ALLOC_ALLOC_UNINIT, alloc_uninit, "alloc_uninit");
alloc_benchmark!(ALLOC_RC_VAL, rc_val, "rc_val");
alloc_benchmark!(ALLOC_RC_WITH, rc_with, "rc_with");
alloc_benchmark!(ALLOC_RC_UNINIT, rc_uninit, "rc_uninit");
alloc_benchmark!(ALLOC_RC_ALLOC_CLONE_DROP, rc_alloc_clone_drop, "rc_alloc_clone_drop");
alloc_benchmark!(
    ALLOC_LOCAL_BOX_VAL,
    local_box_val,
    "local_box_val",
    ops::setup_local_pool(ops::CAP),
    plurality::LocalPool<ops::Obj>
);
alloc_benchmark!(
    ALLOC_LOCAL_RC_ALLOC_CLONE_DROP,
    local_rc_alloc_clone_drop,
    "local_rc_alloc_clone_drop",
    ops::setup_local_pool(ops::CAP),
    plurality::LocalPool<ops::Obj>
);
alloc_benchmark!(
    ALLOC_LOCAL_BOX_WITH,
    local_box_with,
    "local_box_with",
    ops::setup_local_pool(ops::CAP),
    plurality::LocalPool<ops::Obj>
);
alloc_benchmark!(
    ALLOC_LOCAL_BOX_UNINIT,
    local_box_uninit,
    "local_box_uninit",
    ops::setup_local_pool(ops::CAP),
    plurality::LocalPool<ops::Obj>
);
alloc_benchmark!(
    ALLOC_LOCAL_BOX_UNSIZE,
    local_box_unsize,
    "local_box_unsize",
    ops::setup_local_pool(ops::CAP),
    plurality::LocalPool<ops::Obj>
);
alloc_benchmark!(
    ALLOC_LOCAL_ALLOC_VAL,
    local_alloc_val,
    "local_alloc_val",
    ops::setup_local_pool(ops::CAP),
    plurality::LocalPool<ops::Obj>
);
alloc_benchmark!(
    ALLOC_LOCAL_ALLOC_WITH,
    local_alloc_with,
    "local_alloc_with",
    ops::setup_local_pool(ops::CAP),
    plurality::LocalPool<ops::Obj>
);
alloc_benchmark!(
    ALLOC_LOCAL_ALLOC_UNINIT,
    local_alloc_uninit,
    "local_alloc_uninit",
    ops::setup_local_pool(ops::CAP),
    plurality::LocalPool<ops::Obj>
);
alloc_benchmark!(
    ALLOC_LOCAL_RC_VAL,
    local_rc_val,
    "local_rc_val",
    ops::setup_local_pool(ops::CAP),
    plurality::LocalPool<ops::Obj>
);
alloc_benchmark!(
    ALLOC_LOCAL_RC_WITH,
    local_rc_with,
    "local_rc_with",
    ops::setup_local_pool(ops::CAP),
    plurality::LocalPool<ops::Obj>
);
alloc_benchmark!(
    ALLOC_LOCAL_RC_UNINIT,
    local_rc_uninit,
    "local_rc_uninit",
    ops::setup_local_pool(ops::CAP),
    plurality::LocalPool<ops::Obj>
);
alloc_benchmark!(
    ALLOC_MULTI_BOX_VAL,
    multi_box_val,
    "multi_box_val",
    ops::setup_multi_pool(ops::CAP),
    plurality::MultiPool
);
alloc_benchmark!(
    ALLOC_MULTI_BOX_VAL_SPREAD,
    multi_box_val_spread,
    "multi_box_val_spread",
    ops::setup_multi_pool_spread(ops::CAP),
    plurality::MultiPool
);
alloc_benchmark!(
    ALLOC_MULTI_BOX_VAL_MISS,
    multi_box_val_miss,
    "multi_box_val_miss",
    ops::setup_multi_pool_miss(ops::CAP),
    plurality::MultiPool
);
alloc_benchmark!(
    ALLOC_LOCAL_MULTI_BOX_VAL,
    local_multi_box_val,
    "local_multi_box_val",
    ops::setup_local_multi_pool(ops::CAP),
    plurality::LocalMultiPool
);
alloc_benchmark!(
    ALLOC_LOCAL_MULTI_BOX_VAL_SPREAD,
    local_multi_box_val_spread,
    "local_multi_box_val_spread",
    ops::setup_local_multi_pool_spread(ops::CAP),
    plurality::LocalMultiPool
);
alloc_benchmark!(
    ALLOC_LOCAL_MULTI_BOX_VAL_MISS,
    local_multi_box_val_miss,
    "local_multi_box_val_miss",
    ops::setup_local_multi_pool_miss(ops::CAP),
    plurality::LocalMultiPool
);

#[metabench::benchmark(CLONE_ARC_CLONE, "clone", "arc_clone")]
#[bench::run(ops::setup_arc(ops::CAP))]
fn arc_clone(setup: (plurality::Pool<ops::Obj>, plurality::Arc<ops::Obj>)) -> (plurality::Pool<ops::Obj>, plurality::Arc<ops::Obj>) {
    ops::arc_clone(black_box(&setup.1));
    setup
}

#[metabench::benchmark(CLONE_RC_CLONE, "clone", "rc_clone")]
#[bench::run(ops::setup_rc(ops::CAP))]
fn rc_clone(setup: (plurality::Pool<ops::Obj>, plurality::Rc<ops::Obj>)) -> (plurality::Pool<ops::Obj>, plurality::Rc<ops::Obj>) {
    ops::rc_clone(black_box(&setup.1));
    setup
}

#[metabench::benchmark(CLONE_LOCAL_RC_CLONE, "clone", "local_rc_clone")]
#[bench::run(ops::setup_local_rc(ops::CAP))]
fn local_rc_clone(
    setup: (plurality::LocalPool<ops::Obj>, plurality::LocalRc<ops::Obj>),
) -> (plurality::LocalPool<ops::Obj>, plurality::LocalRc<ops::Obj>) {
    ops::local_rc_clone(black_box(&setup.1));
    setup
}

#[metabench::benchmark(DYN_BOX_PLURALITY_BOX, "dyn_box", "plurality_box")]
#[bench::run(ops::setup_plurality(ops::CAP))]
fn plurality_box(pool: plurality::Pool<ops::Obj>) -> plurality::Pool<ops::Obj> {
    ops::plurality_box(black_box(&pool), 0);
    pool
}

#[metabench::benchmark(DYN_BOX_PLURALITY_MULTI_BOX, "dyn_box", "plurality_multi_box")]
#[bench::run(ops::setup_plurality_multi(ops::CAP))]
fn plurality_multi_box(pool: plurality::MultiPool) -> plurality::MultiPool {
    ops::plurality_multi_box(black_box(&pool), 0);
    pool
}

#[metabench::benchmark(DYN_BOX_PLURALITY_LOCAL_BOX, "dyn_box", "plurality_local_box")]
#[bench::run(ops::setup_plurality_local(ops::CAP))]
fn plurality_local_box(pool: plurality::LocalPool<ops::Obj>) -> plurality::LocalPool<ops::Obj> {
    ops::plurality_local_box(black_box(&pool), 0);
    pool
}

#[metabench::benchmark(DYN_BOX_PLURALITY_LOCAL_MULTI_BOX, "dyn_box", "plurality_local_multi_box")]
#[bench::run(ops::setup_plurality_local_multi(ops::CAP))]
fn plurality_local_multi_box(pool: plurality::LocalMultiPool) -> plurality::LocalMultiPool {
    ops::plurality_local_multi_box(black_box(&pool), 0);
    pool
}

#[metabench::benchmark(DYN_BOX_STD_BOX, "dyn_box", "std_box")]
#[bench::run(ops::setup_std_box(ops::CAP))]
fn std_box(_setup: ()) {
    ops::std_box(0);
}

macro_rules! pool_benchmark {
    ($const_name:ident, $wrapper:ident, $op:path, $label:literal, $setup:expr, $ty:ty) => {
        #[metabench::benchmark($const_name, "pool_comparison/churn", $label)]
        #[bench::run($setup)]
        fn $wrapper(pool: $ty) -> $ty {
            for i in 0..CHURN_COUNT {
                $op(black_box(&pool), i);
            }
            pool
        }
    };
    (mut $const_name:ident, $wrapper:ident, $op:path, $label:literal, $setup:expr, $ty:ty) => {
        #[metabench::benchmark($const_name, "pool_comparison/churn", $label)]
        #[bench::run($setup)]
        fn $wrapper(mut pool: $ty) -> $ty {
            for i in 0..CHURN_COUNT {
                $op(black_box(&mut pool), i);
            }
            pool
        }
    };
}

pool_benchmark!(
    POOL_COMPARISON_CHURN_PLURALITY_BOX,
    pool_plurality_box,
    ops::box_val,
    "plurality_box",
    ops::setup_pool(ops::CAP),
    plurality::Pool<ops::Obj>
);
pool_benchmark!(
    POOL_COMPARISON_CHURN_PLURALITY_ALLOC,
    pool_plurality_alloc,
    ops::alloc_val,
    "plurality_alloc",
    ops::setup_pool(ops::CAP),
    plurality::Pool<ops::Obj>
);
pool_benchmark!(
    POOL_COMPARISON_CHURN_PLURALITY_LOCAL_BOX,
    pool_plurality_local_box,
    ops::local_box_val,
    "plurality_local_box",
    ops::setup_local_pool(ops::CAP),
    plurality::LocalPool<ops::Obj>
);
pool_benchmark!(
    POOL_COMPARISON_CHURN_PLURALITY_LOCAL_ALLOC,
    pool_plurality_local_alloc,
    ops::local_alloc_val,
    "plurality_local_alloc",
    ops::setup_local_pool(ops::CAP),
    plurality::LocalPool<ops::Obj>
);
#[cfg(target_os = "linux")]
pool_benchmark!(
    POOL_COMPARISON_CHURN_PLURALITY_RC,
    pool_plurality_rc_alloc_clone_drop,
    pool_shared::plurality_rc_alloc_clone_drop,
    "plurality_rc_alloc_clone_drop",
    pool_shared::setup_plurality(pool_shared::CAP),
    plurality::Pool<pool_shared::Obj>
);
#[cfg(target_os = "linux")]
pool_benchmark!(
    POOL_COMPARISON_CHURN_PLURALITY_LOCAL_RC,
    pool_plurality_local_rc_alloc_clone_drop,
    pool_shared::plurality_local_rc_alloc_clone_drop,
    "plurality_local_rc_alloc_clone_drop",
    pool_shared::setup_local_plurality(pool_shared::CAP),
    plurality::LocalPool<pool_shared::Obj>
);
#[cfg(target_os = "linux")]
pool_benchmark!(
    mut POOL_COMPARISON_CHURN_SLAB_INSERT_REMOVE,
    pool_slab_insert_remove,
    pool_shared::slab_insert_remove,
    "slab_insert_remove",
    pool_shared::setup_slab(pool_shared::CAP),
    slab::Slab<pool_shared::Obj>
);
#[cfg(target_os = "linux")]
pool_benchmark!(
    POOL_COMPARISON_CHURN_SHARDED_SLAB_INSERT_REMOVE,
    pool_sharded_slab_insert_remove,
    pool_shared::sharded_slab_insert_remove,
    "sharded_slab_insert_remove",
    pool_shared::setup_sharded_slab(pool_shared::CAP),
    sharded_slab::Slab<pool_shared::Obj>
);
#[cfg(target_os = "linux")]
pool_benchmark!(
    mut POOL_COMPARISON_CHURN_SLOTMAP_INSERT_REMOVE,
    pool_slotmap_insert_remove,
    pool_shared::slotmap_insert_remove,
    "slotmap_insert_remove",
    pool_shared::setup_slotmap(pool_shared::CAP),
    slotmap::SlotMap<slotmap::DefaultKey, pool_shared::Obj>
);
#[cfg(target_os = "linux")]
pool_benchmark!(
    POOL_COMPARISON_CHURN_OBJECT_POOL_PULL,
    pool_object_pool_pull,
    pool_shared::object_pool_pull,
    "object_pool_pull",
    pool_shared::setup_object_pool(pool_shared::CAP),
    object_pool::Pool<pool_shared::Obj>
);
#[cfg(target_os = "linux")]
pool_benchmark!(
    POOL_COMPARISON_CHURN_OPOOL_GET,
    pool_opool_get,
    pool_shared::opool_get,
    "opool_get",
    pool_shared::setup_opool(pool_shared::CAP),
    opool::Pool<pool_shared::ObjAllocator, pool_shared::Obj>
);
#[cfg(target_os = "linux")]
pool_benchmark!(
    POOL_COMPARISON_CHURN_DEADPOOL_GET,
    pool_deadpool_get,
    pool_shared::deadpool_get,
    "deadpool_get",
    pool_shared::setup_deadpool(pool_shared::CAP),
    deadpool::unmanaged::Pool<pool_shared::Obj>
);
mod graph_churn {
    use core::ops::Deref;
    use std::alloc::{GlobalAlloc, Layout};
    use std::ptr::NonNull;
    use std::time::Duration;

    use plurality::Pool;

    pub(super) const DEG: usize = 8;
    pub(super) const CAP: usize = 250_000;
    pub(super) const TARGET_INSERTS: usize = 1_000_000;
    const ITERS: usize = 5;

    #[derive(Clone)]
    pub(super) struct Node {
        id: u64,
        payload: [u64; 6],
        degree: u32,
        neighbors: [u32; DEG],
    }

    #[derive(Clone)]
    pub(super) enum Op {
        Insert {
            slot: u32,
            id: u64,
            degree: u8,
            neighbors: [u32; DEG],
        },
        Remove {
            slot: u32,
        },
    }

    pub(super) struct Scenario {
        ops: Box<[Op]>,
        checksum: u64,
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    struct MiBox(NonNull<Node>);

    impl Deref for MiBox {
        type Target = Node;

        fn deref(&self) -> &Self::Target {
            // SAFETY: `self.0` points to a live, initialized `Node` owned by this handle.
            unsafe { self.0.as_ref() }
        }
    }

    impl Drop for MiBox {
        fn drop(&mut self) {
            let layout = Layout::new::<Node>();
            // SAFETY: this handle allocated `self.0` with MiMalloc using `layout` and drops it once.
            unsafe {
                GlobalAlloc::dealloc(&mimalloc::MiMalloc, self.0.cast().as_ptr(), layout);
            }
        }
    }

    #[allow(clippy::cast_ptr_alignment, reason = "MiMalloc honors the requested layout alignment.")]
    fn mibox(node: Node) -> MiBox {
        let layout = Layout::new::<Node>();
        // SAFETY: MiMalloc allocates a block for exactly one `Node` with `layout`'s size and alignment.
        let ptr = unsafe { GlobalAlloc::alloc(&mimalloc::MiMalloc, layout).cast::<Node>() };
        let ptr = NonNull::new(ptr).expect("mimalloc returned null for Node allocation");
        // SAFETY: `ptr` is valid for writes of one `Node` and is not yet initialized.
        unsafe {
            ptr.as_ptr().write(node);
        }
        MiBox(ptr)
    }

    fn generate_ops() -> Vec<Op> {
        let mut rng = Rng(0x0C0F_FEE1_2345_6789);
        let mut free: Vec<u32> = (0..CAP as u32).rev().collect();
        let mut live: Vec<u32> = Vec::with_capacity(CAP);
        let mut ops: Vec<Op> = Vec::with_capacity(TARGET_INSERTS * 2);
        let mut inserts = 0usize;
        let mut next_id = 0u64;

        while inserts < TARGET_INSERTS {
            let do_insert = if live.is_empty() {
                true
            } else if free.is_empty() {
                false
            } else {
                rng.below(100) < 60
            };

            if do_insert {
                let slot = free.pop().expect("free slot available");
                let mut neighbors = [0u32; DEG];
                let mut degree = 0u8;
                if !live.is_empty() {
                    let k = rng.below(DEG as u64 + 1) as usize;
                    for n in neighbors.iter_mut().take(k) {
                        *n = live[rng.below(live.len() as u64) as usize];
                        degree += 1;
                    }
                }
                ops.push(Op::Insert {
                    slot,
                    id: next_id,
                    degree,
                    neighbors,
                });
                next_id += 1;
                live.push(slot);
                inserts += 1;
            } else {
                let i = rng.below(live.len() as u64) as usize;
                let slot = live.swap_remove(i);
                free.push(slot);
                ops.push(Op::Remove { slot });
            }
        }

        ops
    }

    fn replay<H, F>(ops: &[Op], mut make: F) -> (Duration, u64)
    where
        H: Deref<Target = Node>,
        F: FnMut(Node) -> H,
    {
        let mut slab: Vec<Option<H>> = Vec::with_capacity(CAP);
        slab.resize_with(CAP, || None);
        let mut checksum = 0u64;

        let start = std::time::Instant::now();
        for op in ops {
            match *op {
                Op::Insert {
                    slot,
                    id,
                    degree,
                    neighbors,
                } => {
                    let mut acc = id;
                    for &nb in &neighbors[..degree as usize] {
                        if let Some(node) = &slab[nb as usize] {
                            acc ^= node.id.wrapping_mul(0x0000_0100_0000_01B3);
                        }
                    }
                    let node = Node {
                        id,
                        payload: [acc, id, !id, acc ^ id, 0, 0],
                        degree: u32::from(degree),
                        neighbors,
                    };
                    checksum = checksum.wrapping_add(acc);
                    slab[slot as usize] = Some(make(node));
                }
                Op::Remove { slot } => {
                    if let Some(node) = slab[slot as usize].take() {
                        checksum ^= node.id.rotate_left(node.degree & 63) ^ node.payload[0] ^ u64::from(node.neighbors[0]);
                    }
                }
            }
        }
        for entry in &mut slab {
            if let Some(node) = entry.take() {
                checksum ^= node.id ^ node.payload[1];
            }
        }
        (start.elapsed(), checksum)
    }

    pub(super) fn prepare() -> Scenario {
        let ops = generate_ops().into_boxed_slice();
        let scenario = Scenario { ops, checksum: 0 };
        let (_, std_checksum) = bench_mimalloc(&scenario);
        let (_, pool_checksum) = bench_pool(&scenario);
        assert_eq!(
            std_checksum, pool_checksum,
            "shared graph-churn workload must produce identical checksums"
        );
        Scenario {
            ops: scenario.ops,
            checksum: std_checksum,
        }
    }

    pub(super) fn expected_checksum(scenario: &Scenario) -> u64 {
        scenario.checksum
    }

    pub(super) fn bench_pool(scenario: &Scenario) -> (Duration, u64) {
        let mut best = Duration::MAX;
        let mut checksum = 0;
        for _ in 0..ITERS {
            let pool = Pool::<Node>::builder().chunk_size(8192).build();
            let (elapsed, sum) = replay(&scenario.ops, |node| pool.alloc_box(node));
            best = best.min(elapsed);
            checksum = sum;
        }
        (best, checksum)
    }

    pub(super) fn bench_mimalloc(scenario: &Scenario) -> (Duration, u64) {
        let mut best = Duration::MAX;
        let mut checksum = 0;
        for _ in 0..ITERS {
            let (elapsed, sum) = replay(&scenario.ops, mibox);
            best = best.min(elapsed);
            checksum = sum;
        }
        (best, checksum)
    }
}

#[expect(clippy::too_many_lines, reason = "preserving the original benchmark group layout")]
fn criterion_benchmarks(criterion: &mut Criterion) {
    let pool = ops::setup_pool(ops::CAP);
    let local_pool = ops::setup_local_pool(ops::CAP);
    let multi = ops::setup_multi_pool(ops::CAP);
    let local_multi = ops::setup_local_multi_pool(ops::CAP);
    let multi_spread = ops::setup_multi_pool_spread(ops::CAP);
    let local_multi_spread = ops::setup_local_multi_pool_spread(ops::CAP);

    let mut alloc = criterion.benchmark_group(ALLOC_BOX_VAL.group_name());
    macro_rules! alloc_loop {
        ($const_name:ident, $op:ident, $pool:expr) => {
            alloc.bench_function($const_name.benchmark_name(), |bencher| {
                bencher.iter(|| {
                    for i in 0..N {
                        ops::$op(black_box($pool), i);
                    }
                });
            });
        };
    }
    alloc_loop!(ALLOC_BOX_VAL, box_val, &pool);
    alloc_loop!(ALLOC_BOX_WITH, box_with, &pool);
    alloc_loop!(ALLOC_BOX_UNINIT, box_uninit, &pool);
    alloc_loop!(ALLOC_BOX_UNSIZE, box_unsize, &pool);
    alloc_loop!(ALLOC_ARC_UNSIZE, arc_unsize, &pool);
    alloc_loop!(ALLOC_ARC_VAL, arc_val, &pool);
    alloc_loop!(ALLOC_ARC_WITH, arc_with, &pool);
    alloc_loop!(ALLOC_ARC_UNINIT, arc_uninit, &pool);
    alloc_loop!(ALLOC_ALLOC_VAL, alloc_val, &pool);
    alloc_loop!(ALLOC_ALLOC_WITH, alloc_with, &pool);
    alloc_loop!(ALLOC_ALLOC_UNINIT, alloc_uninit, &pool);
    alloc_loop!(ALLOC_RC_VAL, rc_val, &pool);
    alloc_loop!(ALLOC_RC_WITH, rc_with, &pool);
    alloc_loop!(ALLOC_RC_UNINIT, rc_uninit, &pool);
    alloc_loop!(ALLOC_RC_ALLOC_CLONE_DROP, rc_alloc_clone_drop, &pool);
    alloc_loop!(ALLOC_LOCAL_BOX_VAL, local_box_val, &local_pool);
    alloc_loop!(ALLOC_LOCAL_BOX_WITH, local_box_with, &local_pool);
    alloc_loop!(ALLOC_LOCAL_BOX_UNINIT, local_box_uninit, &local_pool);
    alloc_loop!(ALLOC_LOCAL_BOX_UNSIZE, local_box_unsize, &local_pool);
    alloc_loop!(ALLOC_LOCAL_ALLOC_VAL, local_alloc_val, &local_pool);
    alloc_loop!(ALLOC_LOCAL_ALLOC_WITH, local_alloc_with, &local_pool);
    alloc_loop!(ALLOC_LOCAL_ALLOC_UNINIT, local_alloc_uninit, &local_pool);
    alloc_loop!(ALLOC_LOCAL_RC_VAL, local_rc_val, &local_pool);
    alloc_loop!(ALLOC_LOCAL_RC_WITH, local_rc_with, &local_pool);
    alloc_loop!(ALLOC_LOCAL_RC_UNINIT, local_rc_uninit, &local_pool);
    alloc_loop!(ALLOC_LOCAL_RC_ALLOC_CLONE_DROP, local_rc_alloc_clone_drop, &local_pool);
    alloc_loop!(ALLOC_MULTI_BOX_VAL, multi_box_val, &multi);
    alloc_loop!(ALLOC_LOCAL_MULTI_BOX_VAL, local_multi_box_val, &local_multi);
    alloc_loop!(ALLOC_MULTI_BOX_VAL_SPREAD, multi_box_val_spread, &multi_spread);
    alloc_loop!(ALLOC_LOCAL_MULTI_BOX_VAL_SPREAD, local_multi_box_val_spread, &local_multi_spread);
    alloc.bench_function(ALLOC_MULTI_BOX_VAL_MISS.benchmark_name(), |bencher| {
        bencher.iter_batched(
            || ops::setup_multi_pool_miss(ops::CAP),
            |pool| {
                ops::multi_box_val_miss(black_box(&pool), 0);
                pool
            },
            criterion::BatchSize::LargeInput,
        );
    });
    alloc.bench_function(ALLOC_LOCAL_MULTI_BOX_VAL_MISS.benchmark_name(), |bencher| {
        bencher.iter_batched(
            || ops::setup_local_multi_pool_miss(ops::CAP),
            |pool| {
                ops::local_multi_box_val_miss(black_box(&pool), 0);
                pool
            },
            criterion::BatchSize::LargeInput,
        );
    });
    alloc.finish();

    let (_arc_pool, arc_base) = ops::setup_arc(ops::CAP);
    let (_rc_pool, rc_base) = ops::setup_rc(ops::CAP);
    let (_local_rc_pool, local_rc_base) = ops::setup_local_rc(ops::CAP);
    let mut clone = criterion.benchmark_group(CLONE_ARC_CLONE.group_name());
    clone.bench_function(CLONE_ARC_CLONE.benchmark_name(), |bencher| {
        bencher.iter(|| {
            for _ in 0..N {
                ops::arc_clone(black_box(&arc_base));
            }
        });
    });
    clone.bench_function(CLONE_RC_CLONE.benchmark_name(), |bencher| {
        bencher.iter(|| {
            for _ in 0..N {
                ops::rc_clone(black_box(&rc_base));
            }
        });
    });
    clone.bench_function(CLONE_LOCAL_RC_CLONE.benchmark_name(), |bencher| {
        bencher.iter(|| {
            for _ in 0..N {
                ops::local_rc_clone(black_box(&local_rc_base));
            }
        });
    });
    clone.finish();

    let plurality = ops::setup_plurality(ops::CAP);
    let plurality_multi = ops::setup_plurality_multi(ops::CAP);
    let plurality_local = ops::setup_plurality_local(ops::CAP);
    let plurality_local_multi = ops::setup_plurality_local_multi(ops::CAP);
    ops::setup_std_box(ops::CAP);

    let mut dyn_box = criterion.benchmark_group(DYN_BOX_PLURALITY_BOX.group_name());
    macro_rules! dyn_loop {
        ($const_name:ident, $op:ident, $pool:expr) => {
            dyn_box.bench_function($const_name.benchmark_name(), |bencher| {
                bencher.iter(|| {
                    for i in 0..N {
                        ops::$op(black_box($pool), i);
                    }
                });
            });
        };
    }
    dyn_loop!(DYN_BOX_PLURALITY_BOX, plurality_box, &plurality);
    dyn_loop!(DYN_BOX_PLURALITY_MULTI_BOX, plurality_multi_box, &plurality_multi);
    dyn_loop!(DYN_BOX_PLURALITY_LOCAL_BOX, plurality_local_box, &plurality_local);
    dyn_loop!(DYN_BOX_PLURALITY_LOCAL_MULTI_BOX, plurality_local_multi_box, &plurality_local_multi);
    dyn_box.bench_function(DYN_BOX_STD_BOX.benchmark_name(), |bencher| {
        bencher.iter(|| {
            for i in 0..N {
                ops::std_box(i);
            }
        });
    });
    dyn_box.finish();

    #[cfg(target_os = "linux")]
    {
        let plurality = pool_shared::setup_plurality(pool_shared::CAP);
        let plurality_local = pool_shared::setup_local_plurality(pool_shared::CAP);
        let mut slab = pool_shared::setup_slab(pool_shared::CAP);
        let sharded = pool_shared::setup_sharded_slab(pool_shared::CAP);
        let mut slotmap = pool_shared::setup_slotmap(pool_shared::CAP);
        let object_pool = pool_shared::setup_object_pool(pool_shared::CAP);
        let opool = pool_shared::setup_opool(pool_shared::CAP);
        let deadpool = pool_shared::setup_deadpool(pool_shared::CAP);

        let mut churn = criterion.benchmark_group(POOL_COMPARISON_CHURN_PLURALITY_BOX.group_name());
        macro_rules! churn_loop {
            ($const_name:ident, $op:path, $pool:expr) => {
                churn.bench_function($const_name.benchmark_name(), |bencher| {
                    bencher.iter(|| {
                        for i in 0..N {
                            $op(black_box($pool), i);
                        }
                    });
                });
            };
        }
        churn_loop!(POOL_COMPARISON_CHURN_PLURALITY_BOX, pool_shared::plurality_box, &plurality);
        churn_loop!(POOL_COMPARISON_CHURN_PLURALITY_ALLOC, pool_shared::plurality_alloc, &plurality);
        churn_loop!(
            POOL_COMPARISON_CHURN_PLURALITY_RC,
            pool_shared::plurality_rc_alloc_clone_drop,
            &plurality
        );
        churn_loop!(
            POOL_COMPARISON_CHURN_PLURALITY_LOCAL_BOX,
            pool_shared::plurality_local_box,
            &plurality_local
        );
        churn_loop!(
            POOL_COMPARISON_CHURN_PLURALITY_LOCAL_ALLOC,
            pool_shared::plurality_local_alloc,
            &plurality_local
        );
        churn_loop!(
            POOL_COMPARISON_CHURN_PLURALITY_LOCAL_RC,
            pool_shared::plurality_local_rc_alloc_clone_drop,
            &plurality_local
        );
        churn_loop!(POOL_COMPARISON_CHURN_SLAB_INSERT_REMOVE, pool_shared::slab_insert_remove, &mut slab);
        churn_loop!(
            POOL_COMPARISON_CHURN_SHARDED_SLAB_INSERT_REMOVE,
            pool_shared::sharded_slab_insert_remove,
            &sharded
        );
        churn_loop!(
            POOL_COMPARISON_CHURN_SLOTMAP_INSERT_REMOVE,
            pool_shared::slotmap_insert_remove,
            &mut slotmap
        );
        churn_loop!(POOL_COMPARISON_CHURN_OBJECT_POOL_PULL, pool_shared::object_pool_pull, &object_pool);
        churn_loop!(POOL_COMPARISON_CHURN_OPOOL_GET, pool_shared::opool_get, &opool);
        churn_loop!(POOL_COMPARISON_CHURN_DEADPOOL_GET, pool_shared::deadpool_get, &deadpool);
        churn.finish();
    }

    #[cfg(not(target_os = "linux"))]
    {
        let pool = ops::setup_pool(ops::CAP);
        let local_pool = ops::setup_local_pool(ops::CAP);
        let mut churn = criterion.benchmark_group("pool_comparison/churn");
        for (name, local) in [
            ("plurality_box", false),
            ("plurality_alloc", false),
            ("plurality_local_box", true),
            ("plurality_local_alloc", true),
        ] {
            churn.bench_function(name, |bencher| {
                bencher.iter(|| {
                    for i in 0..N {
                        match (local, name) {
                            (true, "plurality_local_alloc") => ops::local_alloc_val(black_box(&local_pool), i),
                            (true, _) => ops::local_box_val(black_box(&local_pool), i),
                            (false, "plurality_alloc") => ops::alloc_val(black_box(&pool), i),
                            (false, _) => ops::box_val(black_box(&pool), i),
                        }
                    }
                });
            });
        }
        churn.finish();
    }

    let graph = graph_churn::prepare();
    let mut churn = criterion.benchmark_group("graph_churn");
    churn.bench_function("std_box_mimalloc", |bencher| {
        bencher.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let (elapsed, checksum) = graph_churn::bench_mimalloc(&graph);
                assert_eq!(checksum, graph_churn::expected_checksum(&graph));
                total += elapsed;
            }
            total
        });
    });
    churn.bench_function("plurality_pool", |bencher| {
        bencher.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let (elapsed, checksum) = graph_churn::bench_pool(&graph);
                assert_eq!(checksum, graph_churn::expected_checksum(&graph));
                total += elapsed;
            }
            total
        });
    });
    churn.finish();
}

fn callgrind_branch_config() -> LibraryBenchmarkConfig {
    let mut config = LibraryBenchmarkConfig::default();
    config.tool(Callgrind::with_args(["--branch-sim=yes"]).format([CallgrindMetrics::Default, CallgrindMetrics::BranchSim]));
    config
}

#[cfg(target_os = "linux")]
metabench::main!(
    criterion = criterion_benchmarks,
    groups = {
        ALLOC {
            benchmarks = [
                ALLOC_BOX_VAL,
                ALLOC_BOX_WITH,
                ALLOC_BOX_UNINIT,
                ALLOC_BOX_UNSIZE,
                ALLOC_ARC_UNSIZE,
                ALLOC_ARC_VAL,
                ALLOC_ARC_WITH,
                ALLOC_ARC_UNINIT,
                ALLOC_ALLOC_VAL,
                ALLOC_ALLOC_WITH,
                ALLOC_ALLOC_UNINIT,
                ALLOC_RC_VAL,
                ALLOC_RC_WITH,
                ALLOC_RC_UNINIT,
                ALLOC_RC_ALLOC_CLONE_DROP,
                ALLOC_LOCAL_BOX_VAL,
                ALLOC_LOCAL_BOX_WITH,
                ALLOC_LOCAL_BOX_UNINIT,
                ALLOC_LOCAL_BOX_UNSIZE,
                ALLOC_LOCAL_ALLOC_VAL,
                ALLOC_LOCAL_ALLOC_WITH,
                ALLOC_LOCAL_ALLOC_UNINIT,
                ALLOC_LOCAL_RC_VAL,
                ALLOC_LOCAL_RC_WITH,
                ALLOC_LOCAL_RC_UNINIT,
                ALLOC_LOCAL_RC_ALLOC_CLONE_DROP,
                ALLOC_MULTI_BOX_VAL,
                ALLOC_MULTI_BOX_VAL_SPREAD,
                ALLOC_MULTI_BOX_VAL_MISS,
                ALLOC_LOCAL_MULTI_BOX_VAL,
                ALLOC_LOCAL_MULTI_BOX_VAL_SPREAD,
                ALLOC_LOCAL_MULTI_BOX_VAL_MISS,
            ],
            gungraun_config = callgrind_branch_config(),
        },
        CLONE {
            benchmarks = [CLONE_ARC_CLONE, CLONE_RC_CLONE, CLONE_LOCAL_RC_CLONE],
            gungraun_config = callgrind_branch_config(),
        },
        DYN_BOX {
            benchmarks = [
                DYN_BOX_PLURALITY_BOX,
                DYN_BOX_PLURALITY_MULTI_BOX,
                DYN_BOX_PLURALITY_LOCAL_BOX,
                DYN_BOX_PLURALITY_LOCAL_MULTI_BOX,
                DYN_BOX_STD_BOX,
            ],
            gungraun_config = callgrind_branch_config(),
        },
        POOL_COMPARISON {
            benchmarks = [
                POOL_COMPARISON_CHURN_PLURALITY_BOX,
                POOL_COMPARISON_CHURN_PLURALITY_ALLOC,
                POOL_COMPARISON_CHURN_PLURALITY_RC,
                POOL_COMPARISON_CHURN_PLURALITY_LOCAL_BOX,
                POOL_COMPARISON_CHURN_PLURALITY_LOCAL_ALLOC,
                POOL_COMPARISON_CHURN_PLURALITY_LOCAL_RC,
                POOL_COMPARISON_CHURN_SLAB_INSERT_REMOVE,
                POOL_COMPARISON_CHURN_SHARDED_SLAB_INSERT_REMOVE,
                POOL_COMPARISON_CHURN_SLOTMAP_INSERT_REMOVE,
                POOL_COMPARISON_CHURN_OBJECT_POOL_PULL,
                POOL_COMPARISON_CHURN_OPOOL_GET,
                POOL_COMPARISON_CHURN_DEADPOOL_GET,
            ],
        },
    },
);

#[cfg(not(target_os = "linux"))]
metabench::main!(
    criterion = criterion_benchmarks,
    groups = {
        ALLOC {
            benchmarks = [
                ALLOC_BOX_VAL,
                ALLOC_BOX_WITH,
                ALLOC_BOX_UNINIT,
                ALLOC_BOX_UNSIZE,
                ALLOC_ARC_UNSIZE,
                ALLOC_ARC_VAL,
                ALLOC_ARC_WITH,
                ALLOC_ARC_UNINIT,
                ALLOC_ALLOC_VAL,
                ALLOC_ALLOC_WITH,
                ALLOC_ALLOC_UNINIT,
                ALLOC_RC_VAL,
                ALLOC_RC_WITH,
                ALLOC_RC_UNINIT,
                ALLOC_RC_ALLOC_CLONE_DROP,
                ALLOC_LOCAL_BOX_VAL,
                ALLOC_LOCAL_BOX_WITH,
                ALLOC_LOCAL_BOX_UNINIT,
                ALLOC_LOCAL_BOX_UNSIZE,
                ALLOC_LOCAL_ALLOC_VAL,
                ALLOC_LOCAL_ALLOC_WITH,
                ALLOC_LOCAL_ALLOC_UNINIT,
                ALLOC_LOCAL_RC_VAL,
                ALLOC_LOCAL_RC_WITH,
                ALLOC_LOCAL_RC_UNINIT,
                ALLOC_LOCAL_RC_ALLOC_CLONE_DROP,
                ALLOC_MULTI_BOX_VAL,
                ALLOC_MULTI_BOX_VAL_SPREAD,
                ALLOC_MULTI_BOX_VAL_MISS,
                ALLOC_LOCAL_MULTI_BOX_VAL,
                ALLOC_LOCAL_MULTI_BOX_VAL_SPREAD,
                ALLOC_LOCAL_MULTI_BOX_VAL_MISS,
            ],
            gungraun_config = callgrind_branch_config(),
        },
        CLONE {
            benchmarks = [CLONE_ARC_CLONE, CLONE_RC_CLONE, CLONE_LOCAL_RC_CLONE],
            gungraun_config = callgrind_branch_config(),
        },
        DYN_BOX {
            benchmarks = [
                DYN_BOX_PLURALITY_BOX,
                DYN_BOX_PLURALITY_MULTI_BOX,
                DYN_BOX_PLURALITY_LOCAL_BOX,
                DYN_BOX_PLURALITY_LOCAL_MULTI_BOX,
                DYN_BOX_STD_BOX,
            ],
            gungraun_config = callgrind_branch_config(),
        },
        POOL_COMPARISON {
            benchmarks = [
                POOL_COMPARISON_CHURN_PLURALITY_BOX,
                POOL_COMPARISON_CHURN_PLURALITY_ALLOC,
                POOL_COMPARISON_CHURN_PLURALITY_LOCAL_BOX,
                POOL_COMPARISON_CHURN_PLURALITY_LOCAL_ALLOC,
            ],
        },
    },
);
