// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The lifecycle of a child in its process tree container.
//!
//! The native platform forwards each operation on the container to the
//! operating system. This module decides when to poll, stop, kill, and reap,
//! so that unit tests can drive those decisions with a scripted container.

use std::io;
use std::sync::Arc;

use crate::ExitStatus;
use crate::capture::CaptureSink;
use crate::platform::{Process, Stream};

/// The exit of the main child, as one poll of the container saw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LeaderExit {
    pub(crate) status: ExitStatus,
    /// `true` if the poll reaped the main child, because the platform cannot
    /// see an exit without reaping.
    pub(crate) reaped: bool,
}

/// The outcome of a successful kill of the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Killed {
    /// The kill reached the tree.
    Sent,
    /// No process was left in the tree. The main child may still run if it
    /// left the tree, so this does not mean that it can be reaped at once.
    #[cfg_attr(
        all(not(unix), not(test)),
        expect(dead_code, reason = "only Unix sees a process group with no member")
    )]
    TreeGone,
}

/// The operating system operations on one process tree container.
pub(crate) trait Container: Send {
    /// Starts to write `bytes` to the piped stdin, then closes it.
    fn start_stdin(&mut self, bytes: Vec<u8>) -> io::Result<()>;

    /// Starts to read the piped `stream` into `sink` until the stream closes.
    fn start_capture(&mut self, stream: Stream, sink: Arc<CaptureSink>) -> io::Result<()>;

    /// Checks without blocking whether the main child exited.
    ///
    /// This reports the main child alone, even while other processes of the
    /// tree still run. A poll that waits for the whole tree would let a
    /// descendant that keeps running hold off the final kill.
    fn poll_leader(&mut self) -> io::Result<Option<LeaderExit>>;

    /// Asks every process in the tree to exit.
    fn stop(&mut self) -> io::Result<()>;

    /// Starts to kill every process in the tree.
    fn kill(&mut self) -> io::Result<Killed>;

    /// Waits for the main child and reaps it.
    fn reap(&mut self) -> io::Result<()>;
}

/// A child in its container.
///
/// The main child is the leader. `try_wait` reports the exit of the leader
/// only, not of the whole tree. On Unix, the leader stays not reaped while it
/// can, so that its process group ID cannot be reused before the final kill.
/// After the leader is reaped, no signal goes to the container, except the one
/// kill right after a poll that reaped it.
pub(crate) struct ContainedProcess<C: Container> {
    container: C,
    leader: Option<ExitStatus>,
    reaped: bool,
}

impl<C: Container> ContainedProcess<C> {
    pub(crate) fn new(container: C) -> Self {
        Self {
            container,
            leader: None,
            reaped: false,
        }
    }

    fn reap(&mut self) -> io::Result<()> {
        self.container.reap()?;
        self.reaped = true;
        Ok(())
    }
}

impl<C: Container> Process for ContainedProcess<C> {
    fn start_stdin(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        self.container.start_stdin(bytes)
    }

    fn start_capture(&mut self, stream: Stream, sink: Arc<CaptureSink>) -> io::Result<()> {
        self.container.start_capture(stream, sink)
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.leader.is_none()
            && let Some(exit) = self.container.poll_leader()?
        {
            self.leader = Some(exit.status);
            if exit.reaped {
                self.reaped = true;
                // The group ID is free from here, so kill the rest of the
                // tree now, while the window is shortest. The status is kept
                // first, so that a failed kill is never sent again.
                self.container.kill()?;
            }
        }
        Ok(self.leader)
    }

    fn terminate(&mut self) -> io::Result<()> {
        if self.reaped {
            return Ok(());
        }
        self.container.stop()
    }

    fn kill(&mut self) -> io::Result<()> {
        if self.reaped {
            return Ok(());
        }
        self.container.kill()?;
        if self.leader.is_some() {
            self.reap()?;
        }
        Ok(())
    }
}

