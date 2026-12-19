// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Integration tests")]

use ohno::OhnoCore;

#[test]
fn ohno_core_reports_and_formats_its_native_capture_state() {
    const CHILD: &str = "OHNO_BACKTRACE_TEST_CHILD";

    if std::env::var_os(CHILD).is_some() {
        let error = OhnoCore::from("native capture");

        assert!(error.has_backtrace());
        assert_eq!(error.backtrace().status(), std::backtrace::BacktraceStatus::Captured);
        assert!(error.to_string().starts_with("native capture\n\nBacktrace:\n"));
        return;
    }

    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("ohno_core_reports_and_formats_its_native_capture_state")
        .env(CHILD, "1")
        .env("RUST_BACKTRACE", "1")
        .env("RUST_LIB_BACKTRACE", "1")
        .status()
        .unwrap();
    assert!(status.success());
}
