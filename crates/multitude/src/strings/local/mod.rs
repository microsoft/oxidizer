// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(
    clippy::empty_line_after_doc_comments,
    clippy::must_use_candidate,
    clippy::renamed_function_params,
    clippy::return_self_not_must_use,
    reason = "local string builders mirror the established String API"
)]

//! LocalArena-backed UTF-8 and UTF-16 string builders.
//!
//! This local module mirrors [`crate::strings`](crate::strings). Keep both
//! families aligned with the parity checklist in `docs/IMPLEMENTATION.md`.
//!
//! [`LocalString`] stores valid UTF-8 and mirrors the common mutation operations of
//! [`std::string::String`]. Create one through
//! [`LocalArena::alloc_string`](crate::LocalArena::alloc_string),
//! [`LocalArena::alloc_string_with_capacity`](crate::LocalArena::alloc_string_with_capacity),
//! or [`format!`]. The optional
//! `utf16` feature adds [`LocalUtf16String`], [`Utf16Str`], and [`format_utf16!`] for
//! native UTF-16 construction without an intermediate UTF-8 allocation.
//!
//! This local string module mirrors [`crate::strings`](crate::strings). Keep
//! its API and documented behavior in sync with that shared family.
//!
//! Both builders borrow their arena and grow using arena-backed vectors.
//! Operations preserve their encoding invariant; APIs that accept indices
//! require UTF-8 byte boundaries or UTF-16 code-unit boundaries as documented.
//! Invalid boundaries panic, while fallible growth methods return
//! [`crate::AllocError`]. Freezing a builder into an arena smart pointer can
//! reuse its storage without copying.
//!
//! # UTF-8 example
//!
//! ```
//! use core::fmt::Write as _;
//! use multitude::LocalArena;
//!
//! let arena = LocalArena::new();
//! let mut message = multitude::strings::format!(in &arena, "request {}", 41);
//! write!(message, " -> {}", 42)?;
//! assert_eq!(message.as_str(), "request 41 -> 42");
//! # Ok::<(), core::fmt::Error>(())
//! ```
//!
//! # UTF-16 example
//!
//! ```
//! # #[cfg(feature = "utf16")] {
//! use multitude::LocalArena;
//! use widestring::utf16str;
//!
//! let arena = LocalArena::new();
//! let mut message = arena.alloc_utf16_string();
//! message.push_str(utf16str!("hello"));
//! message.push(' ');
//! message.push_str(utf16str!("world"));
//! assert_eq!(message.as_utf16_str(), utf16str!("hello world"));
//! # }
//! ```

mod str_impls;
mod string;
mod string_common;

#[cfg(any(test, feature = "utf16"))]
mod utf16_str_impls;
#[cfg(any(test, feature = "utf16"))]
mod utf16_string;

pub use string::{LocalDrain, LocalString};
#[cfg(any(test, feature = "utf16"))]
#[cfg_attr(docsrs, doc(cfg(feature = "utf16")))]
pub use utf16_string::{LocalUtf16Drain, LocalUtf16String};
