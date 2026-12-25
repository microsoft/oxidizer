// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Task spawning behavior at the macro boundary.

use std::rc::Rc;
use std::thread;

use arty::core::{Thread, ThreadAware};
use arty::task::Context;
use testing::YieldFuture;
use thread_aware::Unaware;

#[arty::test(workers = 2)]
async fn spawn_some_tasks(cx: Context) {
    let async_task = cx.scheduler().spawn_anywhere(cx.clone(), |cx: Context| async move {
        YieldFuture::default().await;
        let child1 = cx.scheduler().spawn(async |_| 1111);
        let child2 = cx.scheduler().spawn_anywhere((), |()| async { 2222 });
        let child5 = cx.scheduler().spawn_blocking(|| 5555);
        let results = futures::join!(child1, child2, child5);
        assert_eq!((results.0.unwrap(), results.1.unwrap(), results.2.unwrap()), (1111, 2222, 5555));
    });

    let single_threaded_actions = cx.scheduler().spawn_anywhere(cx.clone(), |_: Context| async move {
        let canary = Rc::new("I am a little bird who only lives on one thread".to_owned());
        YieldFuture::default().await;
        let length = canary.len();
        assert_eq!(length, canary.len());
    });

    cx.scheduler()
        .spawn_anywhere(cx.clone(), |cx: Context| async move {
            YieldFuture::default().await;
            cx.scheduler()
                .spawn(async |_| {
                    YieldFuture::default().await;
                })
                .await
                .unwrap();
        })
        .await
        .unwrap();

    cx.scheduler()
        .spawn_anywhere(
            Unaware((async_task, single_threaded_actions)),
            |Unaware((async_task, single_threaded_actions))| async move {
                async_task.await.unwrap();
                single_threaded_actions.await.unwrap();
            },
        )
        .await
        .unwrap();
}

#[arty::test]
async fn worker_bound_spawn_results_do_not_require_thread_awareness(cx: Context) {
    struct ResultValue(u32);

    static_assertions::assert_not_impl_any!(ResultValue: thread_aware::ThreadAware);
    assert_eq!(cx.scheduler().spawn(async |_| ResultValue(42)).await.unwrap().0, 42);
    assert_eq!(cx.scheduler().spawn(async |_| ResultValue(43)).await.unwrap().0, 43);
}

struct DestinationProbe {
    source: Option<Thread>,
    destination: Option<Thread>,
}

impl ThreadAware for DestinationProbe {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        self.source = source.cloned();
        self.destination = Some(destination.clone());
    }
}

#[arty::test(workers = 2)]
async fn spawn_at_relocates_payload_to_each_selected_worker_despite_interleaving(cx: Context) {
    let expected_workers = 2;
    let home = cx.thread().id();
    let destinations: Vec<_> = cx.control().workers().map(|worker| worker.id()).collect();
    let tasks: Vec<_> = cx
        .control()
        .workers()
        .map(|worker| {
            drop(cx.scheduler().spawn_anywhere((), |()| async {}));
            cx.scheduler().spawn_at(
                &worker,
                DestinationProbe {
                    source: None,
                    destination: None,
                },
                |probe| {
                    let probe = Rc::new(probe);
                    async move {
                        (
                            probe.source.as_ref().unwrap().id(),
                            probe.destination.as_ref().unwrap().id(),
                            thread::current().id(),
                        )
                    }
                },
            )
        })
        .collect();
    let results = futures::future::join_all(tasks)
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect::<Vec<_>>();
    assert_eq!(results.len(), expected_workers);
    assert!(
        results
            .iter()
            .all(|(source, destination, executed)| *source == home && destination == executed)
    );
    assert_eq!(
        results.iter().map(|(_, destination, _)| *destination).collect::<Vec<_>>(),
        destinations
    );
}
