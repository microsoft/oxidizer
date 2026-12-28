// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Controlled-clock test attribute contracts.

#![cfg(not(miri))]
mod controlled_time {
    use std::time::{Duration, UNIX_EPOCH};

    use arty as renamed_arty;
    use arty::task::Context;
    use arty::time::ClockControl;
    use futures::FutureExt;

    #[arty::test]
    async fn controlled_test_defaults_to_one_worker(cx: Context, _control: ClockControl) {
        let tasks: Vec<_> = cx
            .control()
            .workers()
            .map(|worker| cx.scheduler().spawn_at(&worker, (), |()| async { std::thread::current().id() }))
            .collect();
        assert_eq!(tasks.len(), 1);
        for task in tasks {
            assert_eq!(task.await.unwrap(), cx.thread().id());
        }
    }

    trait TestTypes {
        type Context;
        type Control;
    }

    struct Types;

    impl TestTypes for Types {
        type Context = arty::task::Context;
        type Control = ClockControl;
    }

    #[arty::test]
    async fn clock_starts_frozen(cx: Context, control: ClockControl) {
        assert_eq!(cx.clock().system_time(), UNIX_EPOCH);
        let before = cx.clock().instant();
        assert_eq!(cx.clock().instant(), before);
        control.advance(Duration::from_secs(42));
        assert_eq!(cx.clock().system_time(), UNIX_EPOCH + Duration::from_secs(42));
    }

    #[arty::test]
    async fn manual_advance_wakes_only_due_timers(cx: Context, control: ClockControl) {
        assert_eq!(cx.clock().system_time(), UNIX_EPOCH);
        let mut delay = std::pin::pin!(cx.clock().delay(Duration::from_secs(10)));
        assert!(delay.as_mut().now_or_never().is_none());

        control.advance(Duration::from_secs(9));
        assert!(delay.as_mut().now_or_never().is_none());
        control.advance(Duration::from_secs(1));
        assert!(delay.as_mut().now_or_never().is_some());
    }

    #[renamed_arty::test(workers = 1)]
    async fn aliases_and_eager_advancement(cx: <Types as TestTypes>::Context, control: <Types as TestTypes>::Control) {
        let control = control.auto_advance_timers(true);
        let watch = cx.clock().stopwatch();
        cx.clock().delay(Duration::from_secs(30)).await;
        assert_eq!(watch.elapsed(), Duration::from_secs(30));

        control.advance(Duration::from_secs(5));
        assert_eq!(watch.elapsed(), Duration::from_secs(35));
    }

    #[arty::test]
    async fn child_uses_the_same_control(cx: Context, control: ClockControl) {
        let child_control = control.clone();
        let now = cx
            .scheduler()
            .spawn(async move |child| {
                child_control.advance(Duration::from_secs(7));
                child.clock().system_time()
            })
            .await
            .unwrap();
        assert_eq!(now, UNIX_EPOCH + Duration::from_secs(7));
        assert_eq!(cx.clock().system_time(), now);
        assert_eq!(control.to_clock().system_time(), now);
    }

    #[test]
    fn each_test_gets_a_fresh_clock() {
        clock_starts_frozen();
        manual_advance_wakes_only_due_timers();
    }

    #[arty::test]
    #[should_panic(expected = "controlled test panic")]
    async fn controlled_test_preserves_panic_payload(cx: Context, control: ClockControl) {
        control.advance(Duration::from_secs(1));
        assert_eq!(cx.clock().system_time(), UNIX_EPOCH + Duration::from_secs(1));
        panic!("controlled test panic");
    }
}
