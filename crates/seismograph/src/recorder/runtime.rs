// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime event types.

use std::num::NonZeroU64;

macro_rules! identifier {
    ($name:ident, $description:literal) => {
        #[doc = $description]
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        #[repr(transparent)]
        #[non_exhaustive]
        pub struct $name(NonZeroU64);

        impl $name {
            /// Reconstructs an identifier from its stable numeric representation.
            #[must_use]
            pub const fn from_raw(value: u64) -> Option<Self> {
                match NonZeroU64::new(value) {
                    Some(value) => Some(Self(value)),
                    None => None,
                }
            }

            /// Returns the stable numeric representation.
            #[must_use]
            pub const fn get(self) -> u64 {
                self.0.get()
            }
        }
    };
}

identifier!(RuntimeId, "Process-monotonic identity assigned to a logical runtime.");
identifier!(TaskId, "Process-monotonic identity assigned to a runtime task.");
identifier!(TransferId, "Process-monotonic identity assigned to an instance transfer.");
identifier!(
    TypeDescriptorId,
    "Process-local identity assigned to a task or instance type descriptor."
);

/// Fixed numeric context carried by a runtime event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct RuntimeEvent {
    /// Logical runtime that owns the event.
    pub runtime_id: RuntimeId,
    /// Task or instance type descriptor, when the event has one.
    pub type_id: Option<TypeDescriptorId>,
    /// Primary task, transfer, type, or driver identity selected by the event kind.
    pub subject_id: u64,
    /// Related task, worker, transfer, or type identity selected by the event kind.
    pub related_id: u64,
    /// First event-specific numeric value.
    pub value_0: u64,
    /// Second event-specific numeric value.
    pub value_1: u64,
}

impl RuntimeEvent {
    /// Creates context for a runtime.
    ///
    /// The type identity is absent. Event-specific numeric fields are zero.
    #[inline]
    #[must_use]
    pub const fn new(runtime_id: RuntimeId) -> Self {
        Self {
            runtime_id,
            type_id: None,
            subject_id: 0,
            related_id: 0,
            value_0: 0,
            value_1: 0,
        }
    }

    /// Sets the task or instance type descriptor.
    #[inline]
    #[must_use]
    pub const fn type_id(mut self, type_id: TypeDescriptorId) -> Self {
        self.type_id = Some(type_id);
        self
    }

    /// Sets the primary event-specific identity.
    #[inline]
    #[must_use]
    pub const fn subject_id(mut self, subject_id: u64) -> Self {
        self.subject_id = subject_id;
        self
    }

    /// Sets the related event-specific identity.
    #[inline]
    #[must_use]
    pub const fn related_id(mut self, related_id: u64) -> Self {
        self.related_id = related_id;
        self
    }

    /// Sets the first event-specific numeric value.
    #[inline]
    #[must_use]
    pub const fn value_0(mut self, value: u64) -> Self {
        self.value_0 = value;
        self
    }

    /// Sets the second event-specific numeric value.
    #[inline]
    #[must_use]
    pub const fn value_1(mut self, value: u64) -> Self {
        self.value_1 = value;
        self
    }
}
