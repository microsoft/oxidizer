// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Lower-overhead timestamps for coarse stopwatches.

use std::time::Duration;
#[cfg(any(miri, not(any(target_os = "linux", windows))))]
use std::time::Instant;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Timestamp(
    #[cfg(all(any(target_os = "linux", windows), not(miri)))] Duration,
    #[cfg(any(miri, not(any(target_os = "linux", windows))))] Instant,
);

impl Timestamp {
    #[cfg(test)]
    pub(crate) fn for_test(value: Duration) -> Self {
        #[cfg(all(any(target_os = "linux", windows), not(miri)))]
        {
            Self(value)
        }

        #[cfg(any(miri, not(any(target_os = "linux", windows))))]
        {
            let base = Instant::now();
            Self(base.checked_add(value).expect("test timestamp offset must fit the Instant domain"))
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test_pair(start: Duration, end: Duration) -> (Self, Self) {
        #[cfg(all(any(target_os = "linux", windows), not(miri)))]
        {
            (Self(start), Self(end))
        }

        #[cfg(any(miri, not(any(target_os = "linux", windows))))]
        {
            // Sharing one clock reading makes the pair's difference depend
            // only on the supplied offsets. Both offsets must remain
            // representable when added to this reading.
            let base = Instant::now();
            (
                Self(base.checked_add(start).expect("test start offset must fit the Instant domain")),
                Self(base.checked_add(end).expect("test end offset must fit the Instant domain")),
            )
        }
    }

    pub(crate) fn elapsed_since(self, start: Self) -> Duration {
        #[cfg(all(any(target_os = "linux", windows), not(miri)))]
        {
            self.0.saturating_sub(start.0)
        }

        #[cfg(any(miri, not(any(target_os = "linux", windows))))]
        {
            self.0.saturating_duration_since(start.0)
        }
    }
}

#[cfg(all(target_os = "linux", not(miri)))]
fn platform_time() -> Timestamp {
    let mut timestamp = std::mem::MaybeUninit::<libc::timespec>::uninit();

    // SAFETY: `as_mut_ptr` is non-null, aligned, and writable for one `timespec`.
    let result = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_COARSE, timestamp.as_mut_ptr()) };
    assert_eq!(result, 0, "CLOCK_MONOTONIC_COARSE predates Rust's minimum supported Linux kernel");

    // SAFETY: The checked successful return guarantees that `timestamp` was initialized.
    let timestamp = unsafe { timestamp.assume_init() };
    let seconds = u64::try_from(timestamp.tv_sec).expect("CLOCK_MONOTONIC_COARSE seconds are guaranteed to be nonnegative");
    let nanoseconds = u32::try_from(timestamp.tv_nsec).expect("clock_gettime guarantees tv_nsec is between 0 and 999,999,999");

    Timestamp(Duration::new(seconds, nanoseconds))
}

#[cfg(all(windows, not(miri)))]
fn platform_time() -> Timestamp {
    // SAFETY: GetTickCount64 has no safety requirements.
    Timestamp(Duration::from_millis(unsafe {
        windows_sys::Win32::System::SystemInformation::GetTickCount64()
    }))
}

#[must_use]
pub(crate) fn now() -> Timestamp {
    #[cfg(all(any(target_os = "linux", windows), not(miri)))]
    {
        platform_time()
    }

    #[cfg(any(miri, not(any(target_os = "linux", windows))))]
    {
        Timestamp(Instant::now())
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_time_saturates_for_out_of_order_samples() {
        let (earlier, later) = Timestamp::for_test_pair(Duration::from_nanos(10), Duration::from_nanos(15));
        let (later_again, earlier_again) = Timestamp::for_test_pair(Duration::from_nanos(15), Duration::from_nanos(10));

        assert_eq!(later.elapsed_since(earlier), Duration::from_nanos(5));
        assert_eq!(earlier_again.elapsed_since(later_again), Duration::ZERO);
    }
}
