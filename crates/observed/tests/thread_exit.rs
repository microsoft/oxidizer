// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! What a thread-local destructor can still do while its thread exits, and
//! what a thread leaves behind when it exits.

use std::cell::RefCell;
use std::ops::ControlFlow;
use std::pin::Pin;
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll, Waker};

use data_privacy::simple_redactor::{SimpleRedactor, SimpleRedactorMode};
use data_privacy::{DataClass, RedactionEngine, Sensitive};
use observed::enrichment::{EnrichFnExt as _, EnrichFutureExt as _, Enrichment, EnrichmentEntry};
use observed::metadata::EventDescription;
use observed::processing::{EventProcessor, EventView};
use observed::{FlushError, Sink, Value, emit, event};
use tick::SimpleClock;

#[event("thread_exit.ping")]
struct Ping;

struct Layer(&'static str);

impl Enrichment for Layer {
    fn into_entries(self) -> Vec<EnrichmentEntry> {
        vec![EnrichmentEntry::unclassified(self.0, 1_i64)]
    }
}

/// Remembers the enrichment keys of each event that it receives.
#[derive(Default)]
struct Capture(Mutex<Vec<Vec<&'static str>>>);

#[expect(clippy::unwrap_used, reason = "test fixture failures use unwrap for concise backtraces")]
impl Capture {
    fn events(&self) -> Vec<Vec<&'static str>> {
        self.0.lock().unwrap().clone()
    }
}

#[expect(clippy::unwrap_used, reason = "test fixture failures use unwrap for concise backtraces")]
impl EventProcessor for Capture {
    fn is_interested(&self, _description: &EventDescription) -> bool {
        true
    }

    fn process(&self, event: &EventView<'_>) {
        let mut keys = Vec::new();
        let _ = event.visit_enrichments(&mut |descriptor, _value| {
            keys.push(descriptor.field_name());
            ControlFlow::Continue(())
        });
        self.0.lock().unwrap().push(keys);
    }

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}

fn sink() -> (Sink, Arc<Capture>) {
    let capture = Arc::new(Capture::default());
    let sink = Sink::builder("thread_exit")
        .clock(SimpleClock::new_frozen())
        .processors(vec![Arc::clone(&capture) as Arc<dyn EventProcessor>])
        .build();
    (sink, capture)
}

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

/// Runs `body` on a new thread, and the action that `body` returns when that
/// thread drops its thread-local state, after the state that `body` creates.
#[expect(clippy::unwrap_used, reason = "a panic on the thread is a test failure")]
fn on_new_thread(body: impl FnOnce() -> Box<dyn FnOnce()> + Send + 'static) {
    // A thread joins only after it ran its thread-local destructors.
    std::thread::spawn(move || {
        // Touched first, so that the thread drops it last.
        ON_EXIT.with(|_| ());
        let on_exit = body();
        ON_EXIT.with(|slot| *slot.borrow_mut() = Some(OnExit(Some(on_exit))));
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

    on_new_thread(move || {
        drop(redact("during"));
        Box::new(move || sender.send(redact("on exit").to_string()).unwrap())
    });

    assert_eq!(receiver.recv().unwrap(), "on exit");
}

#[test]
fn enrichment_scopes_can_be_entered_while_the_thread_exits() {
    let (sink, capture) = sink();

    on_new_thread(move || {
        (|| emit!(sink, Ping)).enrich(&sink, Layer("during"))();
        Box::new(move || (|| emit!(sink, Ping)).enrich(&sink, Layer("on_exit"))())
    });

    // The thread can drop its enrichment state before the scope on exit, so
    // only the first event has a known enrichment.
    let events = capture.events();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0], ["during"]);
}

#[test]
fn transfer_guards_can_be_dropped_while_the_thread_exits() {
    let (sink, capture) = sink();
    let transfer = (|| sink.transfer_context()).enrich(&sink, Layer("captured"))();

    on_new_thread(move || {
        let guard = transfer.apply_current_thread();
        emit!(sink, Ping);
        Box::new(move || drop(guard))
    });

    assert_eq!(capture.events(), [["captured"]]);
}

#[test]
fn an_attached_future_keeps_its_enrichment_after_a_poll_while_the_thread_exits() {
    let (sink, capture) = sink();
    let transfer = (|| sink.transfer_context()).enrich(&sink, Layer("captured"))();
    let mut polls = 0;
    // Pending on the first two polls, then emits.
    let future: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(
        std::future::poll_fn(move |_| {
            polls += 1;
            if polls < 3 {
                return Poll::Pending;
            }
            emit!(sink, Ping);
            Poll::Ready(())
        })
        .attach(transfer),
    );
    let (sender, receiver) = mpsc::channel();

    on_new_thread(move || {
        let mut future = future;
        // The first poll gives the thread its enrichment state, so the thread
        // can drop that state before the second poll.
        assert!(poll_once(&mut future).is_pending());
        Box::new(move || {
            assert!(poll_once(&mut future).is_pending());
            sender.send(future).unwrap();
        })
    });

    // The future moves on to a live thread, with the enrichment it captured.
    let mut future = receiver.recv().unwrap();
    assert!(poll_once(&mut future).is_ready());
    assert_eq!(capture.events(), [["captured"]]);
}

fn poll_once(future: &mut Pin<Box<dyn Future<Output = ()> + Send>>) -> Poll<()> {
    future.as_mut().poll(&mut Context::from_waker(Waker::noop()))
}

#[test]
#[cfg_attr(
    miri,
    ignore = "forgets a guard on purpose, and Miri reports the leak; transfer_guards_can_be_dropped_while_the_thread_exits keeps a thread that exits with installed enrichment under Miri, and this test runs natively"
)]
fn a_later_thread_does_not_see_the_enrichment_of_an_exited_thread() {
    let (sink, capture) = sink();
    let transfer = (|| sink.transfer_context()).enrich(&sink, Layer("exited"))();

    // The exited thread leaves its enrichment installed.
    std::thread::spawn(move || std::mem::forget(transfer.apply_current_thread()))
        .join()
        .unwrap();
    std::thread::spawn(move || (|| emit!(sink, Ping)).enrich(&sink, Layer("later"))())
        .join()
        .unwrap();

    assert_eq!(capture.events(), [["later"]]);
}
