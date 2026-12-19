// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::fmt;

use super::{Encoder, Error};

/// Runtime contract implemented by `ToQuery` derive output.
#[doc(hidden)]
pub trait EncodeFields {
    /// Returns `true` when this schema recognizes `name` as a direct or
    /// flattened canonical name or alias.
    fn claims_field(&self, name: &str) -> bool;

    /// Visits every canonical parameter name that this schema can emit.
    ///
    /// # Errors
    ///
    /// Propagates the first error returned by `visitor`.
    fn visit_canonical_names<F>(&self, visitor: &mut F) -> Result<(), Error>
    where
        F: FnMut(&'static str) -> Result<(), Error>;

    /// Rejects schemas whose canonical output would be rejected as ambiguous
    /// when decoded by the matching schema.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::AmbiguousParameter`](super::ErrorKind::AmbiguousParameter)
    /// when a canonical name collides with another direct or flattened claim.
    fn check_ambiguity(&self) -> Result<(), Error>;

    /// Writes the fields of this schema to an encoder.
    fn encode_fields<W: fmt::Write>(&self, encoder: &mut Encoder<'_, W>) -> Result<(), Error>;
}
