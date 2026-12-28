// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for actors that a function creates from data on their worker.

use std::cell::{Cell, RefCell};
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::thread;

use arty::task::Context as TaskContext;
use enactor::{Actor, ActorExit, ActorRef, ActorSystem, Context, Reply};
use futures::StreamExt;
use performables::sync::channel;
use static_assertions::assert_not_impl_any;
use thread_aware::unaware;

use crate::support::within_turns;

enum LogMessage {
    Push(String),
    Lines(Reply<Vec<String>>),
}

/// An actor that is not `Send`, because it holds an `Rc`.
struct Log {
    lines: Rc<RefCell<Vec<String>>>,
}

assert_not_impl_any!(Log: Send);

impl Log {
    fn new() -> Self {
        Self { lines: Rc::default() }
    }
}

impl Actor for Log {
    type Message = LogMessage;

    #[expect(
        clippy::future_not_send,
        reason = "the actor holds an Rc, so its handler future cannot move between threads"
    )]
    async fn handle(&mut self, message: LogMessage, _ctx: &mut Context<LogMessage>) {
        match message {
            LogMessage::Push(line) => self.lines.borrow_mut().push(line),
            LogMessage::Lines(reply) => {
                let _ = reply.send(self.lines.borrow().clone());
            }
        }
    }
}

/// Adds each value it gets, and sends each new total to the test.
struct Summer {
    total: Rc<Cell<u32>>,
    totals: channel::Sender<u32>,
}

impl Actor for Summer {
    type Message = u32;

    #[expect(
        clippy::future_not_send,
        reason = "the actor holds an Rc, so its handler future cannot move between threads"
    )]
    async fn handle(&mut self, value: u32, _ctx: &mut Context<u32>) {
        self.total.set(self.total.get() + value);
        self.totals
            .try_send(self.total.get())
            .expect("the test keeps the receiver until the actor ends");
    }
}

#[arty::test]
async fn spawn_with_runs_an_actor_that_is_not_send(cx: TaskContext) {
    let log: ActorRef<LogMessage> = ActorSystem::new(&cx).spawn_with((), |()| Log::new());

    log.tell(LogMessage::Push("first".to_owned())).await.unwrap();
    log.tell(LogMessage::Push("second".to_owned())).await.unwrap();

    assert_eq!(log.ask(LogMessage::Lines).await.unwrap(), ["first", "second"]);
}

#[arty::test(workers = 2)]
async fn make_runs_on_the_worker_that_the_builder_sets(cx: TaskContext) {
    let other = cx.control().workers().find(|worker| worker != cx.thread()).unwrap();
    let (seen_tx, seen) = channel::oneshot();

    let spawned = ActorSystem::new(&cx)
        .builder()
        .thread(other.clone())
        .spawn_with((cx.clone(), unaware(seen_tx)), |(cx, seen_tx)| {
            let _ = seen_tx.into_inner().send((cx.thread().clone(), thread::current().id()));
            Log::new()
        });

    let (make_worker, make_thread) = seen.await.unwrap();
    assert_eq!(&make_worker, spawned.thread());
    assert_eq!(make_thread, other.id());
    spawned.tell(LogMessage::Push("ready".to_owned())).await.unwrap();
    assert_eq!(spawned.ask(LogMessage::Lines).await.unwrap(), ["ready"]);
}

#[arty::test]
async fn spawn_with_and_a_stream_gets_the_stream_items(cx: TaskContext) {
    let (totals_tx, totals) = channel::unbounded();

    let _summer = ActorSystem::new(&cx)
        .builder()
        .stream(futures::stream::iter([1_u32, 2, 3]))
        .spawn_with(unaware(totals_tx), |totals| Summer {
            total: Rc::default(),
            totals: totals.into_inner(),
        });

    let mut received = Vec::new();
    for _ in 0..3 {
        received.push(within_turns(totals.recv_async()).await.unwrap());
    }
    assert_eq!(received, [1, 3, 6]);
}

/// Closes a channel when it is dropped. Values already in the channel stay readable.
struct CloseOnDrop(channel::Sender<u32>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        // `false` only means that the channel was already closed.
        _ = self.0.close();
    }
}

#[arty::test(workers = 2)]
async fn explicit_thread_and_stream_work_in_either_order(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let other = cx.control().workers().find(|worker| worker != cx.thread()).unwrap();

    for thread_first in [true, false] {
        let (totals_tx, totals) = channel::unbounded();
        // The actor drops the stream after its last item, and the drop closes
        // the totals channel. An actor that drops the stream unread makes the
        // receive below fail at once instead of waiting forever.
        let close_totals = CloseOnDrop(totals_tx.clone());
        let stream = futures::stream::iter([1_u32, 2, 3]).map(move |value| {
            let _ = &close_totals;
            value
        });
        let builder = if thread_first {
            system.builder().thread(cx.thread().clone()).thread(other.clone()).stream(stream)
        } else {
            system.builder().stream(stream).thread(cx.thread().clone()).thread(other.clone())
        };
        let summer = builder
            .capacity(NonZeroUsize::new(1).unwrap())
            .spawn_with(unaware(totals_tx), |totals| Summer {
                total: Rc::default(),
                totals: totals.into_inner(),
            });

        assert_eq!(summer.thread(), &other);
        for expected in [1, 3, 6] {
            assert_eq!(totals.recv_async().await.unwrap(), expected);
        }
        summer.stop().await.unwrap();
        summer.exit().await;
    }
}

#[arty::test(panic = ignore)]
async fn panic_in_make_ends_the_actor_as_panicked(cx: TaskContext) {
    let spawned = ActorSystem::new(&cx)
        .builder()
        .spawn_with((), |()| -> Log { panic!("make failure") });

    assert_eq!(spawned.exit().await, ActorExit::Panicked);
    spawned.ask(LogMessage::Lines).await.unwrap_err();
}
