// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Policies for configuring a runtime before startup.
//!
//! Configure monitoring on [`RuntimeBuilder`](crate::runtime::RuntimeBuilder) with
//! [`MonitorPolicy`].

mod monitor_policy;

#[doc(inline)]
pub use monitor_policy::MonitorPolicy;
