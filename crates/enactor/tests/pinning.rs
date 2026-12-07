// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for actor pinning behavior.

use std::any::type_name;
use std::num::NonZeroUsize;
use std::thread;

use arty::task::Context as TaskContext;
use enactor::{Actor, ActorBuilder, ActorRef, ActorSystem, Context, Inbox, NoStream, Reply, SpawnedActor, WithStream};
use thread_aware::{Unaware, unaware};

enum ThreadMessage {
    Ping(Reply<thread::ThreadId>),
}

struct ThreadActor {
    thread_id: Option<thread::ThreadId>,
}

impl Actor for ThreadActor {
    type Message = ThreadMessage;

    async fn handle(&mut self, msg: ThreadMessage, _ctx: &mut Context<ThreadMessage>) {
        match msg {
            ThreadMessage::Ping(reply) => {
                let current = thread::current().id();
                if let Some(previous) = self.thread_id {
                    debug_assert_eq!(previous, current);
                } else {
                    self.thread_id = Some(current);
                }
                let _ = reply.send(current);
            }
        }
    }
}

fn spawn_thread_actor(system: &ActorSystem) -> SpawnedActor<ThreadMessage> {
    system.builder().spawn(ThreadActor { thread_id: None })
}

#[arty::test]
async fn actor_is_pinned(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let spawned = spawn_thread_actor(&system);
    let actor = spawned.actor();

    let first = actor.ask(ThreadMessage::Ping).await.expect("first call failed");
    let second = actor.ask(ThreadMessage::Ping).await.expect("second call failed");

    assert_eq!(first, second);

    actor.stop().await.expect("stop failed");
}

#[arty::test(workers = 2)]
async fn actor_can_share_thread_with_previously_spawned_actor(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let other = cx.control().workers().find(|worker| worker != cx.thread()).unwrap();
    let first = system.builder().thread(other).spawn(ThreadActor { thread_id: None });
    let second = system
        .builder()
        .thread(first.thread().clone())
        .spawn(ThreadActor { thread_id: None });

    let first_thread = first.actor().ask(ThreadMessage::Ping).await.expect("first actor call failed");
    let second_thread = second.actor().ask(ThreadMessage::Ping).await.expect("second actor call failed");

    assert_eq!(first_thread, second_thread);
    assert_eq!(first_thread, first.thread().id());

    first.actor().stop().await.expect("first actor stop failed");
    second.actor().stop().await.expect("second actor stop failed");
}

#[arty::test]
async fn spawn_return_types_are_consistent(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let actor_ref: ActorRef<ThreadMessage> = system.spawn(ThreadActor { thread_id: None });
    let spawned: SpawnedActor<ThreadMessage> = system.builder().spawn(ThreadActor { thread_id: None });
    let spawned_from_builder: SpawnedActor<ThreadMessage> = system.builder().spawn(ThreadActor { thread_id: None });
    let spawned_from_builder: ActorRef<ThreadMessage> = spawned_from_builder.into();
    let borrowed: &ActorRef<ThreadMessage> = spawned.as_ref();
    assert_eq!(borrowed, spawned.actor());

    actor_ref.stop().await.expect("actor stop failed");
    spawned.actor().stop().await.expect("spawned actor stop failed");
    spawned_from_builder.stop().await.expect("builder actor stop failed");
}

/// Returns the name of `T` without its module path or type arguments.
fn short_type_name<T>() -> &'static str {
    let name = type_name::<T>();
    let name = name.split_once('<').map_or(name, |(path, _arguments)| path);
    name.rsplit_once("::").map_or(name, |(_module, short)| short)
}

#[arty::test]
async fn builder_debug_output_shows_whether_a_stream_is_set(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let no_stream = short_type_name::<NoStream>();
    let with_stream = short_type_name::<WithStream<ThreadMessage>>();

    let plain = format!("{:?}", system.builder());
    let streamed = format!("{:?}", system.builder().stream(futures::stream::empty::<ThreadMessage>()));

    // The name has no module path, like a derived `Debug`.
    assert!(plain.starts_with(short_type_name::<ActorBuilder<'static>>()), "{plain}");
    assert!(plain.contains(no_stream) && !plain.contains(with_stream), "{plain}");
    assert!(streamed.contains(with_stream) && !streamed.contains(no_stream), "{streamed}");
}

#[arty::test]
async fn debug_output_shows_the_worker_and_whether_a_supervisor_is_set(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let supervisor: ActorRef<()> = system.spawn_with(async |inbox: &mut Inbox<()>, _ctx: &Context<()>| while inbox.recv().await.is_ok() {});

    let printed_system = format!("{system:?}");
    let plain = format!("{:?}", system.builder());
    let supervised = format!("{:?}", system.builder().supervisor(&supervisor, |_event| ()));

    assert!(printed_system.contains(&format!("{:?}", cx.thread())), "{printed_system}");
    assert!(!plain.contains("Supervisor"), "{plain}");
    assert!(supervised.contains("Supervisor"), "{supervised}");
}

#[arty::test(workers = 2)]
async fn receive_loop_runs_on_the_thread_that_the_spawn_sets(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let other = cx.control().workers().find(|worker| worker != cx.thread()).unwrap();
    let (thread_tx, thread_rx) = oneshot::channel();

    let _actor = system
        .builder()
        .thread(other.clone())
        .spawn_with(async move |_inbox: &mut Inbox<u32>, _ctx: &Context<u32>| {
            let _ = thread_tx.send(thread::current().id());
        });

    assert_eq!(thread_rx.await.unwrap(), other.id());
}

#[arty::test(workers = 2)]
async fn system_from_a_task_context_spawns_on_the_worker_of_that_task(cx: TaskContext) {
    let system = ActorSystem::from(&cx);
    let actor: ActorRef<ThreadMessage> = system.spawn(ThreadActor { thread_id: None });

    assert_eq!(actor.ask(ThreadMessage::Ping).await.unwrap(), thread::current().id());
}

/// Runs on another worker. Arty relocates the task context to that worker, but
/// not the system, which still belongs to the worker that sent it.
async fn spawn_from_a_bound_system(data: (TaskContext, Unaware<ActorSystem>)) -> Unaware<(thread::ThreadId, NonZeroUsize)> {
    let (cx, system) = data;
    let system = system.into_inner().bind(&cx);
    let actor: ActorRef<ThreadMessage> = system.spawn(ThreadActor { thread_id: None });
    let thread = actor.ask(ThreadMessage::Ping).await.expect("the new actor answers");
    unaware((thread, system.capacity()))
}

#[arty::test(workers = 2)]
async fn bound_system_spawns_on_the_worker_of_the_new_task_with_the_same_capacity(cx: TaskContext) {
    let capacity = NonZeroUsize::new(8).unwrap();
    let system = ActorSystem::new(&cx).with_capacity(capacity);
    let other = cx.control().workers().find(|worker| worker != cx.thread()).unwrap();

    let result = cx
        .scheduler()
        .spawn_at(&other, (cx.clone(), unaware(system)), spawn_from_a_bound_system)
        .await
        .unwrap();

    assert_eq!(result.into_inner(), (other.id(), capacity));
}
