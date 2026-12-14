// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Measures the duration of each async task poll.

use std::task::Poll;

use arty::runtime::hook::{HookFn, TaskObserver, TaskSpawn};
use arty::task::{Context, JoinError};
use tick::Stopwatch;

struct MeasurePoll(Stopwatch);

impl TaskObserver for MeasurePoll {
    fn poll_start(&mut self) {
        self.0.restart();
    }

    fn poll_end(&mut self, _outcome: Poll<()>) {
        println!("task poll duration: {:?}", self.0.elapsed());
    }
}

#[arty::main]
async fn main(cx: Context) -> Result<(), JoinError> {
    cx.control().on(HookFn::<TaskSpawn, _>::new(cx.clock().clone(), |event, clock| {
        event.observe_with(clock.stopwatch(), MeasurePoll);
        Ok(())
    }));

    cx.scheduler().spawn(async |_| {}).await
}
