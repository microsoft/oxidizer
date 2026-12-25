// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Feature-scoped integration tests.

#![allow(unused_imports, dead_code, reason = "feature suites contain focused moved fixtures")]
#![allow(clippy::unwrap_used, reason = "test code")]
#![allow(
    clippy::assertions_on_result_states,
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_ptr_alignment,
    clippy::clone_on_ref_ptr,
    clippy::collection_is_never_read,
    clippy::empty_drop,
    clippy::items_after_statements,
    clippy::large_stack_arrays,
    clippy::multiple_unsafe_ops_per_block,
    clippy::needless_pass_by_value,
    clippy::ptr_as_ptr,
    clippy::renamed_function_params,
    clippy::undocumented_unsafe_blocks,
    reason = "moved integration-test fixtures preserve focused setup"
)]
use multitude_testing as common;

#[test]
fn std_json_errors_include_captured_backtraces() {
    use std::error::Error as _;

    use multitude::Arena;
    use multitude::de::{DeserializationLimits, JsonEachError, JsonError};

    #[derive(Debug, Eq, PartialEq)]
    struct CallbackFailure;
    impl core::fmt::Display for CallbackFailure {
        fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            formatter.write_str("callback detail")
        }
    }
    impl std::error::Error for CallbackFailure {}

    let source = serde_json::from_str::<u64>("not JSON").unwrap_err();
    let error: JsonEachError<CallbackFailure> = JsonError::from(source).into();
    assert!(error.to_string().contains("Backtrace:"));

    let arena = Arena::new();
    let error = arena
        .deserialize_json_with_limits::<multitude::Box<u64>, _>("invalid", DeserializationLimits::unlimited())
        .unwrap_err();
    let _ = error.backtrace();
    assert!(error.to_string().contains("Backtrace:"));
    assert!(error.source().is_some());
}

mod multitude_serialization {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use allocator_api2::alloc::Allocator;
    use multitude::de::*;
    use multitude::{Arc, Arena, Box, Cow, Rc};
    use multitude_testing::FailingAllocator;
    use serde::Deserialize as _;
    use serde::de::value::*;
    use serde::de::{DeserializeSeed as _, Deserializer, EnumAccess, IntoDeserializer, VariantAccess, Visitor};
    #[test]
    #[cfg_attr(
        miri,
        ignore = "spawns the native test executable and captures a std backtrace that calls readlink, unsupported by Miri isolation; native and cargo careful runs cover this subprocess path"
    )]
    fn limited_json_error_captures_an_enabled_backtrace() {
        const CHILD: &str = "MULTITUDE_BACKTRACE_TEST_CHILD";

        if std::env::var_os(CHILD).is_some() {
            let arena = Arena::new();
            let error = arena
                .deserialize_json_with_limits::<Box<u64>, _>("invalid", DeserializationLimits::unlimited())
                .unwrap_err();
            assert_eq!(error.backtrace().status(), std::backtrace::BacktraceStatus::Captured);
            return;
        }

        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("multitude_serialization::limited_json_error_captures_an_enabled_backtrace")
            .env(CHILD, "1")
            .env("RUST_BACKTRACE", "1")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("running 1 test"));
    }
}
