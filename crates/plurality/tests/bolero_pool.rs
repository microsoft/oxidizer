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
    clippy::similar_names,
    clippy::too_many_lines,
    reason = "test and benchmark code"
)]

//! Property tests for mixed allocation, clone, and drop sequences. Every value
//! must be dropped once, and releasing all handles must empty the pool.

use std::collections::HashMap;
use std::ptr::from_ref;
use std::sync::Arc as StdArc;
use std::sync::atomic::{AtomicUsize, Ordering};

use plurality::{Arc, Box, LocalBox, LocalPool, LocalRc, Pool, Rc};

/// Value that records its destruction into a shared counter.
struct Tracked(StdArc<AtomicUsize>);

impl Drop for Tracked {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[allow(dead_code, reason = "handles are held for their ownership/drop side effects")]
enum Handle {
    Boxed(Box<Tracked>),
    Shared(Arc<Tracked>),
    NonAtomic(Rc<Tracked>),
}

/// A local handle held by the operation stream.
#[allow(dead_code, reason = "handles are held for their ownership/drop side effects")]
enum LocalHandle {
    Boxed(LocalBox<Tracked>),
    Shared(LocalRc<Tracked>),
}

/// A handle and its allocation address tracked by the oracle.
struct Entry {
    handle: Handle,
    address: usize,
}

/// A local handle and its allocation address tracked by the oracle.
struct LocalEntry {
    handle: LocalHandle,
    address: usize,
}

/// Tracks how many entries currently keep each allocation address live.
#[derive(Default)]
struct Oracle {
    live: HashMap<usize, usize>,
}

impl Oracle {
    /// Predicts allocation against the pool's slot cap.
    fn can_allocate(&self) -> bool {
        self.live.len() < MAX_SLOTS
    }

    fn claim(&mut self, address: usize) {
        assert!(
            self.live.insert(address, 1).is_none(),
            "slot {address:#x} was served while a handle to it was still live"
        );
    }

    fn retain(&mut self, address: usize) {
        *self.live.get_mut(&address).unwrap() += 1;
    }

