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

#[cfg(all(test, any(target_arch = "x86", target_arch = "x86_64")))]
mod tests {
    use std::panic::catch_unwind;
    use std::thread;

    use super::{without_avx2, without_x86_features};
    use crate::search::{X86_FEAT_AVX2, x86_features};
    #[cfg(target_arch = "x86_64")]
    use crate::xxh3::Avx2Xxh3;

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn direct_hasher_construction_rejects_a_cpu_without_avx2() {
        assert!(without_avx2(Avx2Xxh3::new).is_none());
    }

    #[test]
    fn feature_masks_nest_without_affecting_other_threads() {
        let original = x86_features();
        without_avx2(|| {
            assert_eq!(x86_features(), original & !X86_FEAT_AVX2);
            without_x86_features(u8::MAX, || {
                assert_eq!(x86_features(), 0);
                assert_eq!(thread::spawn(x86_features).join().unwrap(), original);
            });
            assert_eq!(x86_features(), original & !X86_FEAT_AVX2);
        });
        assert_eq!(x86_features(), original);
    }

    #[test]
    fn a_panicking_feature_scope_restores_the_previous_mask() {
        let original = x86_features();
        let failure = catch_unwind(|| {
            without_x86_features(u8::MAX, || {
                assert_eq!(x86_features(), 0);
                panic!("scope exit");
            });
        });
        assert_eq!(failure.unwrap_err().downcast_ref::<&str>(), Some(&"scope exit"));
        assert_eq!(x86_features(), original);
    }
}
