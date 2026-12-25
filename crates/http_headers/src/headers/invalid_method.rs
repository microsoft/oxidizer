// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error;
use std::fmt;

/// A method was empty or contained a byte outside the HTTP token grammar.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct InvalidMethod {
    _private: (),
}

impl InvalidMethod {
    pub(crate) const fn new() -> Self {
        Self { _private: () }
    }
}

impl fmt::Display for InvalidMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid HTTP method")
    }
}

impl Error for InvalidMethod {}
