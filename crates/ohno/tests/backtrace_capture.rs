// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Integration tests")]

use ohno::{ErrorExt, OhnoCore};

#[ohno::error]
struct DerivedError;

#[test]
fn ohno_core_reports_and_formats_its_native_capture_state() {
    const CHILD: &str = "OHNO_BACKTRACE_TEST_CHILD";
    const COMPLETION_MARKER: &str = "OHNO_BACKTRACE_TEST_CHILD_COMPLETE";

    if std::env::var_os(CHILD).is_some() {
        let error = OhnoCore::from("native capture");

        assert!(error.has_backtrace());
        assert_eq!(error.backtrace().status(), std::backtrace::BacktraceStatus::Captured);
        assert!(error.to_string().starts_with("native capture\n\nBacktrace:\n"));

        let derived = DerivedError::new();
        assert!(derived.has_backtrace());
        assert_eq!(derived.backtrace().status(), std::backtrace::BacktraceStatus::Captured);
        println!("{COMPLETION_MARKER}");
        return;
    }

    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("ohno_core_reports_and_formats_its_native_capture_state")
        .arg("--nocapture")
        .env(CHILD, "1")
        .env("RUST_BACKTRACE", "1")
        .env("RUST_LIB_BACKTRACE", "1")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains(COMPLETION_MARKER));
}
