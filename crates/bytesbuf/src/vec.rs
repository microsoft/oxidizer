// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(not(any(test, feature = "std")))]
use std_alloc::boxed::Box;
#[cfg(not(any(test, feature = "std")))]
use std_alloc::string::String;
#[cfg(not(any(test, feature = "std")))]
use std_alloc::vec::Vec;

use crate::BytesView;

impl From<Vec<u8>> for BytesView {
    /// Converts a [`Vec<u8>`] into a [`BytesView`] without copying payload bytes.
    fn from(value: Vec<u8>) -> Self {
        Self::from_owner(value)
    }
}

impl From<Box<[u8]>> for BytesView {
    /// Converts a boxed byte slice into a [`BytesView`] without copying payload bytes.
    fn from(value: Box<[u8]>) -> Self {
        Self::from_owner(value)
    }
}

impl From<String> for BytesView {
    /// Converts a [`String`] into a [`BytesView`] without copying payload bytes.
    fn from(value: String) -> Self {
        Self::from_owner(value.into_bytes())
    }
}

impl From<&'static [u8]> for BytesView {
    /// Creates a zero-allocation [`BytesView`] over a `'static` byte slice.
    fn from(value: &'static [u8]) -> Self {
        Self::from_static(value)
    }
}
