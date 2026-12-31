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
use super::model_atomics::{AtomicU8, AtomicUsize};
use super::short_type_name;

const CHUNK_EMPTY: u8 = 0;
const CHUNK_WRITING: u8 = 1;
const CHUNK_WRITTEN: u8 = 2;

/// Assembles a `Vec<T>` from chunks written by parallel workers.
///
/// Multiple worker threads move disjoint chunks directly into one
/// pre-allocated output buffer, avoiding main-thread copying when joining.
///
/// If dropped without calling [`Self::into_vec`] (for example after a worker
/// panic), every chunk that finished writing is dropped and the buffer is freed
/// without leaking or double-dropping elements when element destructors return
/// normally.
pub struct DisjointVecBuilder<T> {
    buf: ManuallyDrop<Vec<T>>,
    endpoints: Box<[usize]>,
    state: Box<[AtomicU8]>,
    #[cfg(test)]
    initialized: Box<[AtomicUsize]>,
}

// SAFETY: `write_chunk` partitions `buf` into non-overlapping
// `[endpoints[i]..endpoints[i + 1]]` ranges validated at construction and
// guards each chunk with an atomic `CHUNK_EMPTY -> CHUNK_WRITING` transition.
unsafe impl<T: Send> Sync for DisjointVecBuilder<T> {}
// SAFETY: `DisjointVecBuilder<T>` owns `Vec<T>` and moves `T` across threads.
unsafe impl<T: Send> Send for DisjointVecBuilder<T> {}

impl<T> DisjointVecBuilder<T> {
    /// Creates an assembler for contiguous chunks of the given lengths.
    ///
    /// Computes prefix-sum endpoints and allocates a single `Vec<T>` with exact
    /// capacity for the sum of `lens`.
    #[must_use]
    pub fn from_chunk_lens(lens: &[usize]) -> Self {
        let mut endpoints = Vec::with_capacity(lens.len() + 1);
        let mut total_len = 0usize;
        endpoints.push(0);
        for &len in lens {
            total_len = total_len.checked_add(len).expect("disjoint vec total length overflowed usize");
            endpoints.push(total_len);
        }
        let state: Box<[AtomicU8]> = (0..lens.len()).map(|_| AtomicU8::new(CHUNK_EMPTY)).collect();
        Self {
            buf: ManuallyDrop::new(Vec::with_capacity(total_len)),
            endpoints: endpoints.into_boxed_slice(),
            state,
            #[cfg(test)]
            initialized: lens.iter().map(|_| AtomicUsize::new(0)).collect(),
        }
    }

    fn total_len(&self) -> usize {
        self.endpoints[self.state.len()]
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
        let slot = &self.state[chunk_index];
        // SAFETY: `self.endpoints` has length `self.state.len() + 1` and
        // indexing `self.state[chunk_index]` succeeded, so both `chunk_index`
        // and `chunk_index + 1` are in bounds.
        let (offset, len) = unsafe {
            let offset = *self.endpoints.get_unchecked(chunk_index);
            let end = *self.endpoints.get_unchecked(chunk_index + 1);
            (offset, end - offset)
        };
        assert_eq!(items.len(), len, "disjoint chunk length mismatch");
        // Relaxed success ordering is sufficient: claiming a slot does not read
        // any prior payload from its disjoint range, and the `Release` store of
        // `CHUNK_WRITTEN` below pairs with `into_vec`'s `Acquire` load.
        assert!(
            slot.compare_exchange(CHUNK_EMPTY, CHUNK_WRITING, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok(),
            "disjoint chunk written more than once"
        );
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "For an empty chunk, the aligned Vec pointers remain valid for a zero-element copy and set_len(0) preserves ownership and allocation.")]
        if len != 0 {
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
        slot.store(CHUNK_WRITTEN, Ordering::Release);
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
        for (chunk_index, initialized) in self.initialized.iter().enumerate() {
            let len = self.endpoints[chunk_index + 1] - self.endpoints[chunk_index];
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
            vec.set_len(this.total_len());
            let endpoints = ptr::read(&raw const this.endpoints);
            let state = ptr::read(&raw const this.state);
            #[cfg(test)]
            let initialized = ptr::read(&raw const this.initialized);
            drop(endpoints);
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
        for i in 0..self.state.len() {
            if self.state[i].load(Ordering::Relaxed) == CHUNK_WRITTEN {
                let offset = self.endpoints[i];
                let len = self.endpoints[i + 1] - offset;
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
                        ptr::drop_in_place(ptr::slice_from_raw_parts_mut(base.add(offset), len));
                    }
                }
            } else {
                #[cfg(test)]
                assert_eq!(
                    self.initialized[i].load(Ordering::Acquire),
                    0,
                    "unwritten chunks must have no initialized elements"
                );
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
        f.debug_struct(short_type_name::<Self>())
            .field("total_len", &self.total_len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::String;
    use alloc::sync::Arc;
    use alloc::vec;
    use alloc::vec::Vec;
    use std::thread;

    use super::DisjointVecBuilder;

    #[test]
    fn disjoint_vec_builder_assembles_parallel_chunks() {
        let builder = Arc::new(DisjointVecBuilder::<String>::from_chunk_lens(&[3, 0, 2]));
        let t1 = {
            let builder = Arc::clone(&builder);
            thread::spawn(move || {
                builder.write_chunk(0, vec!["a".into(), "b".into(), "c".into()]);
            })
        };
        let t2 = {
            let builder = Arc::clone(&builder);
            thread::spawn(move || {
                builder.write_chunk(1, Vec::new());
                builder.write_chunk(2, vec!["d".into(), "e".into()]);
            })
        };
        t1.join().unwrap();
        t2.join().unwrap();
        let out = Arc::try_unwrap(builder).ok().unwrap().into_vec();
        assert_eq!(out, vec!["a", "b", "c", "d", "e"]);
    }
}
