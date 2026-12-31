// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Mutex;

use crate::runtime::ThreadPool;
use crate::runtime::config::RuntimeName;
use crate::runtime::hook::HookRegistration;
use crate::runtime::policy::MonitorPolicy;
use crate::runtime::thread::RuntimePool;

/// Settings validated during runtime construction.
#[derive(Debug)]
pub(crate) struct RuntimeConfig {
    pub(crate) name: RuntimeName,
    pub(crate) pool: RuntimePool,
    pub(crate) monitor_policy: MonitorPolicy,
    pub(crate) hook_registrations: Mutex<Vec<HookRegistration>>,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            name: RuntimeName::default(),
            pool: RuntimePool::Default(ThreadPool::new()),
            monitor_policy: MonitorPolicy::default(),
            hook_registrations: Mutex::new(Vec::new()),
        }
    }
}
