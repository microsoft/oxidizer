// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::ops::Add;
use std::sync::atomic::Ordering;

use futures::future::{Either, select};
use futures::stream::{FuturesUnordered, StreamExt};
use ohno::AppError;
use tick::Clock;
use tokio::task::JoinHandle;

use crate::clients::HttpClient;
use crate::common::{ClientSharing, Statistics};
use crate::examples::Example;
use crate::resources::ResourceTracker;
use crate::runners::RunOptions;
use crate::scheduler::Scheduler;
use crate::server_control::ServerControl;

#[expect(
    clippy::too_many_lines,
    reason = "the runner must keep worker creation, readiness, measurement, and shutdown in one ordered scope"
)]
pub(super) fn run_tokio(
    example: impl Example,
    options: RunOptions,
) -> Result<Statistics, AppError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(options.workers.get())
        .build()?;

    runtime.block_on(async move {
        let tasks = options.task_count();
        let tasks_per_worker = options.tasks_per_worker();

        let mut handles: Vec<JoinHandle<Result<Statistics, AppError>>> = vec![];

        let clock = Clock::new_tokio();
        let client = HttpClient::new_fetch_tokio(&clock, &options);

        let mut resource_tracker = ResourceTracker::new(
            tasks,
            options
                .measure_server
                .then(|| ServerControl::new(client.clone(), options.uri.clone())),
        );

        for worker_index in 0..options.workers.get() {
            let worker_client = match options.client_sharing {
                ClientSharing::Shared => client.clone(),
                _ => HttpClient::new_fetch_tokio(&clock, &options),
            };

            for concurrency_index in 0..tasks_per_worker {
                let cloned_uri = options.uri.clone();
                let cloned_scenario = example.clone();
                let warmup = options.warmup;
                let execution_mode = options.execution_mode;

                let task_client = match options.client_sharing {
                    ClientSharing::PerTask => HttpClient::new_fetch_tokio(&clock, &options),
                    _ => worker_client.clone(),
                };

                let handle: JoinHandle<Result<Statistics, AppError>> = tokio::spawn({
                    let warmed_up_barrier = resource_tracker.warmed_up_barrier();
                    let start_barrier = resource_tracker.start_barrier();
                    let schedule_started = resource_tracker.schedule_started();
                    let warmup_failed = resource_tracker.warmup_failed();

                    let scheduler = Scheduler::new_tokio(options.task_spawn);
                    let task_index = worker_index * tasks_per_worker + concurrency_index;
                    let context = crate::common::ExampleContext::new(
                        scheduler,
                        clock.clone(),
                        options.arrival_offset(task_index),
                        options.arrival_interval(),
                        schedule_started,
                    );

                    async move {
                        let statistics = Statistics::default();
                        let warmup_result = cloned_scenario
                            .run_warmup(&task_client, &cloned_uri, warmup, &context)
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

                        let statistics = cloned_scenario
                            .run_measured(
                                &task_client,
                                &cloned_uri,
                                execution_mode,
                                &context,
                                statistics,
                            )
                            .await?;

                        Ok(statistics)
                    }
                });

                handles.push(handle);
            }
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
                _ = result??;
                ohno::bail!("a load worker completed before warmup readiness");
            }
            Either::Right((None, _)) => {
                ohno::bail!("all load workers exited before warmup readiness");
            }
        }

        resource_tracker.start_measured_phase(&clock).await?;

        let mut statistics = Statistics::default();

        while let Some(result) = handles.next().await {
            statistics = statistics.add(result??);
        }

        let mut statistics =
            resource_tracker.complete_measured_phase(statistics, options.workers.get());
        resource_tracker.close_server_window().await?;
        statistics.server_report = resource_tracker.take_server_report();

        Ok(statistics)
    })
}
