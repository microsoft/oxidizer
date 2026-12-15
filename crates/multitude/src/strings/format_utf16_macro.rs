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
