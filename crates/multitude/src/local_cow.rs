// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Local counterpart to [`Cow`](crate::Cow). Keep both implementations aligned
//! with the checklist in `docs/IMPLEMENTATION.md`.

use core::borrow::Borrow;
use core::cmp::Ordering;
use core::fmt::{self, Debug, Display, Formatter};
use core::hash::{Hash, Hasher};
use core::ops::Deref;

use allocator_api2::alloc::{Allocator, Global};
#[cfg(any(test, feature = "serde"))]
use serde::{Serialize, Serializer};

use crate::{AllocError, LocalArena, LocalBox, SmartPointerPointee};

/// A value that is either borrowed or owned by an arena-backed [`LocalBox`].
///
/// Unlike [`alloc::borrow::Cow`], copying owned storage requires a [`LocalArena`].
/// [`LocalCow::clone_in`] and [`LocalCow::try_clone_in`] preserve the current
/// variant and allocate only for owned data. Use [`LocalCow::into_owned`] or
/// [`LocalCow::to_mut`] to promote borrowed data into arena-owned storage.
///
/// ```
/// use multitude::{LocalArena, LocalCow};
///
/// let arena = LocalArena::new();
/// let mut value: LocalCow<'_, str> = LocalCow::Borrowed("hello");
/// value.to_mut(&arena).make_ascii_uppercase();
/// assert_eq!(&*value, "HELLO");
/// assert!(value.is_owned());
/// ```
pub enum LocalCow<'a, T: ?Sized + SmartPointerPointee, A: Allocator + Clone = Global> {
    /// A value borrowed from existing storage.
    Borrowed(&'a T),
    /// A value owned by an escape-capable arena smart pointer.
    Owned(LocalBox<T, A>),
}

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone> LocalCow<'_, T, A> {
    /// Returns `true` when the value is borrowed.
    #[must_use]
    pub const fn is_borrowed(&self) -> bool {
        matches!(self, Self::Borrowed(_))
    }

    /// Returns `true` when the value is arena-owned.
    #[must_use]
    pub const fn is_owned(&self) -> bool {
        matches!(self, Self::Owned(_))
    }
}

impl<T: Clone, A: Allocator + Clone> LocalCow<'_, T, A> {
    /// Converts this value to arena-owned storage.
    ///
    /// An owned value is returned unchanged, even if it originated in a
    /// different arena.
    #[must_use]
    pub fn into_owned(self, arena: &LocalArena<A>) -> LocalBox<T, A> {
        match self {
            Self::Borrowed(value) => arena.alloc_box(value.clone()),
            Self::Owned(value) => value,
        }
    }

    /// Converts this value to arena-owned storage.
    ///
    /// An owned value is returned unchanged, even if it originated in a
    /// different arena.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if a borrowed value cannot be copied into
    /// `arena`.
    pub fn try_into_owned(self, arena: &LocalArena<A>) -> Result<LocalBox<T, A>, AllocError> {
        match self {
            Self::Borrowed(value) => arena.try_alloc_box(value.clone()),
            Self::Owned(value) => Ok(value),
        }
    }

    /// Returns mutable access, copying a borrowed value into `arena` first.
    pub fn to_mut<'b>(&'b mut self, arena: &LocalArena<A>) -> &'b mut T {
        match self {
            Self::Borrowed(value) => {
                let owned = arena.alloc_box((*value).clone());
                *self = Self::Owned(owned);
                self.to_mut(arena)
            }
            Self::Owned(value) => value,
        }
    }

    /// Returns mutable access, copying a borrowed value into `arena` first.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if a borrowed value cannot be copied into
    /// `arena`.
    pub fn try_to_mut<'b>(&'b mut self, arena: &LocalArena<A>) -> Result<&'b mut T, AllocError> {
        match self {
            Self::Borrowed(value) => {
                let owned = arena.try_alloc_box((*value).clone())?;
                *self = Self::Owned(owned);
                self.try_to_mut(arena)
            }
            Self::Owned(value) => Ok(value),
        }
    }

    /// Clones this value, preserving a borrow and copying owned data in `arena`.
    #[must_use]
    pub fn clone_in(&self, arena: &LocalArena<A>) -> Self {
        match self {
            Self::Borrowed(value) => Self::Borrowed(value),
            Self::Owned(value) => Self::Owned(arena.alloc_box((**value).clone())),
        }
    }

    /// Tries to clone this value without changing a borrow.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if an owned value cannot be copied into `arena`.
    pub fn try_clone_in(&self, arena: &LocalArena<A>) -> Result<Self, AllocError> {
        match self {
            Self::Borrowed(value) => Ok(Self::Borrowed(value)),
            Self::Owned(value) => arena.try_alloc_box((**value).clone()).map(Self::Owned),
        }
    }
}

