// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Unified call-site identity combining captured stacks and recorded source locations.

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};

use seismograph::Location;

use crate::StackId;

/// Identity mode used by a [`CallSite`] for equality, ordering, and hashing.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum CallSiteKind {
    /// Neither a captured stack nor a recorded source location is present.
    Unknown,
    /// Identified by a recorded source location when no stack was captured.
    Location,
    /// Identified by a captured call stack, with optional source location metadata.
    Stack,
}

#[derive(Eq, Hash, Ord, PartialEq, PartialOrd)]
enum CallSiteKey<'a> {
    Unknown,
    Location(&'a Location),
    Stack(&'a StackId),
}

/// Unified call-site identity combining an optional captured stack and an optional recorded source location.
///
/// Grouping, equality, ordering, and hashing prefer the strongest available identity:
///
/// 1. Captured call stack ([`StackId`]), when present.
/// 2. Recorded source location ([`Location`]), when no stack was captured.
/// 3. Unknown ([`CallSiteKind::Unknown`]), when neither is present.
///
/// When both a stack and a source location are captured, the stack defines identity
/// while the source location remains available through [`CallSite::location`].
#[derive(Clone, Debug, Default)]
pub struct CallSite {
    stack_id: Option<StackId>,
    location: Option<Location>,
}

impl CallSite {
    /// Creates a call site from an optional captured stack and an optional recorded location.
    #[must_use]
    pub const fn new(stack_id: Option<StackId>, location: Option<Location>) -> Self {
        Self { stack_id, location }
    }

    /// Creates an unknown call site with neither a stack nor a source location.
    #[must_use]
    pub const fn unknown() -> Self {
        Self {
            stack_id: None,
            location: None,
        }
    }

    /// Creates a call site identified by a captured stack.
    #[must_use]
    pub const fn from_stack(stack_id: StackId) -> Self {
        Self {
            stack_id: Some(stack_id),
            location: None,
        }
    }

    /// Creates a call site identified by a recorded source location.
    #[must_use]
    pub const fn from_location(location: Location) -> Self {
        Self {
            stack_id: None,
            location: Some(location),
        }
    }

    /// Returns the active identity mode used for grouping and hashing.
    #[must_use]
    pub const fn kind(&self) -> CallSiteKind {
        if self.stack_id.is_some() {
            CallSiteKind::Stack
        } else if self.location.is_some() {
            CallSiteKind::Location
        } else {
            CallSiteKind::Unknown
        }
    }

    /// Returns the captured stack identity, when present.
    #[must_use]
    pub fn stack_id(&self) -> Option<StackId> {
        self.stack_id.clone()
    }

    /// Returns the recorded source location, when present.
    #[must_use]
    pub fn location(&self) -> Option<&Location> {
        self.location.as_ref()
    }

    /// Returns `true` when neither a stack nor a source location was captured.
    #[must_use]
    pub const fn is_unknown(&self) -> bool {
        self.stack_id.is_none() && self.location.is_none()
    }

    fn key(&self) -> CallSiteKey<'_> {
        if let Some(stack_id) = &self.stack_id {
            CallSiteKey::Stack(stack_id)
        } else if let Some(location) = &self.location {
            CallSiteKey::Location(location)
        } else {
            CallSiteKey::Unknown
        }
    }

    pub(crate) fn merge_location(&mut self, location: Option<&Location>) {
        if self.location.is_none()
            && let Some(location) = location
        {
            self.location = Some(location.clone());
        }
    }
}

impl PartialEq for CallSite {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for CallSite {}

impl PartialOrd for CallSite {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for CallSite {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key().cmp(&other.key())
    }
}

impl Hash for CallSite {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    use seismograph::Location;

    use super::{CallSite, CallSiteKind};
    use crate::StackId;

    fn hash_of(site: &CallSite) -> u64 {
        let mut hasher = DefaultHasher::new();
        site.hash(&mut hasher);
        hasher.finish()
    }

    #[test]
    fn call_site_prefers_stack_then_location_then_unknown_for_identity_and_hashing() {
        let stack_a = StackId::from_index(0).unwrap();
        let stack_b = StackId::from_index(1).unwrap();
        let loc_a = Location::new("src/a.rs", 10, 2);
        let loc_b = Location::new("src/b.rs", 20, 4);

        let unknown = CallSite::default();
        assert_eq!(unknown, CallSite::unknown());
        assert_eq!(unknown.kind(), CallSiteKind::Unknown);
        assert!(unknown.is_unknown());
        assert_eq!(unknown.stack_id(), None);
        assert_eq!(unknown.location(), None);

        let only_loc_a = CallSite::from_location(loc_a.clone());
        let only_loc_b = CallSite::from_location(loc_b.clone());
        assert_eq!(only_loc_a.kind(), CallSiteKind::Location);
        assert!(!only_loc_a.is_unknown());
        assert_eq!(only_loc_a.stack_id(), None);
        assert_eq!(only_loc_a.location(), Some(&loc_a));
        assert_ne!(only_loc_a, only_loc_b);
        assert_ne!(hash_of(&only_loc_a), hash_of(&only_loc_b));

        let stack_only = CallSite::from_stack(stack_a.clone());
        let stack_with_loc_a = CallSite::new(Some(stack_a.clone()), Some(loc_a.clone()));
        let stack_with_loc_b = CallSite::new(Some(stack_a.clone()), Some(loc_b.clone()));
        let other_stack = CallSite::new(Some(stack_b), Some(loc_a.clone()));

        assert_eq!(stack_only.kind(), CallSiteKind::Stack);
        assert_eq!(stack_with_loc_a.kind(), CallSiteKind::Stack);
        assert!(!stack_only.is_unknown());
        assert_eq!(stack_only.stack_id(), Some(stack_a));
        assert_eq!(stack_with_loc_a.location(), Some(&loc_a));
        assert_eq!(stack_only, stack_with_loc_a);
        assert_eq!(stack_with_loc_a, stack_with_loc_b);
        assert_eq!(hash_of(&stack_only), hash_of(&stack_with_loc_a));
        assert_eq!(hash_of(&stack_with_loc_a), hash_of(&stack_with_loc_b));
        assert_ne!(stack_with_loc_a, other_stack);
        assert_ne!(stack_with_loc_a, only_loc_a);

        assert!(unknown < only_loc_a);
        assert!(only_loc_a < only_loc_b);
        assert!(only_loc_b < stack_only);
        assert!(stack_only < other_stack);
        assert_eq!(stack_only.partial_cmp(&stack_with_loc_a), Some(std::cmp::Ordering::Equal));

        let mut merged = stack_only;
        merged.merge_location(None);
        assert_eq!(merged.location(), None);
        merged.merge_location(Some(&loc_a));
        assert_eq!(merged.location(), Some(&loc_a));
        merged.merge_location(Some(&loc_b));
        assert_eq!(merged.location(), Some(&loc_a));
    }
}
