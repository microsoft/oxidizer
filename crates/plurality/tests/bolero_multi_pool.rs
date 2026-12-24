// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.
#![allow(
    clippy::allow_attributes,
    clippy::clone_on_ref_ptr,
    clippy::unwrap_used,
    clippy::assertions_on_result_states,
    clippy::cast_possible_truncation,
    clippy::collection_is_never_read,
    clippy::items_after_statements,
    clippy::many_single_char_names,
    clippy::borrow_as_ptr,
    clippy::doc_markdown,
    clippy::cast_precision_loss,
    clippy::too_many_lines,
    reason = "test and benchmark code"
)]

//! Property tests for mixed allocation, clone, and drop sequences over a multi
//! pool. Every value must be dropped once, releasing all handles must empty the
//! pool, a slot must only ever be reused within its own layout, a slot must
//! never be served while a handle to it is still live, and every handle must
//! read back the payload its own allocation wrote.

use std::collections::{HashMap, HashSet};
use std::fmt::Debug;
use std::ptr::from_ref;
use std::sync::Arc as StdArc;
use std::sync::atomic::{AtomicUsize, Ordering};

use plurality::{Arc, Box, LocalBox, LocalMultiPool, LocalRc, MultiPool};

/// Values recording their destruction into a shared counter, over a spread of
/// layouts. The pool must keep their slots apart even though one pool serves
/// them all.
macro_rules! tracked {
    ($name:ident, $payload:ty $(, align($align:literal))?) => {
        $(#[repr(align($align))])?
        struct $name(StdArc<AtomicUsize>, $payload);

        impl $name {
            fn new(counter: &StdArc<AtomicUsize>, stamp: u64) -> Self {
                Self(counter.clone(), <$payload as Payload>::fill(stamp))
            }

            fn verify(&self, stamp: u64) {
                assert_eq!(
                    self.1,
                    <$payload as Payload>::fill(stamp),
                    "the value allocated with stamp {stamp} reads back a foreign payload"
                );
            }
        }

        impl Drop for $name {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    };
}

tracked!(Narrow, u64);
tracked!(Wide, [u64; 4]);
tracked!(Aligned, u64, align(64));

/// Payload occupying a tracked value's layout, derived from a stamp.
///
/// The stamp fills the payload rather than a single leading word so that a
/// readback covers every byte the slot's geometry spans, catching a write that
/// landed with the wrong geometry as well as one that landed in the wrong slot.
trait Payload: PartialEq + Debug {
    fn fill(stamp: u64) -> Self;
}

impl Payload for u64 {
    fn fill(stamp: u64) -> Self {
        stamp
    }
}

impl Payload for [u64; 4] {
    fn fill(stamp: u64) -> Self {
        [stamp; 4]
    }
}

/// A handle in the flavour the op stream asked for.
enum Handle {
    NarrowBoxed(Box<Narrow>),
    NarrowShared(Arc<Narrow>),
    WideBoxed(Box<Wide>),
    WideShared(Arc<Wide>),
    AlignedBoxed(Box<Aligned>),
    AlignedShared(Arc<Aligned>),
}

/// A local handle in the flavour the op stream asked for.
enum LocalHandle {
    NarrowBoxed(LocalBox<Narrow>),
    NarrowShared(LocalRc<Narrow>),
    WideBoxed(LocalBox<Wide>),
    WideShared(LocalRc<Wide>),
    AlignedBoxed(LocalBox<Aligned>),
    AlignedShared(LocalRc<Aligned>),
}

/// A handle the op stream still holds, tagged with the identity of the
/// allocation behind it.
///
/// Cloning an `Arc` adds an entry that shares the slot of the entry it was
/// cloned from, so the address is unique among allocations but not among
/// entries; the stamp identifies the value the slot must still contain.
struct Entry {
    handle: Handle,
    address: usize,
    stamp: u64,
}

impl Entry {
    /// Reads the value back through this handle.
    ///
    /// Called when an entry is cloned or released rather than over all live
    /// entries each iteration, which would make the op stream quadratic.
    fn verify(&self) {
        match &self.handle {
            Handle::NarrowBoxed(v) => v.verify(self.stamp),
            Handle::NarrowShared(v) => v.verify(self.stamp),
            Handle::WideBoxed(v) => v.verify(self.stamp),
            Handle::WideShared(v) => v.verify(self.stamp),
            Handle::AlignedBoxed(v) => v.verify(self.stamp),
            Handle::AlignedShared(v) => v.verify(self.stamp),
        }
    }
}

/// A local handle and the identity of its allocation.
struct LocalEntry {
    handle: LocalHandle,
    address: usize,
    stamp: u64,
}

impl LocalEntry {
    /// Verifies the allocation's payload through its local handle.
    fn verify(&self) {
        match &self.handle {
            LocalHandle::NarrowBoxed(value) => value.verify(self.stamp),
            LocalHandle::NarrowShared(value) => value.verify(self.stamp),
            LocalHandle::WideBoxed(value) => value.verify(self.stamp),
            LocalHandle::WideShared(value) => value.verify(self.stamp),
            LocalHandle::AlignedBoxed(value) => value.verify(self.stamp),
            LocalHandle::AlignedShared(value) => value.verify(self.stamp),
        }
    }
}

/// Slot bookkeeping the pool is checked against.
#[derive(Default)]
struct Oracle {
    /// Layout owning each address ever served. Layout pools never share a chunk
    /// and never release one, so an address that shows up under two layouts is
    /// a slot that crossed layouts.
    owner: HashMap<usize, u8>,

    /// Entries referencing each address currently held. An `Arc` clone shares a
    /// slot without allocating, so a slot stays live until the last entry
    /// referencing it goes away, which makes this a count and not a set.
    live: HashMap<usize, usize>,

    /// Live allocations for each admitted layout.
    live_per_layout: HashMap<u8, usize>,

    /// Layout tags for which the router admitted an allocation pool.
    admitted: HashSet<u8>,
}

impl Oracle {
    /// Records a fresh allocation of `address` under `layout`.
    fn claim(&mut self, address: usize, layout: u8) {
        let previous = self.owner.insert(address, layout);
        assert!(
            previous.is_none_or(|seen| seen == layout),
            "slot {address:#x} was served for layout {previous:?} and then for layout {layout}"
        );
        assert!(
            self.live.insert(address, 1).is_none(),
            "slot {address:#x} was served again while a handle to it was still live"
        );
        _ = self.admitted.insert(layout);
        let live = self.live_per_layout.entry(layout).or_insert(0);
        *live += 1;
        assert!(*live <= MAX_SLOTS_PER_LAYOUT, "layout {layout} exceeded its configured slot cap");
    }

    /// Records another entry referencing an already live `address`.
    fn retain(&mut self, address: usize) {
        *self.live.get_mut(&address).unwrap() += 1;
    }

    /// Records that one entry referencing `address` went away.
    fn release(&mut self, address: usize) {
        let entries = self.live.get_mut(&address).unwrap();
        *entries -= 1;
        if *entries == 0 {
            _ = self.live.remove(&address);
            let layout = *self.owner.get(&address).expect("every live allocation has a recorded layout owner");
            let live = self
                .live_per_layout
                .get_mut(&layout)
                .expect("every live allocation has a recorded layout count");
            assert!(*live > 0, "layout {layout} count must remain positive while a slot is live");
            *live -= 1;
            if *live == 0 {
                _ = self.live_per_layout.remove(&layout);
            }
        }
    }

    /// Predicts whether the configured slot and layout caps admit an allocation.
    fn can_allocate(&self, layout: u8) -> bool {
        if self.admitted.contains(&layout) {
            self.live_per_layout.get(&layout).copied().unwrap_or(0) < MAX_SLOTS_PER_LAYOUT
        } else {
            self.admitted.len() < MAX_LAYOUTS
        }
    }

    /// Number of distinct layouts admitted by the router.
    fn layouts(&self) -> usize {
        self.admitted.len()
    }
}

/// Layout tags telling the three payload layouts apart. The values carry no
/// meaning beyond being distinct.
const NARROW: u8 = 0;
const WIDE: u8 = 1;
const ALIGNED: u8 = 2;

// Two-slot chunks exercise adjacent-slot geometry inside each chunk, including
// the non-zero slot offset.
const CHUNK_SIZE: usize = 2;

// Two chunks exercise growth and non-zero chunk numbers while keeping each
// layout small enough for generated streams to reach exhaustion and reuse.
const MAX_CHUNKS: u32 = 2;

const MAX_SLOTS_PER_LAYOUT: usize = CHUNK_SIZE * MAX_CHUNKS as usize;

// Two layouts keep the generated stream able to exercise rejection of the
// third layout without making routing-state combinations large.
const MAX_LAYOUTS: usize = 2;

// This is enough input to mix allocation, clone, drop, and exhaustion while
// keeping a single generated case fast under repeated Bolero runs.
const MAX_INPUT_BYTES: usize = 64;

/// Interprets `input` as an op stream and checks the invariants.
fn run(input: &[u8]) {
    let counter = StdArc::new(AtomicUsize::new(0));
    let pool = MultiPool::builder()
        .chunk_size(CHUNK_SIZE as u32)
        .max_chunks(MAX_CHUNKS)
        .max_layouts(MAX_LAYOUTS)
        .build();
    let mut handles: Vec<Entry> = Vec::new();
    let mut created = 0_usize;
    let mut oracle = Oracle::default();

    // Every allocation carries a stamp no other allocation carries, so a
    // readback distinguishes this value from any other value the pool holds.
    let mut stamps = 0_u64..;

    // The allocating arms differ only in the pool entry point, the value type,
    // and the handle variant, so they share one expansion over the op stream's
    // locals.
    macro_rules! alloc {
        ($method:ident, $value:ident, $variant:ident, $layout:ident) => {{
            let stamp = stamps.next().unwrap();
            let result = pool.$method($value::new(&counter, stamp));
            let admitted = oracle.can_allocate($layout);
            created += 1;
            match result {
                Ok(held) => {
                    assert!(admitted, "allocation succeeded despite exhausted finite capacity");
                    let address = from_ref(&*held) as usize;
                    oracle.claim(address, $layout);
                    handles.push(Entry {
                        handle: Handle::$variant(held),
                        address,
                        stamp,
                    });
                }
                Err(err) => {
                    assert!(!admitted, "allocation failed while finite capacity remained");
                    assert!(err.is_capacity_exhausted());
                }
            }
        }};
    }

    let mut bytes = input.iter().copied().take(MAX_INPUT_BYTES);
    while let Some(cmd) = bytes.next() {
        match cmd % 8 {
            0 => alloc!(try_alloc_box, Narrow, NarrowBoxed, NARROW),
            1 => alloc!(try_alloc_arc, Narrow, NarrowShared, NARROW),
            2 => alloc!(try_alloc_box, Wide, WideBoxed, WIDE),
            3 => alloc!(try_alloc_arc, Wide, WideShared, WIDE),
            4 => alloc!(try_alloc_box, Aligned, AlignedBoxed, ALIGNED),
            5 => alloc!(try_alloc_arc, Aligned, AlignedShared, ALIGNED),
            6 => {
                if !handles.is_empty() {
                    let idx = bytes.next().unwrap_or(0) as usize % handles.len();
                    let entry = &handles[idx];
                    let address = entry.address;
                    let stamp = entry.stamp;
                    let clone = match &entry.handle {
                        Handle::NarrowShared(a) => Some(Handle::NarrowShared(a.clone())),
                        Handle::WideShared(a) => Some(Handle::WideShared(a.clone())),
                        Handle::AlignedShared(a) => Some(Handle::AlignedShared(a.clone())),
                        _ => None,
                    };
                    entry.verify();
                    if let Some(handle) = clone {
                        oracle.retain(address);
                        handles.push(Entry { handle, address, stamp });
                    }
                }
            }
            _ => {
                if !handles.is_empty() {
                    let idx = bytes.next().unwrap_or(0) as usize % handles.len();
                    let entry = handles.swap_remove(idx);
                    entry.verify();
                    oracle.release(entry.address);
                }
            }
        }
    }

    while let Some(entry) = handles.pop() {
        entry.verify();
        oracle.release(entry.address);
    }

    assert_eq!(
        counter.load(Ordering::Relaxed),
        created,
        "expected {created} drops, saw {}",
        counter.load(Ordering::Relaxed)
    );
    assert_eq!(pool.len(), 0, "pool should have no live allocations");
    assert!(oracle.live.is_empty(), "every handle was released, so no slot may remain live");
    assert_eq!(
        pool.layouts(),
        oracle.layouts(),
        "the pool must hold one layout pool per layout it admitted"
    );
}

/// Interprets `input` against the local multi-pool counterpart.
fn run_local(input: &[u8]) {
    let counter = StdArc::new(AtomicUsize::new(0));
    let pool = LocalMultiPool::builder()
        .chunk_size(CHUNK_SIZE as u32)
        .max_chunks(MAX_CHUNKS)
        .max_layouts(MAX_LAYOUTS)
        .build();
    let mut handles: Vec<LocalEntry> = Vec::new();
    let mut created = 0_usize;
    let mut oracle = Oracle::default();
    let mut stamps = 0_u64..;

    macro_rules! alloc {
        ($method:ident, $value:ident, $variant:ident, $layout:ident) => {{
            let stamp = stamps.next().unwrap();
            let result = pool.$method($value::new(&counter, stamp));
            let admitted = oracle.can_allocate($layout);
            created += 1;
            match result {
                Ok(held) => {
                    assert!(admitted, "local allocation succeeded despite exhausted finite capacity");
                    let address = from_ref(&*held) as usize;
                    oracle.claim(address, $layout);
                    handles.push(LocalEntry {
                        handle: LocalHandle::$variant(held),
                        address,
                        stamp,
                    });
                }
                Err(err) => {
                    assert!(!admitted, "local allocation failed while finite capacity remained");
                    assert!(err.is_capacity_exhausted());
                }
            }
        }};
    }

    let mut bytes = input.iter().copied().take(MAX_INPUT_BYTES);
    while let Some(cmd) = bytes.next() {
        match cmd % 8 {
            0 => alloc!(try_alloc_box, Narrow, NarrowBoxed, NARROW),
            1 => alloc!(try_alloc_rc, Narrow, NarrowShared, NARROW),
            2 => alloc!(try_alloc_box, Wide, WideBoxed, WIDE),
            3 => alloc!(try_alloc_rc, Wide, WideShared, WIDE),
            4 => alloc!(try_alloc_box, Aligned, AlignedBoxed, ALIGNED),
            5 => alloc!(try_alloc_rc, Aligned, AlignedShared, ALIGNED),
            6 => {
                if !handles.is_empty() {
                    let idx = bytes.next().unwrap_or(0) as usize % handles.len();
                    let entry = &handles[idx];
                    let address = entry.address;
                    let stamp = entry.stamp;
                    let clone = match &entry.handle {
                        LocalHandle::NarrowShared(value) => Some(LocalHandle::NarrowShared(value.clone())),
                        LocalHandle::WideShared(value) => Some(LocalHandle::WideShared(value.clone())),
                        LocalHandle::AlignedShared(value) => Some(LocalHandle::AlignedShared(value.clone())),
                        _ => None,
                    };
                    entry.verify();
                    if let Some(handle) = clone {
                        oracle.retain(address);
                        handles.push(LocalEntry { handle, address, stamp });
                    }
                }
            }
            _ => {
                if !handles.is_empty() {
                    let idx = bytes.next().unwrap_or(0) as usize % handles.len();
                    let entry = handles.swap_remove(idx);
                    entry.verify();
                    oracle.release(entry.address);
                }
            }
        }
    }

    while let Some(entry) = handles.pop() {
        entry.verify();
        oracle.release(entry.address);
    }

    assert_eq!(
        counter.load(Ordering::Relaxed),
        created,
        "expected {created} drops, saw {}",
        counter.load(Ordering::Relaxed)
    );
    assert_eq!(pool.len(), 0, "local pool should have no live allocations");
    assert!(oracle.live.is_empty(), "every local handle was released");
    assert_eq!(
        pool.layouts(),
        oracle.layouts(),
        "the local pool must hold one layout pool per admitted layout"
    );
}

#[test]
fn single_slot_exhaustion_and_reuse() {
    let counter = StdArc::new(AtomicUsize::new(0));
    let pool = MultiPool::builder().chunk_size(1).max_chunks(1).max_layouts(MAX_LAYOUTS).build();
    let mut created = 0_usize;
    let mut oracle = Oracle::default();

    let first_stamp = 0;
    let first = pool.try_alloc_box(Narrow::new(&counter, first_stamp)).unwrap();
    let first_address = from_ref(&*first) as usize;
    oracle.claim(first_address, NARROW);
    created += 1;

    assert!(
        oracle.live_per_layout.get(&NARROW).copied().unwrap_or(0) == 1,
        "the one-slot layout is occupied"
    );
    let rejected = pool.try_alloc_box(Narrow::new(&counter, 1)).err().unwrap();
    assert!(rejected.is_capacity_exhausted());
    created += 1;

    drop(first);
    oracle.release(first_address);
    let reused_stamp = 2;
    let reused = pool.try_alloc_box(Narrow::new(&counter, reused_stamp)).unwrap();
    assert_eq!(from_ref(&*reused) as usize, first_address);
    assert_eq!(pool.chunks_allocated_of::<Narrow>(), 1);
    reused.verify(reused_stamp);
    oracle.claim(first_address, NARROW);
    created += 1;
    drop(reused);
    oracle.release(first_address);

    assert_eq!(counter.load(Ordering::Relaxed), created);
    assert!(oracle.live.is_empty());
    assert_eq!(pool.len(), 0);
}

#[test]
fn single_slot_local_exhaustion_and_reuse() {
    let counter = StdArc::new(AtomicUsize::new(0));
    let pool = LocalMultiPool::builder()
        .chunk_size(1)
        .max_chunks(1)
        .max_layouts(MAX_LAYOUTS)
        .build();
    let mut created = 0_usize;
    let mut oracle = Oracle::default();

    let first = pool.try_alloc_box(Narrow::new(&counter, 0)).unwrap();
    let first_address = from_ref(&*first) as usize;
    oracle.claim(first_address, NARROW);
    created += 1;

    let rejected = pool.try_alloc_box(Narrow::new(&counter, 1)).err().unwrap();
    assert!(rejected.is_capacity_exhausted());
    created += 1;

    drop(first);
    oracle.release(first_address);
    let reused = pool.try_alloc_box(Narrow::new(&counter, 2)).unwrap();
    assert_eq!(from_ref(&*reused) as usize, first_address);
    assert_eq!(pool.chunks_allocated_of::<Narrow>(), 1);
    reused.verify(2);
    oracle.claim(first_address, NARROW);
    created += 1;
    drop(reused);
    oracle.release(first_address);

    assert_eq!(counter.load(Ordering::Relaxed), created);
    assert!(oracle.live.is_empty());
    assert_eq!(pool.len(), 0);
}

#[test]
fn fixed_multi_pool_script_runs_under_miri() {
    // Admit two layouts, reject the third, attempt a boxed clone, then clone
    // the live wide shared handle and drop its two references in sequence.
    run(&[0, 2, 4, 6, 0, 1, 7, 5, 3, 6, 2, 7, 2, 7, 2]);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads and writes corpus files, which Miri isolation blocks; native campaigns and the fixed multi-pool script cover this target"
)]
fn multi_pool_invariants() {
    bolero::check!().for_each(|input: &[u8]| {
        run(input);
        run_local(input);
    });
}
