// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared resources for the crate's unit tests.

use std::sync::LazyLock;

use bytesbuf::mem::GlobalPool;
use compressors::Resources;

/// Supplies the one general-purpose resource set used by the unit-test binary.
pub(crate) static RESOURCES: LazyLock<Resources> = LazyLock::new(|| Resources::builder(GlobalPool::new().into()).build());
