// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A token that stops a run from another thread.
///
/// Clones of a token share one state. When you call [`cancel`](Self::cancel)
/// on any clone, each run that uses the token stops its process tree and
/// returns an [`ErrorKind::Cancelled`](crate::ErrorKind::Cancelled) error.
///
/// # Examples
///
/// ```
/// use offspring::CancelToken;
///
/// let token = CancelToken::new();
/// let other = token.clone();
/// other.cancel();
/// assert!(token.is_cancelled());
/// ```
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// Creates a token that is not cancelled.
    #[must_use]
    // #[gamma::skip(fn_value.default, tag = "equivalent", reason = "The body already returns the default value.")]
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels the token. Each run that uses it stops.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Returns `true` if the token is cancelled.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}
