// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! What a thread-local destructor can still do while its thread exits.

use std::cell::RefCell;
use std::sync::mpsc;

use data_privacy::simple_redactor::{SimpleRedactor, SimpleRedactorMode};
use data_privacy::{DataClass, RedactionEngine, Sensitive};
use observed::Value;

/// Runs its action when its thread drops it.
struct OnExit(Option<Box<dyn FnOnce()>>);

impl Drop for OnExit {
    fn drop(&mut self) {
        if let Some(action) = self.0.take() {
            action();
        }
    }
}

thread_local! {
    static ON_EXIT: RefCell<Option<OnExit>> = const { RefCell::new(None) };
}

/// Runs `during` on a new thread, and `on_exit` when that thread drops its
/// thread-local state, after the state that `during` creates.
#[expect(clippy::unwrap_used, reason = "a panic on the thread is a test failure")]
fn on_exit_of_new_thread(during: impl FnOnce() + Send + 'static, on_exit: impl FnOnce() + Send + 'static) {
    // A thread joins only after it ran its thread-local destructors.
    std::thread::spawn(move || {
        // Set first, so that the thread drops it last.
        ON_EXIT.with(|slot| *slot.borrow_mut() = Some(OnExit(Some(Box::new(on_exit)))));
        during();
    })
    .join()
    .unwrap();
}

fn redact(text: &str) -> Value {
    let engine = RedactionEngine::builder()
        .set_fallback_redactor(SimpleRedactor::with_mode(SimpleRedactorMode::Passthrough))
        .build();
    Value::from_redacted(&Sensitive::new(text, DataClass::new("test", "unclassified")), &engine)
}

#[test]
fn values_can_be_redacted_while_the_thread_exits() {
    let (sender, receiver) = mpsc::channel();

    on_exit_of_new_thread(
        || drop(redact("during")),
        move || sender.send(redact("on exit").to_string()).unwrap(),
    );

    assert_eq!(receiver.recv().unwrap(), "on exit");
}
