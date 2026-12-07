// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::{Arc, OnceLock};

use vicinal::worker_policy::{BindContext, BindError, BoundPolicy, WorkerGroup, WorkerGroupId, WorkerGroups, WorkerPolicy};

/// Registers one `vicinal` worker group with zero initial workers and routes every task to it.
#[derive(Debug)]
pub(super) struct StaticGroupPolicy {
    name: String,
    group: Arc<OnceLock<WorkerGroup>>,
}

impl StaticGroupPolicy {
    pub(super) const fn new(name: String, group: Arc<OnceLock<WorkerGroup>>) -> Self {
        Self { name, group }
    }
}

impl WorkerPolicy for StaticGroupPolicy {
    fn bind(self, context: BindContext<'_>) -> Result<impl BoundPolicy, BindError> {
        let group = context.groups().add(self.name);
        let id = group.id();
        _ = self.group.set(group);
        Ok(StaticGroup(id))
    }
}

#[derive(Debug)]
struct StaticGroup(WorkerGroupId);

impl BoundPolicy for StaticGroup {
    fn select_group(&self, _groups: &WorkerGroups) -> WorkerGroupId {
        self.0
    }
}
