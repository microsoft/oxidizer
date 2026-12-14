// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::time::{Duration, Instant};

use futures::future::{Either, select};
use futures::stream::{FuturesUnordered, StreamExt};
use ohno::AppError;

use crate::clients::HttpClient;
use crate::common::{ExampleContext, Statistics};
use crate::examples::Example;
use crate::runners::ExecutionMode;
use crate::scheduler::TaskHandle;
use crate::url::Url;

pub(super) async fn run_measured<E: Example>(
    example: &E,
    client: &HttpClient,
    server: &Url,
    execution_mode: ExecutionMode,
    context: &ExampleContext,
    statistics: Statistics,
) -> Result<Statistics, AppError> {
    let url = server.with_path(example.path());
    let config = example.config();

    match context.arrival_interval {
        None => {
            measure_closed_loop::<E>(client, &url, config, execution_mode, context, statistics)
                .await
        }
        Some(interval) => {
            measure_open_loop::<E>(
                client,
                &url,
                config,
                execution_mode,
                context,
                interval,
                statistics,
            )
            .await
        }
    }
}

async fn measure_closed_loop<E: Example>(
    client: &HttpClient,
    url: &Url,
    config: E::Config,
    execution_mode: ExecutionMode,
    context: &ExampleContext,
    mut statistics: Statistics,
) -> Result<Statistics, AppError> {
    let mut controller = ExecutionController::new(execution_mode);

    while controller.should_continue() {
        let started = Instant::now();

        let result = context
            .scheduler
            .spawn(E::run(
                client.clone(),
                config.clone(),
                url.clone(),
                context.clone(),
            ))
            .await?;

        match result {
            Ok(()) => {
                statistics.success += 1;
                // Task creation is part of the configured workload in frequent-spawn mode.
                statistics.latency.record(started.elapsed());
            }
            Err(_) => statistics.failure += 1,
        }

        statistics.total += 1;
        controller.increment_request();
    }

    statistics.actual_duration = controller.elapsed();
    Ok(statistics)
}

async fn measure_open_loop<E: Example>(
    client: &HttpClient,
    url: &Url,
    config: E::Config,
    execution_mode: ExecutionMode,
    context: &ExampleContext,
    interval: Duration,
    mut statistics: Statistics,
) -> Result<Statistics, AppError> {
    let schedule_started = *context
        .schedule_started
        .get()
        .expect("the runner publishes the schedule epoch before measured work starts");
    let first_due = first_arrival(context);
    let mut in_flight = FuturesUnordered::new();
    let mut issued: u32 = 0;

    loop {
        // Deriving each due instant from the start prevents one delayed poll from shifting the
        // remainder of the offered schedule.
        let due = first_due + interval.saturating_mul(issued);

        if !arrival_is_within_window(execution_mode, schedule_started, due, issued) {
            break;
        }

        wait_until_or_record_completion(&context.clock, due, &mut in_flight, &mut statistics)
            .await?;

        let request = {
            let client = client.clone();
            let config = config.clone();
            let url = url.clone();
            let context = context.clone();

            context.clone().scheduler.spawn_detached(async move {
                let outcome = E::run(client, config, url, context.clone()).await;

                (
                    outcome.is_ok(),
                    context.clock.instant().saturating_duration_since(due),
                )
            })
        };

        in_flight.push(request);
        issued = issued.saturating_add(1);
    }

    while let Some(outcome) = in_flight.next().await {
        record_request(&mut statistics, outcome?);
    }

    statistics.actual_duration = context
        .clock
        .instant()
        .saturating_duration_since(schedule_started);

    Ok(statistics)
}

fn first_arrival(context: &ExampleContext) -> Instant {
    *context
        .schedule_started
        .get()
        .expect("the runner publishes the schedule epoch before measured work starts")
        + context.arrival_offset
}

pub(super) async fn run_warmup<E: Example>(
    example: &E,
    client: &HttpClient,
    server: &Url,
    target_duration: Duration,
    context: &ExampleContext,
) -> Result<(), AppError> {
    let warmup_start = Instant::now();
    let url = server.with_path(example.path());
    let config = example.config();

    while warmup_start.elapsed() < target_duration {
        // Measured requests report any persistent warmup error.
        _ = context
            .scheduler
            .spawn(E::run(
                client.clone(),
                config.clone(),
                url.clone(),
                context.clone(),
            ))
            .await?;
    }

    Ok(())
}

