// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::mem::ManuallyDrop;
#[cfg(not(test))]
use core::sync::atomic::AtomicU8;
use core::sync::atomic::Ordering;
use core::{fmt, ptr};
#[cfg(test)]
use std::thread;

#[cfg(test)]
use super::model_atomics::{AtomicU8, AtomicUsize};

const CHUNK_EMPTY: u8 = 0;
const CHUNK_WRITING: u8 = 1;
const CHUNK_WRITTEN: u8 = 2;

/// Parallel `Vec<T>` assembler that lets multiple worker threads move disjoint
/// chunks directly into one pre-allocated output buffer without main-thread
/// copying.
///
/// If dropped without calling [`Self::into_vec`] (for example after a worker
/// panic), every chunk that finished writing is cleanly dropped and the buffer
/// is freed without leaking or double-dropping elements.
pub struct DisjointVecBuilder<T> {
    buf: ManuallyDrop<Vec<T>>,
    total_len: usize,
    offsets: Box<[usize]>,
    lens: Box<[usize]>,
    state: Box<[AtomicU8]>,
    #[cfg(test)]
    initialized: Box<[AtomicUsize]>,
}

// SAFETY: `write_chunk` partitions `buf` into non-overlapping `[offset..offset+len]`
// ranges validated at construction and guards each chunk with an atomic
// `CHUNK_EMPTY -> CHUNK_WRITING` transition.
unsafe impl<T: Send> Sync for DisjointVecBuilder<T> {}
// SAFETY: `DisjointVecBuilder<T>` owns `Vec<T>` and moves `T` across threads.
unsafe impl<T: Send> Send for DisjointVecBuilder<T> {}

impl<T> DisjointVecBuilder<T> {
    /// Creates an assembler for contiguous chunks of the given lengths.
    ///
    /// Computes prefix-sum offsets and allocates a single `Vec<T>` with exact
    /// capacity for the sum of `lens`.
    #[must_use]
    pub fn from_chunk_lens(lens: &[usize]) -> Self {
        let mut offsets = Vec::with_capacity(lens.len());
        let mut state = Vec::with_capacity(lens.len());
        let mut total_len = 0usize;
        for &len in lens {
            offsets.push(total_len);
            total_len = total_len.checked_add(len).expect("disjoint vec total length overflowed usize");
            state.push(AtomicU8::new(CHUNK_EMPTY));
        }
        Self {
            buf: ManuallyDrop::new(Vec::with_capacity(total_len)),
            total_len,
            offsets: offsets.into_boxed_slice(),
            lens: lens.to_vec().into_boxed_slice(),
            state: state.into_boxed_slice(),
            #[cfg(test)]
            initialized: lens.iter().map(|_| AtomicUsize::new(0)).collect(),
        }
    }

    /// Moves every element of `items` into the disjoint slice reserved for
    /// `chunk_index`.
    ///
    /// # Panics
    ///
    /// Panics if `chunk_index` is out of bounds, `items.len()` does not match
    /// the declared chunk length, or `chunk_index` was already written.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn write_chunk(&self, chunk_index: usize, mut items: Vec<T>) {
        assert_eq!(items.len(), self.lens[chunk_index], "disjoint chunk length mismatch");
        assert!(
            self.state[chunk_index]
                .compare_exchange(CHUNK_EMPTY, CHUNK_WRITING, Ordering::Acquire, Ordering::Relaxed,)
                .is_ok(),
            "disjoint chunk written more than once"
        );
        let len = items.len();
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "For an empty chunk, the aligned Vec pointers remain valid for a zero-element copy and set_len(0) preserves ownership and allocation.")]
        if len != 0 {
            let offset = self.offsets[chunk_index];
            // SAFETY: `buf` was allocated with `total_len` capacity,
            // `offset + len <= total_len`, no other thread can access this
            // disjoint range (`compare_exchange` succeeded), and setting
            // `items`'s length to 0 transfers ownership of every `T` without
            // running their destructors when `items` is dropped.
            unsafe {
                let dst = self.buf.as_ptr().cast_mut().add(offset);
                ptr::copy_nonoverlapping(items.as_ptr(), dst, len);
                items.set_len(0);
            }
            #[cfg(test)]
            assert_eq!(items.len(), 0, "copied items must transfer ownership before their Vec drops");
            #[cfg(test)]
            self.initialized[chunk_index].store(len, Ordering::Release);
        }
        self.state[chunk_index].store(CHUNK_WRITTEN, Ordering::Release);
    }

    /// Finalizes and returns the assembled `Vec<T>`.
    ///
    /// # Panics
    ///
    /// Panics if any chunk was not written before calling `into_vec`.
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn into_vec(self) -> Vec<T> {
        #[cfg(test)]
        for (initialized, &len) in self.initialized.iter().zip(&self.lens) {
            assert_eq!(
                initialized.load(Ordering::Acquire),
                len,
                "every returned element must have been initialized"
            );
        }
        for slot in &self.state {
            assert_eq!(
                slot.load(Ordering::Acquire),
                CHUNK_WRITTEN,
                "disjoint chunk was not written before finalizing"
            );
        }
        let mut this = ManuallyDrop::new(self);
        let this = &mut *this;
        // SAFETY: Every disjoint chunk has reached `CHUNK_WRITTEN` with
        // Release/Acquire synchronization. Suppressing Drop before taking
        // fields avoids another owning move that invalidates their
        // transferred pointers. Each metadata box is taken and dropped once.
        unsafe {
            let mut vec = ManuallyDrop::take(&mut this.buf);
            vec.set_len(this.total_len);
            let offsets = ptr::read(&raw const this.offsets);
            let lens = ptr::read(&raw const this.lens);
            let state = ptr::read(&raw const this.state);
            #[cfg(test)]
            let initialized = ptr::read(&raw const this.initialized);
            drop(offsets);
            drop(lens);
            drop(state);
            #[cfg(test)]
            drop(initialized);
            vec
        }
    }
}

