// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Macro errors remain results without generated-code compilation.

use metabench_macros_impl::{benchmark, main};
use quote::quote;

#[test]
fn missing_dependency_errors_name_metabench_without_panicking() {
    let benchmark_error = benchmark(
        quote!(ID, GROUP, "case"),
        quote!(
            fn measured() {}
        ),
    )
    .unwrap_err();
    let main_error = main(quote!(criterion = benches, benchmarks = [ID])).unwrap_err();
    for error in [benchmark_error, main_error] {
        let error = error.to_string();
        assert!(error.contains("`metabench`"), "{error}");
        assert!(error.contains("dependencies"), "{error}");
    }
}

#[test]
fn public_macro_errors_are_results() {
    _ = benchmark(
        quote!(identity = ID, benchmark_name = "b"),
        quote!(
            fn f() {}
        ),
    )
    .unwrap_err();
    _ = main(quote!(criterion = c, benchmarks = [1])).unwrap_err();
    let oversized = std::iter::repeat_n(quote!(x), 129).collect();
    let benchmark_error = benchmark(
        oversized,
        quote!(
            fn f() {}
        ),
    )
    .unwrap_err();
    assert!(benchmark_error.to_string().contains("macro arguments are too complex"));
    let oversized = std::iter::repeat_n(quote!(x), 129).collect();
    let main_error = main(oversized).unwrap_err();
    assert!(main_error.to_string().contains("macro arguments are too complex"));
}
