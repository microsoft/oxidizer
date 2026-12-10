// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! SDK HTTP client workloads hosted on Arty workers.

use std::ops::Add;

use arty::runtime::Runtime;
use arty::runtime::ThreadPool;
use arty::task::Context as ArtyContext;
use arty::task::JoinHandle;
use arty_tokio::TokioCompatExt as _;
use ohno::AppError;
use thread_aware::Unaware;

use crate::clients::HttpClient;
use crate::common::{ClientSharing, Statistics};
use crate::examples::Example;
use crate::resources::ResourceTracker;
use crate::runners::RunOptions;
use crate::scheduler::Scheduler;
use crate::server_control::ServerControl;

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
                        client.clone(),
                        builtins.clone(),
                        task_index,
                    ),
                    |(
                        options,
                        scenario_cloned,
                        warmed_up_barrier,
                        start_barrier,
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
                        );

                        scenario_cloned
                            .run_warmup(&task_client, &options.uri, options.warmup, &context)
                            .await?;

                        let statistics = Statistics::default();
                        warmed_up_barrier.wait_async().await;
                        start_barrier.wait_async().await;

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

            resource_tracker
                .transition_from_warmup_to_measured_phase()
                .await?;

            let mut statistics = Statistics::default();

            for handle in handles {
                statistics = statistics.add(handle.await?.map_err(Unaware::into_inner)?);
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
