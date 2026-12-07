// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Mutex;

use crate::runtime::ThreadPool;
use crate::runtime::config::RuntimeName;
use crate::runtime::hook::HookRegistration;
use crate::runtime::policy::MonitorPolicy;
use crate::runtime::threads::Pool;

/// Settings validated during runtime construction.
#[derive(derive_more::Debug)]
pub(crate) struct RuntimeConfig {
    pub(crate) name: RuntimeName,
    #[debug(ignore)]
    pub(crate) pool: Box<dyn Pool>,
    pub(crate) monitor_policy: MonitorPolicy,
    pub(crate) hook_registrations: Mutex<Vec<HookRegistration>>,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            name: RuntimeName::default(),
            pool: Box::new(ThreadPool::new()),
            monitor_policy: MonitorPolicy::default(),
            hook_registrations: Mutex::new(Vec::new()),
        }
    }
}
