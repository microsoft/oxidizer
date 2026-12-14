// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocation event types.

use super::event::Address;

macro_rules! identifier {
    ($name:ident, $description:literal) => {
        #[doc = $description]
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        #[repr(transparent)]
        #[non_exhaustive]
        pub struct $name(u64);

        impl $name {
            /// Creates an identifier from its stable numeric representation.
            #[must_use]
            pub const fn new(value: u64) -> Self {
                Self(value)
            }

            /// Returns the stable numeric representation.
            #[must_use]
            pub const fn get(self) -> u64 {
                self.0
            }
        }
    };
}

identifier!(EventThreadId, "Allocator-defined identity of a thread performing an operation.");
identifier!(AllocationId, "Allocator-provided correlation key for allocation lifecycle events.");
identifier!(HeapId, "Identity assigned to an allocator heap.");

/// Allocator heap classification attached to allocation events.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum HeapKind {
    /// A general-purpose heap.
    General,
    /// A bump heap.
    Bump,
    /// A thread-targeted heap.
    Thread,
}

/// Allocator-specific fields attached to an allocation or deallocation event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Allocation {
    /// Allocator-provided correlation key, which can be a reused address.
    pub allocation_id: AllocationId,
    /// Allocator-defined identity of the thread performing the operation.
    pub event_thread_id: EventThreadId,
    /// Logical or native heap identity.
    pub heap_id: HeapId,
    /// Heap classification.
    pub heap_kind: HeapKind,
    /// Whether a bump heap was released before this deallocation.
    pub freed_after_heap_release: bool,
    /// Allocation address.
    pub address: Address,
    /// Requested size in bytes.
    pub size: u64,
    /// Requested alignment in bytes.
    pub alignment: u64,
}

impl Allocation {
    /// Creates an allocation event for a heap kind and address.
    #[inline]
    #[must_use]
    pub const fn new(
        allocation_id: AllocationId,
        event_thread_id: EventThreadId,
        heap_id: HeapId,
        heap_kind: HeapKind,
        address: Address,
    ) -> Self {
        Self {
            allocation_id,
            event_thread_id,
            heap_id,
            heap_kind,
            freed_after_heap_release: false,
            address,
            size: 0,
            alignment: 0,
        }
    }

    /// Sets whether a bump heap was released before deallocation.
    #[inline]
    #[must_use]
    pub const fn freed_after_heap_release(mut self, freed: bool) -> Self {
        self.freed_after_heap_release = freed;
        self
    }

    /// Sets the requested size in bytes.
    #[inline]
    #[must_use]
    pub const fn size(mut self, size: u64) -> Self {
        self.size = size;
        self
    }

    /// Sets the requested alignment in bytes.
    #[inline]
    #[must_use]
    pub const fn alignment(mut self, alignment: u64) -> Self {
        self.alignment = alignment;
        self
    }
}

/// One successful resize, recorded before the old block becomes reusable.
///
/// The actor is the thread in the event envelope. Equal addresses describe an
/// in-place resize. Failed requests do not create a successful resize event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Reallocation {
    /// Correlation key of the old allocation, not necessarily a lifetime identity.
    ///
    /// Later events can keep this key or use the new address as an address-based key.
    pub allocation_id: AllocationId,
    /// Logical or native heap identity.
    pub heap_id: HeapId,
    /// Allocator heap classification.
    pub heap_kind: HeapKind,
    /// Address that remains live until this event is recorded.
    pub old_address: Address,
    /// Address of the prepared replacement.
    pub new_address: Address,
    /// Previous requested size in bytes.
    pub old_size: u64,
    /// New requested size in bytes.
    pub new_size: u64,
    /// Requested alignment of both storage ranges, in bytes.
    pub alignment: u64,
}

impl Reallocation {
    /// Creates a resize event with both storage addresses and a heap kind.
    ///
    /// Pass `old_address` first and `new_address` second. When you already have
    /// the prior [`Allocation`], prefer [`Self::from_allocation`] so the two
    /// addresses cannot be swapped.
    #[inline]
    #[must_use]
    pub const fn new(
        allocation_id: AllocationId,
        heap_id: HeapId,
        heap_kind: HeapKind,
        old_address: Address,
        new_address: Address,
    ) -> Self {
        Self {
            allocation_id,
            heap_id,
            heap_kind,
            old_address,
            new_address,
            old_size: 0,
            new_size: 0,
            alignment: 0,
        }
    }

    /// Creates a resize from an existing allocation and a replacement address.
    ///
    /// The allocation identity, heap, kind, old address, old size, and
    /// alignment are copied from `allocation`. The new size starts at zero.
    #[inline]
    #[must_use]
    pub const fn from_allocation(allocation: Allocation, new_address: Address) -> Self {
        Self {
            allocation_id: allocation.allocation_id,
            heap_id: allocation.heap_id,
            heap_kind: allocation.heap_kind,
            old_address: allocation.address,
            new_address,
            old_size: allocation.size,
            new_size: 0,
            alignment: allocation.alignment,
        }
    }

    /// Sets the previous requested size in bytes.
    #[inline]
    #[must_use]
    pub const fn old_size(mut self, old_size: u64) -> Self {
        self.old_size = old_size;
        self
    }

    /// Sets the new requested size in bytes.
    #[inline]
    #[must_use]
    pub const fn new_size(mut self, new_size: u64) -> Self {
        self.new_size = new_size;
        self
    }

    /// Sets the requested alignment in bytes.
    #[inline]
    #[must_use]
    pub const fn alignment(mut self, alignment: u64) -> Self {
        self.alignment = alignment;
        self
    }
}