fn arrival_is_within_window(
    execution_mode: ExecutionMode,
    schedule_started: Instant,
    due: Instant,
    issued: u32,
) -> bool {
    match execution_mode {
        ExecutionMode::Duration(duration) => {
            due.saturating_duration_since(schedule_started) < duration
        }
        ExecutionMode::RequestsPerTask(max_requests) => {
            usize::try_from(issued).expect("u32 fits in usize on supported targets") < max_requests
        }
    }
}

type RequestOutcome = (bool, Duration);

fn record_request(statistics: &mut Statistics, (succeeded, latency): RequestOutcome) {
    if succeeded {
        statistics.success += 1;
        statistics.latency.record(latency);
    } else {
        statistics.failure += 1;
    }

    statistics.total += 1;
}

async fn wait_until_or_record_completion(
    clock: &tick::Clock,
    due: Instant,
    in_flight: &mut FuturesUnordered<TaskHandle<RequestOutcome>>,
    statistics: &mut Statistics,
) -> Result<(), AppError> {
    while clock.instant() < due {
        if in_flight.is_empty() {
            wait_until(clock, due).await;
            return Ok(());
        }

        let delay = clock.delay(due.saturating_duration_since(clock.instant()));
        let completion = in_flight.next();
        futures::pin_mut!(delay, completion);

        match select(delay, completion).await {
            Either::Left(_) => return Ok(()),
            Either::Right((Some(outcome), _)) => record_request(statistics, outcome?),
            Either::Right((None, _)) => {}
        }
    }
    Ok(())
}

async fn wait_until(clock: &tick::Clock, due: Instant) {
    clock
        .delay(due.saturating_duration_since(clock.instant()))
        .await;
}

struct ExecutionController {
    mode: ExecutionMode,
    start_time: Instant,
    request_count: usize,
}

impl ExecutionController {
    fn new(mode: ExecutionMode) -> Self {
        Self {
            mode,
            start_time: Instant::now(),
            request_count: 0,
        }
    }

    fn should_continue(&self) -> bool {
        match self.mode {
            ExecutionMode::Duration(duration) => self.start_time.elapsed() < duration,
            ExecutionMode::RequestsPerTask(max_requests) => self.request_count < max_requests,
        }
    }

    fn increment_request(&mut self) {
        self.request_count += 1;
    }

    fn elapsed(&self) -> Duration {
        self.start_time.elapsed()
    }
}

#[cfg(test)]
mod tests {
    use std::future::pending;
    use std::pin::pin;

    use future_assert::FutureTestExt;
    use futures::channel::oneshot;
    use performables::arc::Arc;
    use tick::ClockControl;

    use super::*;

    #[test]
    fn arrivals_at_or_after_a_duration_deadline_are_not_issued() {
        let started = Instant::now();
        let duration = ExecutionMode::Duration(Duration::from_secs(10));

        assert!(arrival_is_within_window(
            duration,
            started,
            started + Duration::from_secs(9),
            0,
        ));
        assert!(!arrival_is_within_window(
            duration,
            started,
            started + Duration::from_secs(10),
            0,
        ));
    }

    #[test]
    fn overdue_arrivals_due_before_the_deadline_are_still_issued() {
        let started = Instant::now().checked_sub(Duration::from_secs(20)).unwrap();
        let duration = ExecutionMode::Duration(Duration::from_secs(10));
        let overdue_due_time = started + Duration::from_secs(9);

        assert!(arrival_is_within_window(
            duration,
            started,
            overdue_due_time,
            0,
        ));
    }

    #[test]
    fn delayed_workers_keep_the_shared_open_loop_epoch() {
        let control = ClockControl::new();
        let clock = control.to_clock();
        let schedule_started = Arc::new(std::sync::OnceLock::new());
        let epoch = clock.instant();
        schedule_started.set(epoch).unwrap();
        let first = ExampleContext::new(
            crate::scheduler::Scheduler::new_tokio(crate::common::TaskSpawn::Limited),
            clock.clone(),
            Duration::from_millis(10),
            Some(Duration::from_millis(20)),
            Arc::clone(&schedule_started),
        );
        let second = ExampleContext::new(
            crate::scheduler::Scheduler::new_tokio(crate::common::TaskSpawn::Limited),
            clock,
            Duration::from_millis(20),
            Some(Duration::from_millis(20)),
            Arc::clone(&schedule_started),
        );

        control.advance(Duration::from_secs(1));

        assert_eq!(first_arrival(&first), epoch + Duration::from_millis(10));
        assert_eq!(first_arrival(&second), epoch + Duration::from_millis(20));
    }

