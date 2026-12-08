// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::panic::Location;

use seismograph::recorder::runtime::TaskId;

/// Identifies one task and the source location used to create its identity.
///
/// A runtime can retain this identity independently of monitoring and use it
/// for task lifecycle events.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TaskIdentity {
    id: TaskId,
    location: &'static Location<'static>,
}

impl TaskIdentity {
    /// Creates a new task ID associated with the given static source location.
    ///
    /// Each call creates a distinct task ID. This does not start or register a task.
    ///
    /// # Panics
    ///
    /// Panics if process task IDs are exhausted.
    #[must_use]
    pub fn from_location(location: &'static Location<'static>) -> Self {
        Self {
            id: crate::runtime::allocate_task_id(),
            location,
        }
    }

    /// Returns the process-wide task ID.
    #[inline]
    #[must_use]
    pub const fn id(self) -> TaskId {
        self.id
    }

    /// Returns the source location supplied when this identity was created.
    #[inline]
    #[must_use]
    pub const fn location(self) -> &'static Location<'static> {
        self.location
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identities_allocate_distinct_ids_for_the_same_static_location() {
        let location = Location::caller();
        let first = TaskIdentity::from_location(location);
        let second = TaskIdentity::from_location(location);

        assert_ne!(first.id(), second.id());
        assert!(std::ptr::eq(first.location(), location));
        assert!(std::ptr::eq(second.location(), location));
    }
}
