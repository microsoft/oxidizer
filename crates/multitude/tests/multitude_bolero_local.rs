// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Local-arena lifecycle property tests.
//!
//! Miri excludes this binary because Bolero corpus replay requires filesystem
//! access; dedicated tests cover the underlying unsafe paths under Miri.
#![cfg(not(miri))]
#![allow(
    clippy::std_instead_of_core,
    reason = "this host-only property test intentionally uses standard collections and Rc"
)]
#![allow(
    clippy::std_instead_of_alloc,
    reason = "this host-only property test intentionally uses standard Vec"
)]
#![allow(clippy::cast_possible_truncation, reason = "bounded operation indices")]
#![allow(clippy::min_ident_chars, reason = "short operation indices improve fuzz readability")]
#![allow(clippy::unwrap_used, reason = "fuzz driver invariants")]
#![allow(clippy::collection_is_never_read, reason = "retained handles exercise arbitrary drop order")]

use std::cell::Cell;
use std::rc::Rc;

use bolero::TypeGenerator;
use multitude::{LocalArena, LocalBox, LocalRc};

#[derive(Clone, Copy, Debug, TypeGenerator)]
enum LocalOp {
    Alloc(u64),
    Box(u64),
    Rc(u64),
    CloneRc(u8),
    DropBox(u8),
    DropRc(u8),
    VecBox(u8),
    VecRc(u8),
    DropSliceBox(u8),
    DropSliceRc(u8),
    Reset,
}

#[derive(Clone)]
struct Payload {
    total_drops: Rc<Cell<usize>>,
    allocation_drops: Rc<Cell<usize>>,
}

impl Payload {
    fn new(total_drops: &Rc<Cell<usize>>) -> Self {
        Self {
            total_drops: Rc::clone(total_drops),
            allocation_drops: Rc::new(Cell::new(0)),
        }
    }
}

impl Drop for Payload {
    fn drop(&mut self) {
        self.total_drops.set(self.total_drops.get() + 1);
        self.allocation_drops.set(self.allocation_drops.get() + 1);
    }
}

/// Checks that every generated payload drops once after its surviving owners
/// are removed. It covers final-owner timing, resets, and frozen-slice data.
#[test]
fn local_lifecycle_invariants() {
    bolero::check!().with_type::<Vec<LocalOp>>().with_iterations(256).for_each(|ops| {
        let mut arena = LocalArena::new();
        let drops = Rc::new(Cell::new(0));
        let mut boxes: Vec<LocalBox<Payload>> = Vec::new();
        let mut shared: Vec<LocalRc<Payload>> = Vec::new();
        let mut slices: Vec<(LocalBox<[u64]>, Vec<u64>)> = Vec::new();
        let mut shared_slices: Vec<(LocalRc<[u64]>, Vec<u64>)> = Vec::new();
        let mut created = 0_usize;

        // The operation and vector limits bound per-case work without relying
        // on test timing. Their values are arbitrary but small.
        for op in ops.iter().take(128) {
            match *op {
                LocalOp::Alloc(value) => {
                    let allocation = arena.alloc(value);
                    assert_eq!(*allocation, value);
                    drop(allocation);
                }
                LocalOp::Box(_) => {
                    boxes.push(arena.alloc_box(Payload::new(&drops)));
                    created += 1;
                }
                LocalOp::Rc(_) => {
                    shared.push(arena.alloc_rc(Payload::new(&drops)));
                    created += 1;
                }
                LocalOp::CloneRc(index) => {
                    if !shared.is_empty() {
                        shared.push(shared[usize::from(index) % shared.len()].clone());
                    }
                }
                LocalOp::DropBox(index) => {
                    if !boxes.is_empty() {
                        let index = usize::from(index) % boxes.len();
                        drop(boxes.swap_remove(index));
                    }
                }
                LocalOp::DropRc(index) => {
                    if !shared.is_empty() {
                        let index = usize::from(index) % shared.len();
                        let removed = shared.swap_remove(index);
                        let allocation_drops = Rc::clone(&removed.allocation_drops);
                        let has_other_owner = shared.iter().any(|owner| LocalRc::ptr_eq(owner, &removed));
                        drop(removed);
                        assert_eq!(
                            allocation_drops.get(),
                            usize::from(!has_other_owner),
                            "LocalRc drops only its final owner"
                        );
                    }
                }
                LocalOp::VecBox(count) => {
                    let mut values = arena.alloc_vec();
                    let expected = (0..usize::from(count).min(16)).map(|value| value as u64).collect::<Vec<_>>();
                    values.extend(expected.iter().copied());
                    slices.push((values.into_boxed_slice(), expected));
                }
                LocalOp::VecRc(count) => {
                    let mut values = arena.alloc_vec();
                    let expected = (0..usize::from(count).min(16)).map(|value| value as u64).collect::<Vec<_>>();
                    values.extend(expected.iter().copied());
                    shared_slices.push((values.into_rc_slice(), expected));
                }
                LocalOp::DropSliceBox(index) => {
                    if !slices.is_empty() {
                        let index = usize::from(index) % slices.len();
                        let (slice, expected) = slices.swap_remove(index);
                        assert_eq!(&*slice, expected);
                    }
                }
                LocalOp::DropSliceRc(index) => {
                    if !shared_slices.is_empty() {
                        let index = usize::from(index) % shared_slices.len();
                        let (slice, expected) = shared_slices.swap_remove(index);
                        assert_eq!(&*slice, expected);
                    }
                }
                LocalOp::Reset => {
                    assert!(shared.iter().all(|owner| owner.allocation_drops.get() == 0));
                    arena.reset();
                    for (slice, expected) in &shared_slices {
                        assert_eq!(&**slice, expected);
                    }
                    for (slice, expected) in &slices {
                        assert_eq!(&**slice, expected);
                    }
                }
            }
        }

        for (slice, expected) in &slices {
            assert_eq!(&**slice, expected);
        }
        for (slice, expected) in &shared_slices {
            assert_eq!(&**slice, expected);
        }
        drop(boxes);
        drop(shared);
        drop(slices);
        drop(shared_slices);
        assert_eq!(drops.get(), created);
    });
}
