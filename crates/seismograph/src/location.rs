// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::panic::Location as PanicLocation;
use std::sync::Arc;

/// Source code location attached to a recorded event.
///
/// Stores either a static [`std::panic::Location`] captured in the producing
/// process or owned file, line, and column coordinates decoded from a snapshot.
/// Equality, ordering, and hashing compare file, line, and column regardless
/// of storage representation.
///
/// # Examples
///
/// ```
/// use seismograph::Location;
///
/// let caller = std::panic::Location::caller();
/// let static_location = Location::from(caller);
/// let owned_location = Location::new(caller.file(), caller.line(), caller.column());
/// assert_eq!(static_location, owned_location);
/// ```
#[derive(Clone)]
#[non_exhaustive]
pub struct Location {
    inner: LocationKind,
}

#[derive(Clone)]
enum LocationKind {
    Static(&'static PanicLocation<'static>),
    Owned(OwnedLocationArc),
}

#[derive(Clone)]
struct OwnedLocationArc(Option<Arc<OwnedLocation>>);

impl OwnedLocationArc {
    fn new(location: OwnedLocation) -> Self {
        Self(Some(Arc::new(location)))
    }

    fn get(&self) -> &OwnedLocation {
        self.0.as_deref().expect("OwnedLocationArc retains its inner Arc until Drop")
    }
}

impl Drop for OwnedLocationArc {
    fn drop(&mut self) {
        let _suppression = crate::recorder::SuppressionGuard::enter();
        // Dropped in reverse declaration order so the Arc frees while suppression is active.
        let _owned = self.0.take();
    }
}

struct OwnedLocation {
    file: Box<str>,
    line: u32,
    column: u32,
}

impl Location {
    /// Creates an owned source location from file, line, and column coordinates.
    #[must_use]
    pub fn new(file: impl AsRef<str>, line: u32, column: u32) -> Self {
        let file = file.as_ref();
        let _suppression = crate::recorder::SuppressionGuard::enter();
        Self {
            inner: LocationKind::Owned(OwnedLocationArc::new(OwnedLocation {
                file: Box::from(file),
                line,
                column,
            })),
        }
    }

    /// Wraps a static [`std::panic::Location`] without allocating.
    #[must_use]
    pub const fn from_static(location: &'static PanicLocation<'static>) -> Self {
        Self {
            inner: LocationKind::Static(location),
        }
    }

    /// Returns the source file path.
    #[must_use]
    pub fn file(&self) -> &str {
        match &self.inner {
            LocationKind::Static(location) => location.file(),
            LocationKind::Owned(location) => &location.get().file,
        }
    }

    /// Returns the 1-based source line number.
    #[must_use]
    pub fn line(&self) -> u32 {
        match &self.inner {
            LocationKind::Static(location) => location.line(),
            LocationKind::Owned(location) => location.get().line,
        }
    }

    /// Returns the 1-based source column number.
    #[must_use]
    pub fn column(&self) -> u32 {
        match &self.inner {
            LocationKind::Static(location) => location.column(),
            LocationKind::Owned(location) => location.get().column,
        }
    }

    pub(crate) fn static_addr(&self) -> Option<usize> {
        match self.inner {
            LocationKind::Static(location) => Some(std::ptr::from_ref(location) as usize),
            LocationKind::Owned(_) => None,
        }
    }

    fn key(&self) -> (&str, u32, u32) {
        (self.file(), self.line(), self.column())
    }
}

impl From<&'static PanicLocation<'static>> for Location {
    fn from(location: &'static PanicLocation<'static>) -> Self {
        Self::from_static(location)
    }
}

impl PartialEq for Location {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

const _: () = assert!(std::mem::size_of::<Option<Location>>() <= 16);

impl Eq for Location {}

impl PartialOrd for Location {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Location {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key().cmp(&other.key())
    }
}

impl Hash for Location {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

impl fmt::Debug for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Location")
            .field("file", &self.file())
            .field("line", &self.line())
            .field("column", &self.column())
            .finish()
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.file(), self.line(), self.column())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_addr_matches_pointer_for_static_locations_only() {
        let caller = PanicLocation::caller();
        let static_location = Location::from_static(caller);
        let owned_location = Location::new(caller.file(), caller.line(), caller.column());

        assert_eq!(static_location.static_addr(), Some(std::ptr::from_ref(caller) as usize));
        assert_eq!(owned_location.static_addr(), None);
    }
}
