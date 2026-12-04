// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Sends an ask message and waits for the reply.
///
/// `ask!(actor, Message::Lookup(id))` is short for
/// `actor.ask(move |reply| Message::Lookup(id, reply))`: it appends the
/// [`Reply<T>`](crate::Reply) as the last field of the variant. Like
/// [`ActorRef::ask`](crate::ActorRef::ask), the future borrows `actor`. `actor`
/// can be an [`ActorRef`](crate::ActorRef), a
/// [`SpawnedActor`](crate::SpawnedActor), or a reference to one.
///
/// # Examples
///
/// ```rust
/// # use enactor::{ActorRef, AskError, Reply};
/// # type UserId = u64;
/// # #[derive(Debug, PartialEq, Eq)] struct User;
/// # enum Message { Lookup(UserId, Reply<User>) }
/// # async fn example(actor: ActorRef<Message>, id: UserId) -> Result<User, AskError> {
/// let user = enactor::ask!(actor, Message::Lookup(id)).await?;
/// # Ok(user)
/// # }
/// ```
#[macro_export]
macro_rules! ask {
    ($actor:expr, $($variant:ident)::+ ( $($args:expr),* $(,)? ) $(,)?) => {
        ($actor).ask(move |reply| $($variant)::+($($args,)* reply))
    };
    ($actor:expr, $variant:path $(,)?) => {
        ($actor).ask($variant)
    };
}

/// Sends an ask message and waits up to a timeout for the reply.
///
/// `ask_timeout!` takes the same message forms as [`ask!`](macro@crate::ask), then a
/// [`&Clock`](tick::Clock) and a [`Duration`](std::time::Duration). Like
/// [`ActorRef::ask_timeout`](crate::ActorRef::ask_timeout), the future borrows
/// the handle and the clock. One deadline covers the wait for mailbox capacity
/// and the wait for the reply.
/// [`AskError::is_timeout`](crate::AskError::is_timeout) reports a missed
/// deadline.
///
/// A timeout does not cancel a request that the mailbox already took, so the
/// actor can still handle it. If it does, [`Reply::send`](crate::Reply::send)
/// returns the answer in its error.
///
/// # Examples
///
/// ```rust
/// # use std::time::Duration;
/// # use enactor::{ActorRef, AskError, Reply};
/// # use tick::Clock;
/// # type UserId = u64;
/// # #[derive(Debug, PartialEq, Eq)] struct User;
/// # enum Message { Lookup(UserId, Reply<User>) }
/// # async fn example(actor: ActorRef<Message>, id: UserId, clock: &Clock) -> Result<User, AskError> {
/// let user = enactor::ask_timeout!(actor, Message::Lookup(id), clock, Duration::from_secs(1)).await?;
/// # Ok(user)
/// # }
/// ```
#[macro_export]
macro_rules! ask_timeout {
    ($actor:expr, $($variant:ident)::+ ( $($args:expr),* $(,)? ), $clock:expr, $timeout:expr $(,)?) => {
        ($actor).ask_timeout($clock, $timeout, move |reply| $($variant)::+($($args,)* reply))
    };
    ($actor:expr, $variant:path, $clock:expr, $timeout:expr $(,)?) => {
        ($actor).ask_timeout($clock, $timeout, $variant)
    };
}

/// Sends a message expression with [`ActorRef::tell`](crate::ActorRef::tell).
///
/// # Examples
///
/// ```rust
/// # use enactor::{ActorRef, TellError};
/// # enum Message { Tick }
/// # async fn example(actor: ActorRef<Message>) -> Result<(), TellError> {
/// enactor::tell!(actor, Message::Tick).await?;
/// # Ok(())
/// # }
/// ```
#[macro_export]
macro_rules! tell {
    ($actor:expr, $message:expr $(,)?) => {
        ($actor).tell($message)
    };
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::num::NonZeroUsize;

    use futures::executor::block_on;

    use crate::inbox::{Signal, channel};
    use crate::{ActorId, ActorRef, Reply};

    enum Message {
        Lookup(u8, Reply<u8>),
    }

    #[test]
    fn ask_macro_accepts_constructor_syntax() {
        let (message_tx, mut message_rx) = channel::bounded::<Message>(NonZeroUsize::MIN);
        let (control_tx, _control_rx) = channel::unbounded::<Signal>();
        let actor_ref = ActorRef::new(ActorId::next(), message_tx, control_tx);

        let result = block_on(async {
            let receive = async {
                let message = poll_fn(|cx| message_rx.poll_recv(cx)).await.expect("message should arrive");
                let Message::Lookup(value, reply) = message;
                reply.send(value + 1).expect("reply should be received");
            };

            let call = crate::ask!(actor_ref, Message::Lookup(41));
            let ((), result) = futures::future::join(receive, call).await;
            result
        });

        assert_eq!(result.expect("ask should succeed"), 42);
    }
}
