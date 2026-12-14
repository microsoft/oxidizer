// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Helpers that several test modules use.

use std::future::poll_fn;
use std::pin::pin;
use std::task::Poll;

/// Worker turns that [`within_turns`] allows. Work on the same worker needs far fewer.
const TURNS: usize = 1000;

/// Lets the other ready tasks on this worker run once.
pub(crate) async fn yield_now() {
    let mut yielded = false;
    poll_fn(|cx| {
        if yielded {
            Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
    .await;
}

/// Waits for `future`, but fails the test if the worker turns 1000 times first.
///
/// A broken actor can make a test wait forever. A limit in worker turns makes
/// such a test fail instead, and the limit does not depend on the speed of the
/// machine. Use it only for work on the worker of the test.
#[expect(clippy::panic, reason = "a future that does not complete fails the test")]
pub(crate) async fn within_turns<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    for _ in 0..TURNS {
        if let Poll::Ready(output) = futures::poll!(future.as_mut()) {
            return output;
        }
        yield_now().await;
    }
    panic!("the future did not complete within {TURNS} worker turns");
}
