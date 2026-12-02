// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::{AllocationSnapshot, CapturedSnapshot, PrimitiveSnapshot, ThreadSnapshot};

impl CapturedSnapshot {
    fn index(&self) -> &super::super::filter_index::FilterIndex {
        self.filter_index
            .as_deref()
            .expect("prepared captures own replay input; standalone fixtures must initialize the analyses they use")
    }

    pub(in super::super) fn allocations(&self) -> Option<&AllocationSnapshot> {
        self.test
            .allocations
            .get_or_init(|| self.index().allocations(self.test.selection.as_ref()))
            .as_ref()
    }

    pub(in super::super) fn primitives(&self) -> &PrimitiveSnapshot {
        self.test
            .primitives
            .get_or_init(|| self.index().primitives(self.test.selection.as_ref()))
    }

    pub(in super::super) fn threads(&self) -> &ThreadSnapshot {
        self.test.threads.get_or_init(|| self.index().threads(self.test.selection.as_ref()))
    }
}
