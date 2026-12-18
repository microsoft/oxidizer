// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Bytes following the lead byte of a separator.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(crate) struct Tail {
    bytes: [u8; Self::MAX],
    len: u8,
}

impl Tail {
    /// The longest tail. The longest separator is `MAX + 1` bytes.
    pub(crate) const MAX: usize = 3;

    /// The tail of a single-byte separator.
    pub(crate) const EMPTY: Self = Self {
        bytes: [0; Self::MAX],
        len: 0,
    };

    /// Marks a separator that is empty or longer than [`Self::MAX`] + 1.
    ///
    /// Sequence builders are `const fn` and cannot return an error, so
    /// `Dialect::invalidity` reports this sentinel with other malformed
    /// dialect configuration.
    #[cfg(any(test, feature = "multibyte"))]
    const UNUSABLE: u8 = u8::MAX;

    /// Builds the tail of `bytes`. The scanner searches for the first byte.
    #[cfg(any(test, feature = "multibyte"))]
    pub(crate) const fn of(bytes: &[u8]) -> Self {
        let mut tail = Self::EMPTY;
        if bytes.is_empty() || bytes.len() > Self::MAX + 1 {
            tail.len = Self::UNUSABLE;
            return tail;
        }
        let mut at = 1;
        while at < bytes.len() {
            tail.bytes[at - 1] = bytes[at];
            at += 1;
        }
        // These are the only valid lengths; spelling them out avoids a
        // truncating cast the compiler cannot prove safe.
        tail.len = match bytes.len() {
            1 => 0,
            2 => 1,
            3 => 2,
            _ => 3,
        };
        tail
    }

    /// Rebuilds a tail from its stored representation.
    #[cfg(any(test, feature = "index"))]
    pub(crate) const fn from_parts(len: u8, bytes: [u8; Self::MAX]) -> Self {
        Self { bytes, len }
    }

    /// Returns the stored representation.
    #[cfg(any(test, feature = "index"))]
    pub(crate) const fn parts(self) -> (u8, [u8; Self::MAX]) {
        (self.len, self.bytes)
    }

    /// Whether this belongs to a single-byte separator.
    pub(crate) const fn is_empty(self) -> bool {
        self.len == 0
    }

    /// Whether the stored length is invalid.
    pub(crate) const fn unusable(self) -> bool {
        self.len as usize > Self::MAX
    }

    /// Returns the separator width, which includes its lead byte.
    pub(crate) const fn width(self) -> usize {
        self.len as usize + 1
    }

    /// Returns the tail bytes in order.
    pub(crate) const fn as_slice(&self) -> &[u8] {
        let len = if self.unusable() { 0 } else { self.len as usize };
        self.bytes.split_at(len).0
    }

    /// Whether `after_lead` begins with this tail.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "hot separator confirmation for 0..=3 byte tails must avoid memcmp calls"
    )]
    pub(crate) fn confirms(self, after_lead: &[u8]) -> bool {
        match self.len {
            1 => after_lead.first() == Some(&self.bytes[0]),
            2 => after_lead.len() >= 2 && after_lead[0] == self.bytes[0] && after_lead[1] == self.bytes[1],
            3 => {
                after_lead.len() >= 3 && after_lead[0] == self.bytes[0] && after_lead[1] == self.bytes[1] && after_lead[2] == self.bytes[2]
            }
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(any(any(test, feature = "multibyte"), any(test, feature = "index")))]
    use super::*;

    #[test]
    #[cfg(any(test, feature = "multibyte"))]
    fn tail_methods_multibyte() {
        let t1 = Tail::of(b"a");
        assert_eq!(t1.len, 0);
        assert!(t1.is_empty());
        assert_eq!(t1.width(), 1);
        assert_eq!(t1.as_slice(), b"");
        assert!(t1.confirms(b"abc"));

        let t2 = Tail::of(b"ab");
        assert_eq!(t2.len, 1);
        assert_eq!(t2.width(), 2);
        assert_eq!(t2.as_slice(), b"b");
        assert!(t2.confirms(b"b_more"));
        assert!(!t2.confirms(b"c"));
        assert!(!t2.confirms(b""));

        let t3 = Tail::of(b"abc");
        assert_eq!(t3.len, 2);
        assert_eq!(t3.width(), 3);
        assert_eq!(t3.as_slice(), b"bc");

        let t4 = Tail::of(b"abcd");
        assert_eq!(t4.len, 3);
        assert_eq!(t4.width(), 4);
        assert_eq!(t4.as_slice(), b"bcd");

        let t_too_long = Tail::of(b"abcde");
        assert!(t_too_long.unusable());

        let t_invalid = Tail::of(b"");
        assert!(t_invalid.unusable());
        assert_eq!(t_invalid.as_slice(), b"");
    }

    #[test]
    #[cfg(any(test, feature = "multibyte"))]
    fn confirmation_checks_every_tail_byte_and_accepts_an_exact_fit() {
        for separator in [b"ab".as_slice(), b"abc", b"abcd"] {
            let tail = Tail::of(separator);
            let expected = &separator[1..];
            assert!(tail.confirms(expected));
            for len in 0..expected.len() {
                assert!(!tail.confirms(&expected[..len]));
            }
            for index in 0..expected.len() {
                let mut mismatch = expected.to_vec();
                mismatch[index] = b'x';
                assert!(!tail.confirms(&mismatch));
            }
        }
    }

    #[test]
    #[cfg(any(test, feature = "index"))]
    fn tail_methods_index() {
        let t = Tail::from_parts(2, [1, 2, 0]);
        assert_eq!(t.parts(), (2, [1, 2, 0]));
    }
}
