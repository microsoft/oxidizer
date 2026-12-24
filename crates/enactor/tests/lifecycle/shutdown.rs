// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for the owned-work hook that runs after the inbox closes.

use std::time::Duration;

use enactor::{Actor, ActorSystem, Context};
use performables::sync::channel;

use crate::lifecycle::{Ack, LifecycleMessage, completion_clock, completion_timeout, run_lifecycle_test};
use crate::support::within_turns;

struct OwnedShutdown {
    entered: Option<channel::OneshotSender<()>>,
    release: Option<channel::OneshotReceiver<()>>,
}

impl Actor for OwnedShutdown {
    type Message = LifecycleMessage;

    async fn handle(&mut self, message: LifecycleMessage, ctx: &mut Context<LifecycleMessage>) {
        match message {
            LifecycleMessage::Ack(message) => {
                let _ = message.ack.send(());
            }
            LifecycleMessage::Stop => ctx.stop(),
            #[expect(clippy::panic, reason = "the test sends only Ack and Stop")]
            _ => panic!("unexpected shutdown-test message"),
        }
    }

    async fn on_shutdown(&mut self) {
        self.entered
            .take()
            .expect("the hook runs once per actor")
            .send(())
            .expect("the test keeps the observer alive");
        self.release
            .take()
            .expect("the hook runs once per actor")
            .await
            .expect("the test sends the release");
    }
}

#[derive(Clone, Copy)]
enum Shutdown {
    Stop,
    Drain,
    SelfStop,
}

#[test]
fn completion_waits_for_owned_shutdown_after_stop_drain_and_context_stop() {
    run_lifecycle_test(|cx| async move {
        let system = ActorSystem::new(&cx);
        for shutdown in [Shutdown::Stop, Shutdown::Drain, Shutdown::SelfStop] {
            let (entered, observed) = channel::oneshot();
            let (release, wait) = channel::oneshot();
            let actor = system.builder().spawn(OwnedShutdown {
                entered: Some(entered),
                release: Some(wait),
            });
            let (ack, done) = channel::oneshot();
            actor.tell(LifecycleMessage::Ack(Ack { ack })).await.unwrap();
            done.await.unwrap();

            match shutdown {
                Shutdown::Stop => actor.stop().await.unwrap(),
                Shutdown::Drain => actor.drain().await.unwrap(),
                Shutdown::SelfStop => actor.tell(LifecycleMessage::Stop).await.unwrap(),
            }
            within_turns(observed).await.unwrap();
            assert!(actor.is_closed());
            actor.wait_for_completion(&completion_clock(), Duration::ZERO).await.unwrap_err();

            release.send(()).unwrap();
            actor.wait_for_completion(&completion_clock(), completion_timeout()).await.unwrap();
        }
    });
}