impl<C: Container> Drop for ContainedProcess<C> {
    fn drop(&mut self) {
        // The leader is not reaped here, so the container still identifies
        // this tree and the kill cannot reach an unrelated process. A tree
        // with no process left can still have a running main child that left
        // it, and the reap would wait for that child.
        if !self.reaped && matches!(self.container.kill(), Ok(Killed::Sent)) {
            let _ignored = self.reap();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;
    use crate::CaptureLimit;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Call {
        Stdin,
        Capture(Stream),
        Poll,
        Stop,
        Kill,
        Reap,
    }

    /// A container that returns scripted results and records each call.
    ///
    /// An operation without a scripted result succeeds, and a poll without one
    /// sees no exit.
    #[derive(Default)]
    struct Scripted {
        calls: Arc<Mutex<Vec<Call>>>,
        polls: VecDeque<io::Result<Option<LeaderExit>>>,
        stops: VecDeque<io::Result<()>>,
        kills: VecDeque<io::Result<Killed>>,
        reaps: VecDeque<io::Result<()>>,
        io: VecDeque<io::Result<()>>,
    }

    impl Scripted {
        fn record(&self, call: Call) {
            self.calls.lock().unwrap().push(call);
        }
    }

    impl Container for Scripted {
        fn start_stdin(&mut self, bytes: Vec<u8>) -> io::Result<()> {
            assert_eq!(bytes, b"input");
            self.record(Call::Stdin);
            self.io.pop_front().unwrap_or(Ok(()))
        }

        fn start_capture(&mut self, stream: Stream, _sink: Arc<CaptureSink>) -> io::Result<()> {
            self.record(Call::Capture(stream));
            self.io.pop_front().unwrap_or(Ok(()))
        }

        fn poll_leader(&mut self) -> io::Result<Option<LeaderExit>> {
            self.record(Call::Poll);
            self.polls.pop_front().unwrap_or(Ok(None))
        }

        fn stop(&mut self) -> io::Result<()> {
            self.record(Call::Stop);
            self.stops.pop_front().unwrap_or(Ok(()))
        }

        fn kill(&mut self) -> io::Result<Killed> {
            self.record(Call::Kill);
            self.kills.pop_front().unwrap_or(Ok(Killed::Sent))
        }

        fn reap(&mut self) -> io::Result<()> {
            self.record(Call::Reap);
            self.reaps.pop_front().unwrap_or(Ok(()))
        }
    }

    const STATUS: ExitStatus = ExitStatus::from_code(3);

    const EXITED: Option<LeaderExit> = Some(LeaderExit {
        status: STATUS,
        reaped: false,
    });

    const EXITED_AND_REAPED: Option<LeaderExit> = Some(LeaderExit {
        status: STATUS,
        reaped: true,
    });

    fn failure() -> io::Error {
        io::Error::other("scripted failure")
    }

    /// Returns the process and the calls that it and its drop make.
    fn process(container: Scripted) -> (ContainedProcess<Scripted>, Arc<Mutex<Vec<Call>>>) {
        let calls = Arc::clone(&container.calls);
        (ContainedProcess::new(container), calls)
    }

    fn calls(calls: &Mutex<Vec<Call>>) -> Vec<Call> {
        calls.lock().unwrap().clone()
    }

    #[test]
    fn forwards_stdin_and_capture() {
        let (mut process, log) = process(Scripted {
            io: VecDeque::from([Ok(()), Ok(()), Err(failure())]),
            ..Scripted::default()
        });
        let sink = Arc::new(CaptureSink::new(CaptureLimit::default()));

        process.start_stdin(b"input".to_vec()).unwrap();
        process.start_capture(Stream::Stdout, Arc::clone(&sink)).unwrap();
        let error = process.start_capture(Stream::Stderr, sink).unwrap_err();

        assert_eq!(error.to_string(), "scripted failure");
        assert_eq!(
            calls(&log),
            [Call::Stdin, Call::Capture(Stream::Stdout), Call::Capture(Stream::Stderr)]
        );
    }

    #[test]
    fn try_wait_polls_until_exit_then_keeps_status() {
        let (mut process, log) = process(Scripted {
            polls: VecDeque::from([Ok(None), Ok(EXITED)]),
            ..Scripted::default()
        });

        assert_eq!(process.try_wait().unwrap(), None);
        assert_eq!(process.try_wait().unwrap(), Some(STATUS));
        assert_eq!(process.try_wait().unwrap(), Some(STATUS));

        assert_eq!(calls(&log), [Call::Poll, Call::Poll]);
    }

    #[test]
    fn try_wait_error_keeps_polling() {
        let (mut process, log) = process(Scripted {
            polls: VecDeque::from([Err(failure()), Ok(EXITED)]),
            ..Scripted::default()
        });

        assert_eq!(process.try_wait().unwrap_err().to_string(), "scripted failure");
        assert_eq!(process.try_wait().unwrap(), Some(STATUS));

        assert_eq!(calls(&log), [Call::Poll, Call::Poll]);
    }

    #[test]
    fn running_tree_is_stopped_and_killed_without_reap() {
        let (mut process, log) = process(Scripted::default());

        assert_eq!(process.try_wait().unwrap(), None);
        process.terminate().unwrap();
        process.kill().unwrap();

        assert_eq!(calls(&log), [Call::Poll, Call::Stop, Call::Kill]);
        drop(process);
        assert_eq!(calls(&log), [Call::Poll, Call::Stop, Call::Kill, Call::Kill, Call::Reap]);
    }

    #[test]
    fn stop_error_is_returned() {
        let (mut process, _log) = process(Scripted {
            stops: VecDeque::from([Err(failure())]),
            ..Scripted::default()
        });

        assert_eq!(process.terminate().unwrap_err().to_string(), "scripted failure");
    }

    #[test]
    fn kill_after_exit_reaps_once() {
        let (mut process, log) = process(Scripted {
            polls: VecDeque::from([Ok(EXITED)]),
            ..Scripted::default()
        });

        assert_eq!(process.try_wait().unwrap(), Some(STATUS));
        process.kill().unwrap();
        process.kill().unwrap();
        process.terminate().unwrap();
        drop(process);

        assert_eq!(calls(&log), [Call::Poll, Call::Kill, Call::Reap]);
    }

    #[test]
    fn failed_kill_skips_reap_and_drop_retries() {
        let (mut process, log) = process(Scripted {
            polls: VecDeque::from([Ok(EXITED)]),
            kills: VecDeque::from([Err(failure())]),
            ..Scripted::default()
        });

        assert_eq!(process.try_wait().unwrap(), Some(STATUS));
        assert_eq!(process.kill().unwrap_err().to_string(), "scripted failure");
        assert_eq!(calls(&log), [Call::Poll, Call::Kill]);

        drop(process);
        assert_eq!(calls(&log), [Call::Poll, Call::Kill, Call::Kill, Call::Reap]);
    }

    #[test]
    fn failed_reap_is_returned_and_retried() {
        let (mut process, log) = process(Scripted {
            polls: VecDeque::from([Ok(EXITED)]),
            reaps: VecDeque::from([Err(failure())]),
            ..Scripted::default()
        });

        assert_eq!(process.try_wait().unwrap(), Some(STATUS));
        assert_eq!(process.kill().unwrap_err().to_string(), "scripted failure");
        process.kill().unwrap();
        process.kill().unwrap();

        assert_eq!(calls(&log), [Call::Poll, Call::Kill, Call::Reap, Call::Kill, Call::Reap]);
    }

    #[test]
    fn poll_that_reaps_kills_tree_at_once_and_never_again() {
        let (mut process, log) = process(Scripted {
            polls: VecDeque::from([Ok(EXITED_AND_REAPED)]),
            ..Scripted::default()
        });

        assert_eq!(process.try_wait().unwrap(), Some(STATUS));
        assert_eq!(process.try_wait().unwrap(), Some(STATUS));
        process.terminate().unwrap();
        process.kill().unwrap();
        drop(process);

        assert_eq!(calls(&log), [Call::Poll, Call::Kill]);
    }

    #[test]
    fn poll_that_reaps_returns_kill_error_and_never_kills_again() {
        let (mut process, log) = process(Scripted {
            polls: VecDeque::from([Ok(EXITED_AND_REAPED)]),
            kills: VecDeque::from([Err(failure())]),
            ..Scripted::default()
        });

        assert_eq!(process.try_wait().unwrap_err().to_string(), "scripted failure");
        assert_eq!(process.try_wait().unwrap(), Some(STATUS));
        process.kill().unwrap();
        drop(process);

        assert_eq!(calls(&log), [Call::Poll, Call::Kill]);
    }

    #[test]
    fn kill_of_gone_tree_after_exit_reaps() {
        let (mut process, log) = process(Scripted {
            polls: VecDeque::from([Ok(EXITED)]),
            kills: VecDeque::from([Ok(Killed::TreeGone)]),
            ..Scripted::default()
        });

        assert_eq!(process.try_wait().unwrap(), Some(STATUS));
        process.kill().unwrap();
        drop(process);

        assert_eq!(calls(&log), [Call::Poll, Call::Kill, Call::Reap]);
    }

    #[test]
    fn drop_skips_reap_when_tree_is_gone() {
        let (process, log) = process(Scripted {
            kills: VecDeque::from([Ok(Killed::TreeGone)]),
            ..Scripted::default()
        });

        drop(process);

        assert_eq!(calls(&log), [Call::Kill]);
    }

    #[test]
    fn drop_without_exit_kills_and_reaps() {
        let (process, log) = process(Scripted::default());

        drop(process);

        assert_eq!(calls(&log), [Call::Kill, Call::Reap]);
    }

    #[test]
    fn drop_skips_reap_when_kill_fails() {
        let (process, log) = process(Scripted {
            kills: VecDeque::from([Err(failure())]),
            ..Scripted::default()
        });

        drop(process);

        assert_eq!(calls(&log), [Call::Kill]);
    }
}
