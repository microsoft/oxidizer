// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The allocation event format shared by the backends.
//!
//! [`crate::Rallocator`] rejects failed operations before calling these helpers.
//!
//! [`crate::Rallocator`] calls these helpers synchronously from its
//! [`GlobalAlloc`](std::alloc::GlobalAlloc) methods: `alloc`, `alloc_zeroed`,
//! `dealloc`, and `realloc`.
//! Code reached from this allocator recording path must not unwind out of the
//! allocator. Unwinding across a `GlobalAlloc` method is undefined behavior.
//!
//! `seismograph::recorder::try_record` lets event-builder panics propagate for
//! ordinary callers. That behavior does not allow a panic to leave the
//! allocator recording path. It does not promise that arbitrary Seismograph
//! event builders cannot panic.

use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind, Reallocation};
use seismograph::recorder::event::{Address, EventClass, Record};

pub(super) fn emit(address: *mut u8, size: usize, alignment: usize, freed: bool) {
    seismograph::record(EventClass::Allocation, || {
        // This is an address correlation key, not a unique lifetime ID.
        let allocation = Allocation::new(
            AllocationId::new(address.addr() as u64),
            EventThreadId::new(0),
            HeapId::new(0),
            HeapKind::General,
            Address::from_ptr(address),
        )
        .size(size as u64)
        .alignment(alignment as u64);
        Some(if freed {
            Record::deallocation(allocation)
        } else {
            Record::allocation(allocation)
        })
    });
}

pub(super) fn resize(old: *mut u8, new: *mut u8, old_size: usize, new_size: usize, alignment: usize) {
    seismograph::record(EventClass::Allocation, || {
        Some(Record::reallocation(
            Reallocation::new(
                AllocationId::new(old.addr() as u64),
                HeapId::new(0),
                HeapKind::General,
                Address::from_ptr(old),
                Address::from_ptr(new),
            )
            .old_size(old_size as u64)
            .new_size(new_size as u64)
            .alignment(alignment as u64),
        ))
    });
}
