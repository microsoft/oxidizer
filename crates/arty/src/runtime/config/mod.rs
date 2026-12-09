// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Internal configuration used to start the runtime.

mod runtime_config;
mod runtime_name;

pub(crate) use runtime_config::{PoolChoice, RuntimeConfig};
pub(crate) use runtime_name::RuntimeName;
