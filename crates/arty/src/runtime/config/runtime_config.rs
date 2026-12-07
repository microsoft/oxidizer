// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Mutex;

use crate::runtime::ThreadPool;
use crate::runtime::config::RuntimeName;
use crate::runtime::hook::HookRegistration;
use crate::runtime::policy::MonitorPolicy;
use crate::runtime::threads::Pool;

/// Settings validated during runtime construction.
#[derive(Debug)]
pub(crate) struct RuntimeConfig {
    pub(crate) name: RuntimeName,
    pub(crate) pool: PoolChoice,
    pub(crate) monitor_policy: MonitorPolicy,
    pub(crate) hook_registrations: Mutex<Vec<HookRegistration>>,
}

/// The thread pool that the builder received.
#[derive(derive_more::Debug)]
pub(crate) enum PoolChoice {
    /// A [`ThreadPool`]. The runtime runs its blocking functions on a built-in
    /// pool, integrated with workers, monitoring, and wait detection.
    Default(ThreadPool),
    /// A pool that the application supplied.
    Custom(#[debug(ignore)] Box<dyn Pool>),
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            name: RuntimeName::default(),
            pool: PoolChoice::Default(ThreadPool::new()),
            monitor_policy: MonitorPolicy::default(),
            hook_registrations: Mutex::new(Vec::new()),
        }
    }
}
