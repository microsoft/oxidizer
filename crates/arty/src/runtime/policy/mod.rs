// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Policies for configuring a runtime before it starts.
//!
//! [`MonitorPolicy`] enables or disables monitoring. Pass it to
//! [`RuntimeBuilder::monitor`](crate::runtime::RuntimeBuilder::monitor). Threads come from a
//! [`Pool`](crate::runtime::threads::Pool) instead of a policy.

mod monitor_policy;

#[doc(inline)]
pub use monitor_policy::MonitorPolicy;
