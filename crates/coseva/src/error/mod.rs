// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Unified error types for `coseva`.
//!
//! Every fallible operation reports [`Error`], with an [`ErrorKind`] and a
//! [`Location`] carrying its byte offset, line, record, and field.

mod error_kind;
mod error_type;
mod location;

#[doc(inline)]
pub use error_kind::ErrorKind;
#[doc(inline)]
pub use error_type::{Error, Result};
#[doc(inline)]
pub use location::Location;
