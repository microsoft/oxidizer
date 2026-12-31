// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! SDK HTTP client workloads hosted on Arty workers.

use std::ops::Add;
use std::sync::atomic::Ordering;

use arty::runtime::Runtime;
use arty::runtime::ThreadPool;
use arty::task::Context as ArtyContext;
use arty::task::JoinHandle;
use arty_tokio::TokioCompatExt as _;
use futures::future::{Either, select};
use futures::stream::{FuturesUnordered, StreamExt};
use ohno::AppError;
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
    reason = "the runner must keep worker creation, readiness, measurement, and shutdown in one ordered scope"
)]
pub(super) fn run_arty(example: impl Example, options: RunOptions) -> Result<Statistics, AppError> {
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
            let client = create_client(&builtins, &options);
            let tasks = options.task_count();
            let mut resource_tracker = ResourceTracker::new(
                tasks,
                options
                    .measure_server
                    .then(|| ServerControl::new(client.clone(), options.uri.clone())),
            );

            let mut handles: Vec<JoinHandle<Result<Statistics, Unaware<AppError>>>> = vec![];

            for task_index in 0..tasks {
                let scenario_cloned = example.clone();

                // The runtime selects a worker for each relocated workload.
                handles.push(builtins.scheduler().spawn_anywhere(
                    (
                        options.clone(),
                        Unaware(scenario_cloned),
                        Unaware(resource_tracker.warmed_up_barrier()),
                        Unaware(resource_tracker.start_barrier()),
                        Unaware(resource_tracker.schedule_started()),
                        Unaware(resource_tracker.warmup_failed()),
                        client.clone(),
                        builtins.clone(),
                        task_index,
                    ),
                    |(
                        options,
                        scenario_cloned,
                        warmed_up_barrier,
                        start_barrier,
                        schedule_started,
                        warmup_failed,
                        client,
                        builtins,
                        task_index,
                    )| async move {
                        let task_client = match options.client_sharing {
                            ClientSharing::PerTask => create_client(&builtins, &options),
                            _ => client,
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
                            .run_warmup(&task_client, &options.uri, options.warmup, &context)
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
                                &options.uri,
                                options.execution_mode,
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

fn create_client(builtins: &ArtyContext, options: &RunOptions) -> HttpClient {
    match options.client {
        crate::ClientType::ArtyWithWinHttp => HttpClient::new_winhttp(builtins, options),
        #[expect(
            clippy::panic,
            reason = "the runner dispatch reaches this function only for the WinHTTP client"
        )]
        _ => panic!("unsupported client type for Arty runner"),
    }
}