    #[test]
    fn completed_requests_are_retired_before_the_next_arrival() {
        let control = ClockControl::new();
        let clock = control.to_clock();
        let due = clock.instant() + Duration::from_millis(10);
        let mut in_flight: FuturesUnordered<TaskHandle<RequestOutcome>> = FuturesUnordered::new();
        in_flight.push(Box::pin(async { Ok((true, Duration::from_millis(1))) }));
        let mut statistics = Statistics::default();

        {
            let mut wait = pin!(wait_until_or_record_completion(
                &clock,
                due,
                &mut in_flight,
                &mut statistics,
            ));

            wait.as_mut().unwrap_pending();
            control.advance(Duration::from_millis(9));
            wait.as_mut().unwrap_pending();
            control.advance(Duration::from_millis(1));
            wait.unwrap_ready().unwrap();
        }

        assert!(in_flight.is_empty());
        assert_eq!(statistics.total, 1);
        assert_eq!(statistics.success, 1);
    }

    #[test]
    fn a_request_completing_during_the_wait_does_not_issue_an_early_arrival() {
        let control = ClockControl::new();
        let clock = control.to_clock();
        let due = clock.instant() + Duration::from_millis(10);
        let (sender, receiver) = oneshot::channel();
        let mut in_flight: FuturesUnordered<TaskHandle<RequestOutcome>> = FuturesUnordered::new();
        in_flight.push(Box::pin(async move { Ok(receiver.await.unwrap()) }));
        let mut statistics = Statistics::default();

        {
            let mut wait = pin!(wait_until_or_record_completion(
                &clock,
                due,
                &mut in_flight,
                &mut statistics,
            ));

            wait.as_mut().unwrap_pending();
            control.advance(Duration::from_millis(3));
            sender.send((true, Duration::from_millis(3))).unwrap();
            wait.as_mut().unwrap_pending();
            control.advance(Duration::from_millis(6));
            wait.as_mut().unwrap_pending();
            control.advance(Duration::from_millis(1));
            wait.unwrap_ready().unwrap();
        }

        assert!(in_flight.is_empty());
        assert_eq!(statistics.total, 1);
        assert_eq!(statistics.success, 1);
    }

    #[test]
    fn pending_requests_do_not_delay_the_next_arrival() {
        let control = ClockControl::new();
        let clock = control.to_clock();
        let due = clock.instant() + Duration::from_millis(10);
        let mut in_flight: FuturesUnordered<TaskHandle<RequestOutcome>> = FuturesUnordered::new();
        in_flight.push(Box::pin(pending()));
        let mut statistics = Statistics::default();

        {
            let mut wait = pin!(wait_until_or_record_completion(
                &clock,
                due,
                &mut in_flight,
                &mut statistics,
            ));

            wait.as_mut().unwrap_pending();
            control.advance(Duration::from_millis(9));
            wait.as_mut().unwrap_pending();
            control.advance(Duration::from_millis(1));
            wait.unwrap_ready().unwrap();
        }

        assert_eq!(in_flight.len(), 1);
        assert_eq!(statistics.total, 0);
    }

    #[test]
    fn no_in_flight_requests_still_waits_until_the_next_arrival() {
        let control = ClockControl::new();
        let clock = control.to_clock();
        let due = clock.instant() + Duration::from_millis(10);
        let mut in_flight = FuturesUnordered::new();
        let mut statistics = Statistics::default();

        {
            let mut wait = pin!(wait_until_or_record_completion(
                &clock,
                due,
                &mut in_flight,
                &mut statistics,
            ));

            wait.as_mut().unwrap_pending();
            control.advance(Duration::from_millis(9));
            wait.as_mut().unwrap_pending();
            control.advance(Duration::from_millis(1));
            wait.unwrap_ready().unwrap();
        }

        assert!(in_flight.is_empty());
        assert_eq!(statistics.total, 0);
    }
}
