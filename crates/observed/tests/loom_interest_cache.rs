// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Loom models for the table in which a Sink remembers the interest of its
//! processors (`src/sink/interest_cache.rs`).
//!
//! These model the production algorithm rather than the production type,
//! because Loom cannot instrument its `std` synchronization primitives. Keep
//! `Entry::read` and `Entry::write` in step with the source.

#![cfg(loom)]
#![allow(clippy::unwrap_used, reason = "a join fails only after a prior model failure")]

use loom::sync::Arc;
use loom::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};
use loom::thread;

/// The processors that receive an event without a question, and the
/// processors that the Sink asks.
type Classification = (u64, u64);

const FIRST: Classification = (0b01, 0b10);
const SECOND: Classification = (0b10, 0b01);
const THIRD: Classification = (0b11, 0);

/// The fields of an entry that its sequence guards.
#[derive(Default)]
struct Entry {
    sequence: AtomicU64,
    generation: AtomicU64,
    always: AtomicU64,
    ask: AtomicU64,
}

impl Entry {
    fn read(&self, generation: u64) -> Option<Classification> {
        let sequence = self.sequence.load(Ordering::Acquire);
        let remembered = self.generation.load(Ordering::Relaxed);
        let classification = (self.always.load(Ordering::Relaxed), self.ask.load(Ordering::Relaxed));
        fence(Ordering::Acquire);
        let usable = sequence.is_multiple_of(2) && remembered == generation;
        (usable && self.sequence.load(Ordering::Relaxed) == sequence).then_some(classification)
    }

    fn write(&self, generation: u64, (always, ask): Classification) {
        let sequence = self.sequence.load(Ordering::Relaxed);
        self.sequence.store(sequence.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        self.generation.store(generation, Ordering::Relaxed);
        self.always.store(always, Ordering::Relaxed);
        self.ask.store(ask, Ordering::Relaxed);
        self.sequence.store(sequence.wrapping_add(2), Ordering::Release);
    }
}

/// Starts a thread that makes the `writes`, one after the other. The source
/// lets one writer at a time change the entries.
fn spawn_writer(entry: &Arc<Entry>, writes: &'static [(u64, Classification)]) -> thread::JoinHandle<()> {
    let entry = Arc::clone(entry);
    thread::spawn(move || {
        for &(generation, classification) in writes {
            entry.write(generation, classification);
        }
    })
}

#[test]
fn a_reader_sees_one_whole_classification_or_none() {
    loom::model(|| {
        let entry = Arc::new(Entry::default());
        entry.write(1, FIRST);
        let writer = spawn_writer(&entry, &[(1, SECOND), (1, THIRD)]);

        let seen = entry.read(1);
        assert!(matches!(seen, None | Some(FIRST | SECOND | THIRD)), "a mix of two writes: {seen:?}");

        writer.join().unwrap();
        assert_eq!(entry.read(1), Some(THIRD));
    });
}

#[test]
fn a_reader_never_pairs_a_generation_with_the_classification_of_another() {
    loom::model(|| {
        let entry = Arc::new(Entry::default());
        entry.write(1, FIRST);
        let writer = spawn_writer(&entry, &[(2, SECOND)]);

        let new = entry.read(2);
        assert!(matches!(new, None | Some(SECOND)), "generation 2 with {new:?}");
        let old = entry.read(1);
        assert!(matches!(old, None | Some(FIRST)), "generation 1 with {old:?}");

        writer.join().unwrap();
    });
}

#[test]
fn a_published_entry_holds_its_whole_first_classification() {
    loom::model(|| {
        let entry = Arc::new(Entry::default());
        // Stands for the type of the entry, which the source sets through a
        // `OnceLock` after the first write.
        let published = Arc::new(AtomicBool::new(false));
        let writer = {
            let entry = Arc::clone(&entry);
            let published = Arc::clone(&published);
            thread::spawn(move || {
                entry.write(1, FIRST);
                published.store(true, Ordering::Release);
            })
        };

        if published.load(Ordering::Acquire) {
            assert_eq!(entry.read(1), Some(FIRST));
        }

        writer.join().unwrap();
    });
}
