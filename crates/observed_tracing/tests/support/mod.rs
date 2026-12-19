// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::mpsc::{self, Sender};

use observed::FlushError;
use observed::metadata::EventDescription;
use observed::processing::{EventProcessor, EventView};
use performables::arc::Arc;

/// Returns SDK ownership to the test instead of dropping it under tracing locks.
struct ScopedSdkProcessor {
    processor: Option<Arc<dyn EventProcessor>>,
    release: Sender<Arc<dyn EventProcessor>>,
}

impl EventProcessor for ScopedSdkProcessor {
    fn is_interested(&self, description: &EventDescription) -> bool {
        self.processor.as_ref().unwrap().is_interested(description)
    }

    fn process(&self, event: &EventView<'_>) {
        self.processor.as_ref().unwrap().process(event);
    }

    fn flush(&self) -> Result<(), FlushError> {
        self.processor.as_ref().unwrap().flush()
    }
}

impl Drop for ScopedSdkProcessor {
    fn drop(&mut self) {
        // The receiving scope remains alive through every wrapper's destruction.
        // Sending is nonblocking, so a registry rebuild never waits for the test.
        self.release.send(self.processor.take().unwrap()).unwrap();
    }
}

/// Runs SDK destructors on the test thread after all scoped owners release them.
pub(crate) fn with_sdk_processors(processors: Vec<Arc<dyn EventProcessor>>, test: impl FnOnce(Vec<Arc<dyn EventProcessor>>)) {
    let expected = processors.len();
    let (release, released) = mpsc::channel();
    let processors = processors
        .into_iter()
        .map(|processor| {
            Arc::new(ScopedSdkProcessor {
                processor: Some(processor),
                release: release.clone(),
            })
            .coerce::<dyn EventProcessor>(|processor| processor)
        })
        .collect();
    drop(release);

    // Unwind the callback's sinks and subscribers before receiving, even when an
    // assertion fails. A tracing registry temporary may release its owner later.
    // No receiver disappears early, and no SDK destructor runs on that registry.
    let outcome = catch_unwind(AssertUnwindSafe(|| test(processors)));
    let released = released.into_iter().map(drop).count();
    assert_eq!(released, expected);
    if let Err(panic) = outcome {
        resume_unwind(panic);
    }
}