impl<T> Drop for DisjointVecBuilder<T> {
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn drop(&mut self) {
        let base = self.buf.as_mut_ptr();
        #[cfg(test)]
        if thread::panicking() {
            for (i, initialized) in self.initialized.iter().enumerate() {
                let len = initialized.load(Ordering::Acquire);
                if len != 0 {
                    // SAFETY: Only completed ownership transfers are counted;
                    // the last owner has exclusive access to each stored range.
                    unsafe {
                        ptr::drop_in_place(ptr::slice_from_raw_parts_mut(base.add(self.offsets[i]), len));
                    }
                }
            }
            // SAFETY: The zero-length Vec owns only the backing allocation.
            unsafe { ManuallyDrop::drop(&mut self.buf) };
            return;
        }
        for i in 0..self.state.len() {
            if self.state[i].load(Ordering::Relaxed) == CHUNK_WRITTEN {
                let len = self.lens[i];
                #[cfg(test)]
                assert_eq!(
                    self.initialized[i].load(Ordering::Acquire),
                    len,
                    "every dropped element must have been initialized"
                );
                // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Dropping an initialized zero-length slice invokes no element destructors and does not change the backing allocation.")]
                if len != 0 {
                    // SAFETY: Chunk `i` was initialized and we have exclusive
                    // access in `Drop`.
                    unsafe {
                        ptr::drop_in_place(ptr::slice_from_raw_parts_mut(base.add(self.offsets[i]), len));
                    }
                }
            }
        }
        // SAFETY: `self.buf` has len 0 so dropping it frees only its backing
        // allocation without double-dropping any elements.
        unsafe {
            ManuallyDrop::drop(&mut self.buf);
        }
    }
}

impl<T> fmt::Debug for DisjointVecBuilder<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DisjointVecBuilder")
            .field("total_len", &self.total_len)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::String;
    use alloc::sync::Arc;
    use alloc::vec;
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use super::DisjointVecBuilder;

    #[test]
    fn disjoint_vec_builder_assembles_parallel_chunks_and_drops_cleanly_on_abort() {
        static PARTIAL_DROPS: AtomicUsize = AtomicUsize::new(0);
        struct Tracked;
        impl Drop for Tracked {
            fn drop(&mut self) {
                PARTIAL_DROPS.fetch_add(1, Ordering::Relaxed);
            }
        }

        let builder = Arc::new(DisjointVecBuilder::<String>::from_chunk_lens(&[3, 0, 2]));
        let b1 = Arc::clone(&builder);
        let b2 = Arc::clone(&builder);
        let t1 = thread::spawn(move || {
            b1.write_chunk(0, vec!["a".into(), "b".into(), "c".into()]);
        });
        let t2 = thread::spawn(move || {
            b2.write_chunk(1, Vec::new());
            b2.write_chunk(2, vec!["d".into(), "e".into()]);
        });
        t1.join().unwrap();
        t2.join().unwrap();
        let out = Arc::try_unwrap(builder).ok().unwrap().into_vec();
        assert_eq!(out, vec!["a", "b", "c", "d", "e"]);

        // Partial write + drop must drop only written chunks without UB.
        PARTIAL_DROPS.store(0, Ordering::Relaxed);
        let partial = DisjointVecBuilder::<Tracked>::from_chunk_lens(&[2, 3]);
        partial.write_chunk(0, vec![Tracked, Tracked]);
        drop(partial);
        assert_eq!(PARTIAL_DROPS.load(Ordering::Relaxed), 2);
    }
}
