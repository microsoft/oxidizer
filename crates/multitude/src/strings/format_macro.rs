// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// `format!`-style macro that writes into a fresh arena-backed
/// string builder.
///
/// An [`Arena`](crate::Arena) produces a [`String`](crate::strings::String);
/// a [`LocalArena`](crate::LocalArena) produces a
/// [`LocalString`](crate::strings::LocalString). Freeze the result with
/// [`String::into_boxed_str`](crate::strings::String::into_boxed_str) or
/// [`LocalString::into_boxed_str`](crate::strings::LocalString::into_boxed_str).
/// These methods return [`Box<str>`](crate::Box) and
/// [`LocalBox<str, A>`](crate::LocalBox), respectively.
///
/// # Panics
///
/// Panics on allocation failure or if a formatter returns `Err`.
///
/// # Example
///
/// ```
/// let arena = multitude::Arena::new();
/// let name = "Alice";
/// let s = multitude::strings::format!(in &arena, "Hello, {name}!");
/// assert_eq!(&*s, "Hello, Alice!");
/// ```
#[doc(hidden)]
#[macro_export]
macro_rules! __multitude_format {
    (in $arena:expr, $($arg:tt)*) => {{
        let mut __multitude_buf = $crate::__private::MacroArena::alloc_string($arena);
        ::core::fmt::Write::write_fmt(
            &mut __multitude_buf,
            ::core::format_args!($($arg)*),
        )
        .expect("arena-backed formatting failed because buffer growth or a formatter returned an error");
        __multitude_buf
    }};
}

use core::fmt;

use allocator_api2::alloc::Allocator;

use crate::strings::String;

impl<A: Allocator + Clone> fmt::Write for String<'_, A> {
    #[expect(
        clippy::map_err_ignore,
        reason = "fmt::Error carries no payload; the original AllocError has no useful information to preserve"
    )]
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.try_push_str(s).map_err(|_| fmt::Error)
    }

    #[expect(
        clippy::map_err_ignore,
        reason = "fmt::Error carries no payload; the original AllocError has no useful information to preserve"
    )]
    fn write_char(&mut self, c: char) -> fmt::Result {
        self.try_push(c).map_err(|_| fmt::Error)
    }
}
