// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// `format!`-style macro that writes into a fresh arena-backed
/// UTF-16 string builder.
///
/// An [`Arena`](crate::Arena) produces an
/// [`Utf16String`](crate::strings::Utf16String); a
/// [`LocalArena`](crate::LocalArena) produces a
/// [`LocalUtf16String`](crate::strings::LocalUtf16String). Freeze the result
/// with [`Utf16String::into_boxed_utf16_str`](crate::strings::Utf16String::into_boxed_utf16_str)
/// or [`LocalUtf16String::into_boxed_utf16_str`](crate::strings::LocalUtf16String::into_boxed_utf16_str).
///
/// # Panics
///
/// Panics on allocation failure or if a formatter returns `Err`.
///
/// # Example
///
/// ```
/// # #[cfg(feature = "utf16")] {
/// use widestring::utf16str;
/// let arena = multitude::Arena::new();
/// let name = "Alice";
/// let s = multitude::strings::format_utf16!(in &arena, "Hello, {name}!");
/// assert_eq!(s.as_utf16_str(), utf16str!("Hello, Alice!"));
/// # }
/// ```
#[doc(hidden)]
#[macro_export]
#[cfg(any(test, feature = "utf16"))]
macro_rules! __multitude_format_utf16 {
    (in $arena:expr, $($arg:tt)*) => {{
        let mut __multitude_buf = $crate::__private::MacroArena::alloc_utf16_string($arena);
        ::core::fmt::Write::write_fmt(
            &mut __multitude_buf,
            ::core::format_args!($($arg)*),
        )
        .expect("arena-backed formatting failed because buffer growth or a formatter returned an error");
        __multitude_buf
    }};
}

#[cfg(test)]
mod tests {
    use core::ops::Deref;

    use crate::Arena;

    /// Verifies macro dispatch through a wrapper without making wrapper
    /// allocation methods part of the macro contract.
    struct ArenaWrapper<'a>(&'a Arena);

    impl Deref for ArenaWrapper<'_> {
        type Target = Arena;

        fn deref(&self) -> &Self::Target {
            self.0
        }
    }

    #[test]
    fn formats_directly_and_through_deref() {
        let arena = Arena::new();
        let direct = crate::strings::format_utf16!(in &arena, "direct {}", 7);
        assert_eq!(direct.to_string(), "direct 7");

        let wrapped = ArenaWrapper(&arena);
        let indirect = crate::strings::format_utf16!(in &wrapped, "wrapped {}", 9);
        assert_eq!(indirect.to_string(), "wrapped 9");
    }
}
