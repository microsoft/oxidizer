// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Worker clocks advance timers and remain usable after relocation.

#![cfg(all(feature = "rt", feature = "macros"))]

use std::time::Duration;

use arty::task::Context;
use tick::FutureExt;

const TIMER_COUNT: usize = 8;

#[arty::test]
async fn many_timers_with_relocation_ensure_advanced(context: Context) {
    let scheduler = context.scheduler();
    // Make sure that each relocated task keeps access to the runtime clock.
    let handles: Vec<_> = (0..TIMER_COUNT)
        .map(|_| {
            scheduler.spawn_anywhere(context.clone(), move |context| async move {
                println!("delay(pending) - clock: {:?}, thread: {:?}", context.clock(), context.thread());

                let watch = context.clock().stopwatch();
                context.clock().delay(Duration::from_millis(50)).await;

                println!("delay(done) - clock: {:?}, thread: {:?}", context.clock(), context.thread());

                assert!(watch.elapsed().as_millis() >= 50);
            })
        })
        .collect();

    for handle in handles {
        handle.timeout(context.clock(), Duration::from_secs(10)).await.unwrap().unwrap();
    }
}

#[arty::test]
async fn many_timers_ensure_advanced(context: Context) {
    let handles: Vec<_> = (0..TIMER_COUNT)
        .map(|_| {
            context
                .scheduler()
                .spawn_anywhere(context.clone(), |context| context.clock().delay(Duration::from_millis(1)))
        })
        .collect();

    for handle in handles {
        handle.await.unwrap();
    }
}

#[arty::test]
async fn timer_with_relocated_context(context: Context) {
    context
        .scheduler()
        .spawn_anywhere(context.clone(), |context| context.clock().delay(Duration::from_millis(10)))
        .await
        .unwrap();
}
