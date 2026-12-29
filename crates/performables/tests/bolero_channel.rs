// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runs Bolero scripts of sends, receives, closes, and endpoint clones and
//! drops on bounded channels, and checks each step against a model of the
//! queue.
use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use bolero::TypeGenerator;
use performables::sync::channel::{Receiver, Sender, bounded, bounded_lazy};

/// The most steps that one script runs.
const MAX_STEPS: usize = 32;

#[derive(Clone, Debug, TypeGenerator)]
struct Script {
    /// Picks a channel capacity from 1 to 4.
    capacity: u8,
    steps: Vec<Step>,
}

/// One step of a script.
///
/// A `sender` or `receiver` field picks a live endpoint: its value modulo the
/// number of live endpoints of that kind is the index. A step that finds no
/// live endpoint does nothing.
#[derive(Clone, Copy, Debug, TypeGenerator)]
enum Step {
    /// Sends the next value with `try_send`.
    Send {
        sender: u8,
    },
    /// Polls a receiver once with a new counted waker. The new waker replaces
    /// the waker of the earlier poll.
    PollRecv {
        receiver: u8,
    },
    /// Calls `try_recv`.
    TryRecv {
        receiver: u8,
    },
    /// Closes the channel from the first sender or the first receiver.
    Close {
        from_sender: bool,
    },
    CloneSender {
        sender: u8,
    },
    DropSender {
        sender: u8,
    },
    CloneReceiver {
        receiver: u8,
    },
    DropReceiver {
        receiver: u8,
    },
}

/// The result of a `try_send`.
#[derive(Debug, PartialEq, Eq)]
enum Sent {
    Accepted,
    Full,
    Closed,
}

/// What the channel should do.
struct Model {
    capacity: usize,
    /// The values in the channel, oldest first.
    values: VecDeque<u32>,
    /// Whether a close, or the drop of the last receiver, closed the channel.
    closed: bool,
    senders: usize,
}

impl Model {
    fn send(&mut self, value: u32) -> Sent {
        if self.closed {
            Sent::Closed
        } else if self.values.len() == self.capacity {
            Sent::Full
        } else {
            self.values.push_back(value);
            Sent::Accepted
        }
    }

    /// Returns the oldest value, `Ready(None)` if the channel is closed and
    /// empty, or `Pending` if it is open and empty. For receivers, the drop
    /// of the last sender also closes the channel.
    fn receive(&mut self) -> Poll<Option<u32>> {
        if let Some(value) = self.values.pop_front() {
            Poll::Ready(Some(value))
        } else if self.closed || self.senders == 0 {
            Poll::Ready(None)
        } else {
            Poll::Pending
        }
    }

    fn would_wait(&self) -> bool {
        self.values.is_empty() && !self.closed && self.senders > 0
    }
}

/// Counts the wake-ups of one waker.
#[derive(Default)]
struct WakeCount(AtomicUsize);

