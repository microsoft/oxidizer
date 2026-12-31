// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::sync::atomic::Ordering;

#[inline]
pub(crate) fn fence(order: Ordering) {
    core::sync::atomic::fence(order);
    #[cfg(test)]
    trace::record(order);
}

#[cfg(test)]
pub(crate) mod trace {
    use core::sync::atomic::Ordering;

    std::thread_local! {
        static EVENTS: std::cell::RefCell<Option<std::vec::Vec<Ordering>>> = const { std::cell::RefCell::new(None) };
    }

    pub(crate) fn record(order: Ordering) {
        let _ = EVENTS.try_with(|events| {
            if let Some(events) = &mut *events.borrow_mut() {
                events.push(order);
            }
        });
    }

    #[derive(Debug)]
    pub(crate) struct Trace {
        thread: std::thread::ThreadId,
    }

    impl Trace {
        pub(crate) fn start() -> Self {
            EVENTS.with_borrow_mut(|events| {
                assert!(events.is_none());
                *events = Some(std::vec::Vec::new());
            });
            Self {
                thread: std::thread::current().id(),
            }
        }

        pub(crate) fn events(&self) -> std::vec::Vec<Ordering> {
            assert_eq!(self.thread, std::thread::current().id());
            EVENTS.with_borrow(|events| events.as_ref().unwrap().clone())
        }
    }

    impl Drop for Trace {
        fn drop(&mut self) {
            EVENTS.with_borrow_mut(|events| *events = None);
        }
    }

    #[test]
    fn view_release_tolerates_destroyed_observer_storage() {
        struct LateView(Option<crate::BytesView>);

        impl Drop for LateView {
            fn drop(&mut self) {
                assert!(EVENTS.try_with(|_| ()).is_err());
                drop(self.0.take());
            }
        }

        std::thread_local! {
            static LATE_VIEW: std::cell::RefCell<Option<LateView>> = const { std::cell::RefCell::new(None) };
        }

        std::thread::spawn(|| {
            LATE_VIEW.with_borrow_mut(|view| {
                *view = Some(LateView(Some(crate::BytesView::from(std::vec![11, 23, 37]))));
            });
            let _trace = Trace::start();
        })
        .join()
        .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use core::sync::atomic::Ordering;

    use super::trace::Trace;
    use crate::{BytesBuf, BytesView};

    #[test]
    fn relaxed_fence_is_rejected() {
        assert!(std::panic::catch_unwind(|| super::fence(Ordering::Relaxed)).is_err());
    }

    #[test]
    fn fence_records_ordering_only_while_trace_is_active() {
        super::fence(Ordering::Acquire);
        let trace = Trace::start();
        super::fence(Ordering::Acquire);
        assert_eq!(trace.events(), vec![Ordering::Acquire]);
    }

    #[test]
    fn cloned_views_acquire_only_on_non_unique_final_drop() {
        for view in [
            BytesView::from(std::vec![11, 23, 37]),
            BytesBuf::from_slice(b"retained").into_view(),
            BytesView::from(bytes::Bytes::from(std::vec![41, 53, 67])),
        ] {
            let other = view.clone();
            let trace = Trace::start();
            // First drop decrements 2 -> 1 (no Acquire fence needed).
            drop(other);
            assert!(trace.events().is_empty());
            // Second drop sees rc == 1 via Acquire load fast path (no extra fence needed).
            drop(view);
            assert!(trace.events().is_empty());
        }
    }
}