impl<A: Allocator + Clone> LocalCow<'_, str, A> {
    /// Converts this string to arena-owned storage.
    ///
    /// An owned string is returned unchanged, even if it originated in a
    /// different arena.
    #[must_use]
    pub fn into_owned(self, arena: &LocalArena<A>) -> LocalBox<str, A> {
        match self {
            Self::Borrowed(value) => arena.alloc_str_box(value),
            Self::Owned(value) => value,
        }
    }

    /// Converts this string to arena-owned storage.
    ///
    /// An owned string is returned unchanged, even if it originated in a
    /// different arena.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if a borrowed string cannot be copied into
    /// `arena`.
    pub fn try_into_owned(self, arena: &LocalArena<A>) -> Result<LocalBox<str, A>, AllocError> {
        match self {
            Self::Borrowed(value) => arena.try_alloc_str_box(value),
            Self::Owned(value) => Ok(value),
        }
    }

    /// Returns mutable access, copying a borrowed string into `arena` first.
    pub fn to_mut<'b>(&'b mut self, arena: &LocalArena<A>) -> &'b mut str {
        match self {
            Self::Borrowed(value) => {
                let owned = arena.alloc_str_box(*value);
                *self = Self::Owned(owned);
                self.to_mut(arena)
            }
            Self::Owned(value) => value,
        }
    }

    /// Returns mutable access, copying a borrowed string into `arena` first.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if a borrowed string cannot be copied into
    /// `arena`.
    pub fn try_to_mut<'b>(&'b mut self, arena: &LocalArena<A>) -> Result<&'b mut str, AllocError> {
        match self {
            Self::Borrowed(value) => {
                let owned = arena.try_alloc_str_box(*value)?;
                *self = Self::Owned(owned);
                self.try_to_mut(arena)
            }
            Self::Owned(value) => Ok(value),
        }
    }

    /// Clones this string, preserving a borrow and copying owned data in `arena`.
    #[must_use]
    pub fn clone_in(&self, arena: &LocalArena<A>) -> Self {
        match self {
            Self::Borrowed(value) => Self::Borrowed(value),
            Self::Owned(value) => Self::Owned(arena.alloc_str_box(value)),
        }
    }

    /// Tries to clone this string without changing a borrow.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if an owned string cannot be copied into `arena`.
    pub fn try_clone_in(&self, arena: &LocalArena<A>) -> Result<Self, AllocError> {
        match self {
            Self::Borrowed(value) => Ok(Self::Borrowed(value)),
            Self::Owned(value) => arena.try_alloc_str_box(value).map(Self::Owned),
        }
    }
}

