// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::ops::{BitOr, BitOrAssign};

/// Explicit recovery switches for non-strict CSV inputs.
///
/// For a worked example, see [`crate::config::FormatOptions`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Recovery {
    flags: u8,
}

impl Recovery {
    /// Enable quoted fields.
    pub const QUOTING: Self = Self { flags: 1 << 0 };
    /// Permit quote bytes inside unquoted fields.
    pub const UNQUOTED_QUOTES: Self = Self { flags: 1 << 1 };
    /// Permit a backslash to escape any following byte in quoted fields.
    pub const ANY_BACKSLASH_ESCAPE: Self = Self { flags: 1 << 2 };
    /// Permit ASCII whitespace after a closing quote.
    pub const TRAILING_WHITESPACE_AFTER_QUOTE: Self = Self { flags: 1 << 3 };

    /// A broadly compatible, deterministic policy.
    pub const PERMISSIVE: Self = Self { flags: 0b1111 };

    /// No recovery switches, so quoting is disabled entirely.
    pub const NONE: Self = Self { flags: 0 };

    #[cfg(any(any(test, feature = "index"), any(test, feature = "serde")))]
    const ALL_FLAGS: u8 = Self::PERMISSIVE.flags;

    /// Combine this policy with the supplied recovery switches.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self {
            flags: self.flags | other.flags,
        }
    }

    /// Remove the supplied recovery switches.
    #[must_use]
    pub const fn without(self, other: Self) -> Self {
        Self {
            flags: self.flags & !other.flags,
        }
    }

    pub(crate) const fn quoting_enabled(self) -> bool {
        self.contains(Self::QUOTING)
    }

    pub(crate) const fn permits_unquoted_quotes(self) -> bool {
        self.contains(Self::UNQUOTED_QUOTES)
    }

    pub(crate) const fn permits_any_backslash_escape(self) -> bool {
        self.contains(Self::ANY_BACKSLASH_ESCAPE)
    }

    pub(crate) const fn permits_trailing_whitespace(self) -> bool {
        self.contains(Self::TRAILING_WHITESPACE_AFTER_QUOTE)
    }

    /// Whether all supplied switches are enabled.
    #[must_use]
    pub const fn contains(self, flags: Self) -> bool {
        self.flags & flags.flags == flags.flags
    }

    #[cfg(any(any(test, feature = "index"), any(test, feature = "serde")))]
    pub(crate) const fn bits(self) -> u8 {
        self.flags
    }

    #[cfg(any(any(test, feature = "index"), any(test, feature = "serde")))]
    pub(crate) const fn from_bits(flags: u8) -> Option<Self> {
        if flags & !Self::ALL_FLAGS == 0 {
            Some(Self { flags })
        } else {
            None
        }
    }
}

impl BitOr for Recovery {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}

impl BitOrAssign for Recovery {
    fn bitor_assign(&mut self, rhs: Self) {
        *self = self.union(rhs);
    }
}

impl Default for Recovery {
    fn default() -> Self {
        Self::PERMISSIVE
    }
}