    fn release(&mut self, address: usize) {
        let entries = self.live.get_mut(&address).unwrap();
        *entries -= 1;
        if *entries == 0 {
            _ = self.live.remove(&address);
        }
    }
}

// This is enough input to mix fallible allocation, clone, and drop commands
// while keeping generated cases inexpensive under repeated Bolero runs.
const MAX_INPUT_BYTES: usize = 64;

// Two-slot chunks exercise `splice_chain`, non-zero slot offsets, and
// multi-node free lists.
const CHUNK_SIZE: usize = 2;

// Two chunks exercise `PoolInner::grow()` and non-zero chunk numbers while
// keeping capacity small enough for generated streams to reach exhaustion and
// reuse.
const MAX_CHUNKS: u32 = 2;

const MAX_SLOTS: usize = CHUNK_SIZE * MAX_CHUNKS as usize;

/// Interprets `input` as an op stream and checks the invariants.
fn run(input: &[u8]) {
    let counter = StdArc::new(AtomicUsize::new(0));
    let pool = Pool::<Tracked>::builder()
        .chunk_size(CHUNK_SIZE as u32)
        .max_chunks(MAX_CHUNKS)
        .build();
    let mut handles: Vec<Entry> = Vec::new();
    let mut created = 0_usize;
    let mut oracle = Oracle::default();

    let mut bytes = input.iter().copied().take(MAX_INPUT_BYTES);
    while let Some(cmd) = bytes.next() {
        match cmd % 5 {
            0 => {
                created += 1;
                let admitted = oracle.can_allocate();
                match pool.try_alloc_box(Tracked(counter.clone())) {
                    Ok(held) => {
                        assert!(admitted, "allocation succeeded despite exhausted finite capacity");
                        let address = from_ref(&*held) as usize;
                        oracle.claim(address);
                        handles.push(Entry {
                            handle: Handle::Boxed(held),
                            address,
                        });
                    }
                    Err(err) => {
                        assert!(!admitted, "allocation failed while finite capacity remained");
                        assert!(err.is_capacity_exhausted());
                    }
                }
            }
            1 => {
                created += 1;
                let admitted = oracle.can_allocate();
                match pool.try_alloc_arc(Tracked(counter.clone())) {
                    Ok(held) => {
                        assert!(admitted, "allocation succeeded despite exhausted finite capacity");
                        let address = from_ref(&*held) as usize;
                        oracle.claim(address);
                        handles.push(Entry {
                            handle: Handle::Shared(held),
                            address,
                        });
                    }
                    Err(err) => {
                        assert!(!admitted, "allocation failed while finite capacity remained");
                        assert!(err.is_capacity_exhausted());
                    }
                }
            }
            2 => {
                created += 1;
                let admitted = oracle.can_allocate();
                match pool.try_alloc_rc(Tracked(counter.clone())) {
                    Ok(held) => {
                        assert!(admitted, "allocation succeeded despite exhausted finite capacity");
                        let address = from_ref(&*held) as usize;
                        oracle.claim(address);
                        handles.push(Entry {
                            handle: Handle::NonAtomic(held),
                            address,
                        });
                    }
                    Err(err) => {
                        assert!(!admitted, "allocation failed while finite capacity remained");
                        assert!(err.is_capacity_exhausted());
                    }
                }
            }
            3 => {
                if !handles.is_empty() {
                    let idx = bytes.next().unwrap_or(0) as usize % handles.len();
                    let entry = &handles[idx];
                    let handle = match &entry.handle {
                        Handle::Shared(a) => Some(Handle::Shared(a.clone())),
                        Handle::NonAtomic(a) => Some(Handle::NonAtomic(a.clone())),
                        Handle::Boxed(_) => None,
                    };
                    if let Some(handle) = handle {
                        oracle.retain(entry.address);
                        handles.push(Entry {
                            handle,
                            address: entry.address,
                        });
                    }
                }
            }
            _ => {
                if !handles.is_empty() {
                    let idx = bytes.next().unwrap_or(0) as usize % handles.len();
                    let entry = handles.swap_remove(idx);
                    oracle.release(entry.address);
                    drop(entry.handle);
                }
            }
        }
    }

    while let Some(entry) = handles.pop() {
        oracle.release(entry.address);
        drop(entry.handle);
    }

    assert_eq!(
        counter.load(Ordering::Relaxed),
        created,
        "expected {created} drops, saw {}",
        counter.load(Ordering::Relaxed)
    );
    assert!(oracle.live.is_empty(), "every handle was released");
    assert_eq!(pool.len(), 0, "pool should have no live allocations");
    assert!(
        u64::from(pool.chunks_allocated()) <= u64::from(MAX_CHUNKS),
        "pool should stay within its chunk cap"
    );
}

#[test]
fn single_slot_exhaustion_and_reuse() {
    let counter = StdArc::new(AtomicUsize::new(0));
    let pool = Pool::<Tracked>::builder().chunk_size(1).max_chunks(1).build();
    let mut created = 0_usize;
    let mut oracle = Oracle::default();

    let first_arc = pool.try_alloc_arc(Tracked(counter.clone())).unwrap();
    let arc_address = from_ref(&*first_arc) as usize;
    oracle.claim(arc_address);
    created += 1;
    let arc_clone = first_arc.clone();
    oracle.retain(arc_address);
    drop(first_arc);
    oracle.release(arc_address);
    assert_eq!(oracle.live.len(), 1);
    let error = pool.try_alloc_box(Tracked(counter.clone())).err().unwrap();
    assert!(error.is_capacity_exhausted());
    created += 1;
    drop(arc_clone);
    oracle.release(arc_address);

    let reused_arc = pool.try_alloc_arc(Tracked(counter.clone())).unwrap();
    assert_eq!(from_ref(&*reused_arc) as usize, arc_address);
    oracle.claim(arc_address);
    created += 1;
    drop(reused_arc);
    oracle.release(arc_address);

    let first_rc = pool.try_alloc_rc(Tracked(counter.clone())).unwrap();
    let rc_address = from_ref(&*first_rc) as usize;
    oracle.claim(rc_address);
    created += 1;
    let rc_clone = first_rc.clone();
    oracle.retain(rc_address);
    drop(first_rc);
    oracle.release(rc_address);
    assert_eq!(oracle.live.len(), 1);
    let error = pool.try_alloc_box(Tracked(counter.clone())).err().unwrap();
    assert!(error.is_capacity_exhausted());
    created += 1;
    drop(rc_clone);
    oracle.release(rc_address);

    let reused_rc = pool.try_alloc_rc(Tracked(counter.clone())).unwrap();
    assert_eq!(from_ref(&*reused_rc) as usize, rc_address);
    oracle.claim(rc_address);
    created += 1;
    drop(reused_rc);
    oracle.release(rc_address);

    assert_eq!(counter.load(Ordering::Relaxed), created);
    assert!(oracle.live.is_empty());
    assert_eq!(pool.len(), 0);
    assert_eq!(pool.chunks_allocated(), 1);
}

/// Interprets `input` against the local-core counterpart of the pool.
fn run_local(input: &[u8]) {
    let counter = StdArc::new(AtomicUsize::new(0));
    let pool = LocalPool::<Tracked>::builder()
        .chunk_size(CHUNK_SIZE as u32)
        .max_chunks(MAX_CHUNKS)
        .build();
    let mut handles: Vec<LocalEntry> = Vec::new();
    let mut created = 0_usize;
    let mut oracle = Oracle::default();

    let mut bytes = input.iter().copied().take(MAX_INPUT_BYTES);
    while let Some(cmd) = bytes.next() {
        match cmd % 4 {
            0 => {
                created += 1;
                let admitted = oracle.can_allocate();
                match pool.try_alloc_box(Tracked(counter.clone())) {
                    Ok(held) => {
                        assert!(admitted, "allocation succeeded despite exhausted finite capacity");
                        let address = from_ref(&*held) as usize;
                        oracle.claim(address);
                        handles.push(LocalEntry {
                            handle: LocalHandle::Boxed(held),
                            address,
                        });
                    }
                    Err(err) => {
                        assert!(!admitted, "allocation failed while finite capacity remained");
                        assert!(err.is_capacity_exhausted());
                    }
                }
            }
            1 => {
                created += 1;
                let admitted = oracle.can_allocate();
                match pool.try_alloc_rc(Tracked(counter.clone())) {
                    Ok(held) => {
                        assert!(admitted, "allocation succeeded despite exhausted finite capacity");
                        let address = from_ref(&*held) as usize;
                        oracle.claim(address);
                        handles.push(LocalEntry {
                            handle: LocalHandle::Shared(held),
                            address,
                        });
                    }
                    Err(err) => {
                        assert!(!admitted, "allocation failed while finite capacity remained");
                        assert!(err.is_capacity_exhausted());
                    }
                }
            }
            2 => {
                if !handles.is_empty() {
                    let idx = bytes.next().unwrap_or(0) as usize % handles.len();
                    let entry = &handles[idx];
                    if let LocalHandle::Shared(handle) = &entry.handle {
                        oracle.retain(entry.address);
                        handles.push(LocalEntry {
                            handle: LocalHandle::Shared(handle.clone()),
                            address: entry.address,
                        });
                    }
                }
            }
            _ => {
                if !handles.is_empty() {
                    let idx = bytes.next().unwrap_or(0) as usize % handles.len();
                    let entry = handles.swap_remove(idx);
                    oracle.release(entry.address);
                    drop(entry.handle);
                }
            }
        }
    }

    while let Some(entry) = handles.pop() {
        oracle.release(entry.address);
        drop(entry.handle);
    }

    assert_eq!(
        counter.load(Ordering::Relaxed),
        created,
        "expected {created} drops, saw {}",
        counter.load(Ordering::Relaxed)
    );
    assert!(oracle.live.is_empty(), "every local handle was released");
    assert_eq!(pool.len(), 0, "local pool should have no live allocations");
    assert!(
        u64::from(pool.chunks_allocated()) <= u64::from(MAX_CHUNKS),
        "local pool should stay within its chunk cap"
    );
}

#[test]
fn single_slot_local_exhaustion_and_reuse() {
    let counter = StdArc::new(AtomicUsize::new(0));
    let pool = LocalPool::<Tracked>::builder().chunk_size(1).max_chunks(1).build();
    let mut created = 0_usize;
    let mut oracle = Oracle::default();

    let first = pool.try_alloc_rc(Tracked(counter.clone())).unwrap();
    let address = from_ref(&*first) as usize;
    oracle.claim(address);
    created += 1;
    let clone = first.clone();
    oracle.retain(address);
    drop(first);
    oracle.release(address);
    assert_eq!(oracle.live.len(), 1);
    let error = pool.try_alloc_box(Tracked(counter.clone())).err().unwrap();
    assert!(error.is_capacity_exhausted());
    created += 1;
    drop(clone);
    oracle.release(address);

    let reused = pool.try_alloc_rc(Tracked(counter.clone())).unwrap();
    assert_eq!(from_ref(&*reused) as usize, address);
    oracle.claim(address);
    created += 1;
    drop(reused);
    oracle.release(address);

    assert_eq!(counter.load(Ordering::Relaxed), created);
    assert!(oracle.live.is_empty());
    assert_eq!(pool.len(), 0);
    assert_eq!(pool.chunks_allocated(), 1);
}

#[test]
fn fixed_pool_script_runs_under_miri() {
    // Fill capacity, attempt to clone a boxed handle, clone a shared handle,
    // and attempt one allocation while the pool remains at capacity.
    run(&[0, 1, 2, 1, 3, 4, 3, 2, 7]);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads and writes corpus files, which Miri isolation blocks; native campaigns and the fixed pool script cover this target"
)]
fn pool_invariants() {
    bolero::check!().for_each(|input: &[u8]| {
        run(input);
        run_local(input);
    });
}
