// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::mpsc;

use vicinal::worker_policy::{BindContext, BindError, BoundPolicy, WorkerGroup, WorkerGroupId, WorkerGroups, WorkerPolicy};

/// Registers one `vicinal` worker group with zero initial workers and routes every task to it.
#[derive(Debug)]
pub(super) struct StaticGroupPolicy {
    group: mpsc::Sender<WorkerGroup>,
}

impl StaticGroupPolicy {
    pub(super) const fn new(group: mpsc::Sender<WorkerGroup>) -> Self {
        Self { group }
    }
}

impl WorkerPolicy for StaticGroupPolicy {
    fn bind(self, context: BindContext<'_>) -> Result<impl BoundPolicy, BindError> {
        let group = context.groups().add(context.pool_name().to_owned());
        let id = group.id();
        _ = self.group.send(group);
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