impl Wake for WakeCount {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

impl WakeCount {
    fn get(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

/// A live receiver, and the waker of its last poll.
struct Polled {
    receiver: Receiver<u32>,
    waker: Option<Arc<WakeCount>>,
    /// Whether the last poll returned `Pending`.
    waiting: bool,
}

impl Polled {
    const fn new(receiver: Receiver<u32>) -> Self {
        Self {
            receiver,
            waker: None,
            waiting: false,
        }
    }

    /// Takes out the waker of the last poll, with its wake-up count now.
    fn retire_waker(&mut self) -> Option<(Arc<WakeCount>, usize)> {
        self.waker.take().map(|waker| {
            let wake_ups = waker.get();
            (waker, wake_ups)
        })
    }

    fn woken(&self) -> bool {
        self.waker.as_ref().is_some_and(|waker| waker.get() > 0)
    }
}

/// Runs the steps of one script on one channel.
///
/// The channel starts with one sender and two receivers, so that short
/// scripts often have more than one receiver that waits.
struct Harness {
    /// The constructor of the channel and the index of the current step, for
    /// failure messages.
    constructor: &'static str,
    step: usize,
    model: Model,
    senders: Vec<Sender<u32>>,
    receivers: Vec<Polled>,
    /// The wakers that a later poll replaced or whose receiver is gone, with
    /// their wake-up counts at that time. They must not wake up again.
    retired: Vec<(Arc<WakeCount>, usize)>,
    next_value: u32,
}

impl Harness {
    fn new(constructor: &'static str, capacity: NonZeroUsize, (sender, receiver): (Sender<u32>, Receiver<u32>)) -> Self {
        Self {
            constructor,
            step: 0,
            model: Model {
                capacity: capacity.get(),
                values: VecDeque::new(),
                closed: false,
                senders: 1,
            },
            senders: vec![sender],
            receivers: vec![Polled::new(receiver.clone()), Polled::new(receiver)],
            retired: Vec::new(),
            next_value: 0,
        }
    }

    fn apply(&mut self, step: Step) {
        match step {
            Step::Send { sender } => {
                if let Some(index) = pick(self.senders.len(), sender) {
                    self.next_value += 1;
                    let value = self.next_value;
                    let sent = match self.senders[index].try_send(value) {
                        Ok(()) => Sent::Accepted,
                        Err(error) if error.is_full() => Sent::Full,
                        Err(_closed) => Sent::Closed,
                    };
                    assert_eq!(sent, self.model.send(value), "{} step {}", self.constructor, self.step);
                }
            }
            Step::PollRecv { receiver } => {
                if let Some(index) = pick(self.receivers.len(), receiver) {
                    self.poll_recv(index);
                }
            }
            Step::TryRecv { receiver } => {
                if let Some(index) = pick(self.receivers.len(), receiver) {
                    let received = match self.receivers[index].receiver.try_recv() {
                        Ok(value) => Poll::Ready(Some(value)),
                        Err(error) if error.is_empty() => Poll::Pending,
                        Err(_closed) => Poll::Ready(None),
                    };
                    assert_eq!(received, self.model.receive(), "{} step {}", self.constructor, self.step);
                }
            }
            Step::Close { from_sender } => {
                let closed_now = if from_sender {
                    self.senders.first().map(Sender::close)
                } else {
                    self.receivers.first().map(|polled| polled.receiver.close())
                };
                if let Some(closed_now) = closed_now {
                    assert_eq!(closed_now, !self.model.closed, "{} step {}", self.constructor, self.step);
                    self.model.closed = true;
                }
            }
            Step::CloneSender { sender } => {
                if let Some(index) = pick(self.senders.len(), sender) {
                    let clone = self.senders[index].clone();
                    self.senders.push(clone);
                    self.model.senders += 1;
                }
            }
            Step::DropSender { sender } => {
                if let Some(index) = pick(self.senders.len(), sender) {
                    drop(self.senders.swap_remove(index));
                    self.model.senders -= 1;
                }
            }
            Step::CloneReceiver { receiver } => {
                if let Some(index) = pick(self.receivers.len(), receiver) {
                    let clone = self.receivers[index].receiver.clone();
                    self.receivers.push(Polled::new(clone));
                }
            }
            Step::DropReceiver { receiver } => {
                if let Some(index) = pick(self.receivers.len(), receiver) {
                    let mut polled = self.receivers.swap_remove(index);
                    self.retired.extend(polled.retire_waker());
                    drop(polled);
                    if self.receivers.is_empty() {
                        // The last receiver closes the channel and drops its values.
                        self.model.closed = true;
                        self.model.values.clear();
                    }
                }
            }
        }
    }

    fn poll_recv(&mut self, index: usize) {
        let polled = &mut self.receivers[index];
        self.retired.extend(polled.retire_waker());
        let wake_count = Arc::new(WakeCount::default());
        let waker = Waker::from(Arc::clone(&wake_count));
        polled.waker = Some(wake_count);

        // `poll_recv` returns an error only when the channel is closed.
        let received = polled.receiver.poll_recv(&mut Context::from_waker(&waker)).map(Result::ok);

        assert_eq!(received, self.model.receive(), "{} step {}", self.constructor, self.step);
        polled.waiting = received.is_pending();
    }

    /// Checks the wake-ups after a step.
    ///
    /// A waker that a later poll replaced gets no more wake-ups. Once a
    /// receive would not wait, a receiver that waits has a wake-up to act
    /// on. Its next poll then finds the value or the close.
    fn check_wake_ups(&self) {
        for (waker, wake_ups) in &self.retired {
            assert_eq!(
                waker.get(),
                *wake_ups,
                "{} step {}: a replaced waker must not wake up",
                self.constructor,
                self.step
            );
        }
        let mut waiting = self.receivers.iter().filter(|polled| polled.waiting).peekable();
        if !self.model.would_wait() && waiting.peek().is_some() {
            assert!(
                waiting.any(Polled::woken),
                "{} step {}: a waiting receiver must wake up when it can go on",
                self.constructor,
                self.step
            );
        }
    }
}

/// Returns the index that `choice` picks among `len` endpoints, if there are any.
fn pick(len: usize, choice: u8) -> Option<usize> {
    (len > 0).then(|| usize::from(choice) % len)
}

fn run(script: &Script) {
    let capacity = NonZeroUsize::MIN.saturating_add(usize::from(script.capacity % 4));
    let channels = [("bounded", bounded(capacity.get())), ("bounded_lazy", bounded_lazy(capacity.get()))];
    for (constructor, channel) in channels {
        let mut harness = Harness::new(constructor, capacity, channel);
        for (index, &step) in script.steps.iter().take(MAX_STEPS).enumerate() {
            harness.step = index;
            harness.apply(step);
            harness.check_wake_ups();
        }
    }
}

#[test]
fn fixed_send_receive_close_script_runs_under_miri() {
    run(&Script {
        capacity: 2,
        steps: vec![
            Step::PollRecv { receiver: 0 },
            Step::Send { sender: 0 },
            Step::TryRecv { receiver: 1 },
            Step::PollRecv { receiver: 0 },
            Step::Close { from_sender: true },
            Step::TryRecv { receiver: 0 },
        ],
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads and writes corpus files, which Miri isolation blocks; native campaigns and the fixed script cover this target"
)]
fn generated_scripts_match_the_channel_model() {
    // `cargo test` runs a bounded number of random scripts. A fuzzer that
    // `cargo bolero test` starts ignores both limits.
    bolero::check!()
        .with_iterations(4_000)
        .with_test_time(Duration::from_millis(400))
        .with_type::<Script>()
        .for_each(run);
}
