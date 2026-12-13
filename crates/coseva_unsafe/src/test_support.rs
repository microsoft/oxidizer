// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Scoped CPU-feature overrides for tests.

use core::cell::Cell;

std::thread_local! {
    static DISABLED_X86_FEATURES: Cell<u8> = const { Cell::new(0) };
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(crate) fn disabled_x86_features() -> u8 {
    DISABLED_X86_FEATURES.get()
}

/// Run `run` with `features` disabled on the current thread.
///
/// Use the `X86_FEAT_*` constants from [`crate::search`] to select features.
/// A mask selects features to disable.
/// Nested scopes keep the outer mask. The previous mask is restored even if
/// the callback panics.
pub fn without_x86_features<T>(features: u8, run: impl FnOnce() -> T) -> T {
    struct Restore(u8);

    impl Drop for Restore {
        fn drop(&mut self) {
            DISABLED_X86_FEATURES.set(self.0);
        }
    }

    let disabled = DISABLED_X86_FEATURES.get();
    let _restore = Restore(DISABLED_X86_FEATURES.replace(disabled | features));
    run()
}

/// Run `run` without AVX2 on the current thread.
pub fn without_avx2<T>(run: impl FnOnce() -> T) -> T {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        without_x86_features(crate::search::X86_FEAT_AVX2, run)
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        run()
    }
}
