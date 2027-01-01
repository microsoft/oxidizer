// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Start and end events for the supervisor of an actor.

use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;

use crate::{ActorEvent, ActorRef, Message};

/// Sends the events of one actor to its supervisor.
///
/// The type hides the message type of the supervisor, so the actor task and
/// the task that reports the end of the actor need no type parameter for it.
/// A clone sends to the same supervisor with the same `notify` closure.
#[derive(Clone, derive_more::Debug)]
pub(crate) struct Supervisor {
    #[debug(skip)]
    notify: Arc<dyn Fn(ActorEvent) -> BoxFuture<'static, ()> + Send + Sync>,
}

impl Supervisor {
    /// Sends each event to `supervisor`, as the message that `notify` makes from it.
    pub(crate) fn new<N, F>(supervisor: &ActorRef<N>, notify: F) -> Self
    where
        N: Message,
        F: Fn(ActorEvent) -> N + Send + Sync + 'static,
    {
        let supervisor = supervisor.clone();
        Self {
            notify: Arc::new(move |event| {
                let supervisor = supervisor.clone();
                let message = notify(event);
                async move {
                    // The supervisor can stop before the actor, so a failed send is not an error.
                    let _ = supervisor.tell(message).await;
                }
                .boxed()
            }),
        }
    }

    /// Sends `event` to the supervisor, and waits for mailbox space.
    ///
    /// If the supervisor mailbox is closed, the event is dropped.
    pub(crate) async fn send(&self, event: ActorEvent) {
        (self.notify)(event).await;
    }
}