impl<T: Clone, A: Allocator + Clone> LocalCow<'_, [T], A> {
    /// Converts this slice to arena-owned storage.
    ///
    /// An owned slice is returned unchanged, even if it originated in a
    /// different arena.
    #[must_use]
    pub fn into_owned(self, arena: &LocalArena<A>) -> LocalBox<[T], A> {
        match self {
            Self::Borrowed(value) => arena.alloc_slice_clone_box(value),
            Self::Owned(value) => value,
        }
    }

    /// Converts this slice to arena-owned storage.
    ///
    /// An owned slice is returned unchanged, even if it originated in a
    /// different arena.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if a borrowed slice cannot be copied into
    /// `arena`.
    pub fn try_into_owned(self, arena: &LocalArena<A>) -> Result<LocalBox<[T], A>, AllocError> {
        match self {
            Self::Borrowed(value) => arena.try_alloc_slice_clone_box(value),
            Self::Owned(value) => Ok(value),
        }
    }

    /// Returns mutable access, copying a borrowed slice into `arena` first.
    pub fn to_mut<'b>(&'b mut self, arena: &LocalArena<A>) -> &'b mut [T] {
        match self {
            Self::Borrowed(value) => {
                let owned = arena.alloc_slice_clone_box(*value);
                *self = Self::Owned(owned);
                self.to_mut(arena)
            }
            Self::Owned(value) => value,
        }
    }

    /// Returns mutable access, copying a borrowed slice into `arena` first.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if a borrowed slice cannot be copied into
    /// `arena`.
    pub fn try_to_mut<'b>(&'b mut self, arena: &LocalArena<A>) -> Result<&'b mut [T], AllocError> {
        match self {
            Self::Borrowed(value) => {
                let owned = arena.try_alloc_slice_clone_box(*value)?;
                *self = Self::Owned(owned);
                self.try_to_mut(arena)
            }
            Self::Owned(value) => Ok(value),
        }
    }

    /// Clones this slice, preserving a borrow and copying owned data in `arena`.
    #[must_use]
    pub fn clone_in(&self, arena: &LocalArena<A>) -> Self {
        match self {
            Self::Borrowed(value) => Self::Borrowed(value),
            Self::Owned(value) => Self::Owned(arena.alloc_slice_clone_box(value)),
        }
    }

    /// Tries to clone this slice without changing a borrow.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if an owned slice cannot be copied into `arena`.
    pub fn try_clone_in(&self, arena: &LocalArena<A>) -> Result<Self, AllocError> {
        match self {
            Self::Borrowed(value) => Ok(Self::Borrowed(value)),
            Self::Owned(value) => arena.try_alloc_slice_clone_box(value).map(Self::Owned),
        }
    }
}

impl<'a, T: ?Sized + SmartPointerPointee, A: Allocator + Clone> From<&'a T> for LocalCow<'a, T, A> {
    fn from(value: &'a T) -> Self {
        Self::Borrowed(value)
    }
}

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone> From<LocalBox<T, A>> for LocalCow<'_, T, A> {
    fn from(value: LocalBox<T, A>) -> Self {
        Self::Owned(value)
    }
}

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone> Deref for LocalCow<'_, T, A> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(value) => value,
            Self::Owned(value) => value,
        }
    }
}

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone> AsRef<T> for LocalCow<'_, T, A> {
    fn as_ref(&self) -> &T {
        self
    }
}

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone> Borrow<T> for LocalCow<'_, T, A> {
    fn borrow(&self) -> &T {
        self
    }
}

impl<T: ?Sized + SmartPointerPointee + Debug, A: Allocator + Clone> Debug for LocalCow<'_, T, A> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Debug::fmt(&**self, f)
    }
}

impl<T: ?Sized + SmartPointerPointee + Display, A: Allocator + Clone> Display for LocalCow<'_, T, A> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&**self, f)
    }
}

impl<T: ?Sized + SmartPointerPointee + PartialEq, A: Allocator + Clone> PartialEq for LocalCow<'_, T, A> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<T: ?Sized + SmartPointerPointee + Eq, A: Allocator + Clone> Eq for LocalCow<'_, T, A> {}

impl<T: ?Sized + SmartPointerPointee + PartialOrd, A: Allocator + Clone> PartialOrd for LocalCow<'_, T, A> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        (**self).partial_cmp(&**other)
    }
}

impl<T: ?Sized + SmartPointerPointee + Ord, A: Allocator + Clone> Ord for LocalCow<'_, T, A> {
    fn cmp(&self, other: &Self) -> Ordering {
        (**self).cmp(&**other)
    }
}

impl<T: ?Sized + SmartPointerPointee + Hash, A: Allocator + Clone> Hash for LocalCow<'_, T, A> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (**self).hash(state);
    }
}

#[cfg(any(test, feature = "serde"))]
impl<T: ?Sized + SmartPointerPointee + Serialize, A: Allocator + Clone> Serialize for LocalCow<'_, T, A> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (**self).serialize(serializer)
    }
}
