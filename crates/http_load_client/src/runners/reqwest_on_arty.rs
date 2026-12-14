// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Reqwest workloads hosted on Arty workers.

use std::ops::Add;
use std::sync::atomic::Ordering;

use arty::runtime::ThreadPool;
use arty::task::Context as ArtyContext;
use ohno::AppError;

use arty::runtime::Runtime;
use arty::task::JoinHandle;
use arty_tokio::TokioCompatExt as _;
use futures::future::{Either, select};
use futures::stream::{FuturesUnordered, StreamExt};
use performables::arc::{Arc, PerThread};
use thread_aware::Unaware;

use crate::clients::HttpClient;
use crate::common::{ClientSharing, Statistics};
use crate::examples::Example;
use crate::resources::ResourceTracker;
use crate::runners::RunOptions;
use crate::scheduler::Scheduler;
use crate::server_control::ServerControl;

#[expect(
    clippy::too_many_lines,
    reason = "the runner must keep client initialization, readiness, measurement, and shutdown in one ordered scope"
)]
pub(super) fn run_reqwest_on_arty(
    example: impl Example,
    options: RunOptions,
) -> Result<Statistics, AppError> {
    let tokio = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(options.workers.get())
        .enable_all()
        .build()?;
    let runtime: Runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(options.workers.get()))
        .tokio_compat_with(tokio)
        .build()?;

    {
        let result = runtime.scheduler().block_on(move |builtins| async move {
            let clients = initialize_clients(&builtins, &options).await?;
            let tasks = options.task_count();
            let mut resource_tracker = ResourceTracker::new(
                tasks,
                options
                    .measure_server
                    .then(|| ServerControl::new((*clients).clone(), options.uri.clone())),
            );

            let mut handles: Vec<JoinHandle<Result<Statistics, Unaware<AppError>>>> = vec![];

            for task_index in 0..tasks {
                let uri_cloned = options.uri.clone();
                let scenario_cloned = example.clone();
                let warmup = options.warmup;
                let execution_mode = options.execution_mode;

                // The runtime selects a worker for each relocated workload.
                handles.push(builtins.scheduler().spawn_anywhere(
                    (
                        Unaware(uri_cloned),
                        Unaware(scenario_cloned),
                        warmup,
                        Unaware(execution_mode),
                        Unaware(resource_tracker.warmed_up_barrier()),
                        Unaware(resource_tracker.start_barrier()),
                        Unaware(resource_tracker.schedule_started()),
                        Unaware(resource_tracker.warmup_failed()),
                        clients.clone(),
                        builtins.clone(),
                        Unaware(options.clone()),
                        task_index,
                    ),
                    |(
                        uri_cloned,
                        scenario_cloned,
                        warmup,
                        execution_mode,
                        warmed_up_barrier,
                        start_barrier,
                        schedule_started,
                        warmup_failed,
                        clients,
                        builtins,
                        options,
                        task_index,
                    )| async move {
                        let task_client = match options.client_sharing {
                            ClientSharing::PerTask => {
                                HttpClient::new_reqwest_arty(&builtins, &options)
                            }
                            _ => (*clients).clone(),
                        };

                        let scheduler =
                            Scheduler::new_arty(builtins.scheduler().clone(), options.task_spawn);
                        let context = crate::common::ExampleContext::new(
                            scheduler,
                            builtins.clock().clone(),
                            options.arrival_offset(task_index),
                            options.arrival_interval(),
                            schedule_started.into_inner(),
                        );

                        let statistics = Statistics::default();
                        let warmup_result = scenario_cloned
                            .run_warmup(&task_client, &uri_cloned, warmup, &context)
                            .await;
                        if warmup_result.is_err() {
                            warmup_failed.store(true, Ordering::Release);
                        }

                        warmed_up_barrier.wait_async().await;
                        start_barrier.wait_async().await;
                        warmup_result?;

                        if warmup_failed.load(Ordering::Acquire) {
                            return Ok(statistics);
                        }

                        let statistics = scenario_cloned
                            .run_measured(
                                &task_client,
                                &uri_cloned,
                                *execution_mode,
                                &context,
                                statistics,
                            )
                            .await?;

                        Ok(statistics)
                    },
                ));
            }

            let mut handles: FuturesUnordered<_> = handles.into_iter().collect();
            let warmed_up_barrier = resource_tracker.warmed_up_barrier();
            match select(
                Box::pin(async move { warmed_up_barrier.wait_async().await }),
                handles.next(),
            )
            .await
            {
                Either::Left(_) => {}
                Either::Right((Some(result), _)) => {
                    _ = result?.map_err(Unaware::into_inner)?;
                    ohno::bail!("a load worker completed before warmup readiness");
                }
                Either::Right((None, _)) => {
                    ohno::bail!("all load workers exited before warmup readiness");
                }
            }

            resource_tracker
                .start_measured_phase(builtins.clock())
                .await?;

            let mut statistics = Statistics::default();

            while let Some(result) = handles.next().await {
                statistics = statistics.add(result?.map_err(Unaware::into_inner)?);
            }

            let mut statistics =
                resource_tracker.complete_measured_phase(statistics, options.workers.get());
            resource_tracker.close_server_window().await?;
            statistics.server_report = resource_tracker.take_server_report();

            Ok(statistics)
        });
        let shutdown = runtime.stop();
        shutdown?;
        result?
    }
}

async fn initialize_clients(
    builtins: &ArtyContext,
    options: &RunOptions,
) -> Result<Arc<HttpClient, PerThread>, AppError> {
    let joins = {
        let context = builtins.clone();
        let data = (builtins.clone(), Unaware(options.clone()));
        context
            .control()
            .workers()
            .map(|destination| {
                context.scheduler().spawn_at(
                    &destination,
                    data.clone(),
                    |(builtins, options)| async move {
                        (
                            builtins.thread().clone(),
                            // This shared slot retains the client materialized for this worker.
                            // PerThread selects the slot later; returning it must not relocate it.
                            Unaware(Arc::new(HttpClient::new_reqwest_arty(&builtins, &options))),
                        )
                    },
                )
            })
            .collect::<Vec<_>>()
    };

    let mut clients = Vec::with_capacity(joins.len());
    for join in joins {
        let (thread, client) = join.await?;
        clients.push((thread, client.into_inner()));
    }

    Ok(
        Arc::<_, PerThread>::try_from_values(builtins.thread(), clients)
            .expect("each runtime worker initializes a client exactly once"),
    )
}
