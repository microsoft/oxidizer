// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(clippy::inline_always, reason = "hot bump-allocator helpers must inline into their callers")]
#![allow(clippy::doc_markdown, reason = "rustdoc contains established external crate names and type syntax")]
#![allow(
    clippy::empty_line_after_doc_comments,
    reason = "cfg attributes keep feature-gated rustdoc attached to each item"
)]
#![allow(
    clippy::empty_line_after_outer_attr,
    reason = "feature-gated rustdoc attributes intentionally precede item attributes"
)]
#![allow(
    clippy::must_use_candidate,
    reason = "internal reservation helpers are consumed through explicit ownership APIs"
)]
#![allow(
    clippy::type_complexity,
    reason = "reservation tuple shapes expose chunk provenance during ownership transfer"
)]
#![allow(
    clippy::undocumented_unsafe_blocks,
    reason = "allocation helpers retain safety proofs beside each unsafe operation"
)]
#![allow(clippy::unused_self, reason = "methods share the arena API boundary with the multithreaded family")]

//! Single-threaded counterpart to [`arena`](crate::arena).
//!
//! Keep both arena families aligned with the parity checklist in
//! `docs/IMPLEMENTATION.md`.

mod core;
pub(crate) use core::ExpectAlloc;
pub use core::LocalArena;

#[cfg(test)]
use crate::internal::constants::SizeClass;

mod alloc_growable;
#[cfg(any(test, feature = "hashbrown"))]
mod alloc_hashbrown;
pub(crate) mod alloc_prefixed;
mod alloc_slice_arc;
mod alloc_slice_box;
mod alloc_slice_ref;
mod alloc_str;
mod alloc_uninit;
#[cfg(any(test, feature = "dst"))]
mod alloc_unsized;
#[cfg(any(test, feature = "utf16"))]
mod alloc_utf16;
pub(crate) mod alloc_value;
mod reserve;

#[cfg(test)]
mod align_guard_tests;
#[cfg(test)]
mod state_tests;
