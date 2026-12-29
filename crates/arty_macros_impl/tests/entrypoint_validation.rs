// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! In-process entry-point expansion contracts.

#![expect(clippy::unwrap_used, reason = "test fixture failures use unwrap for concise backtraces")]

use arty_macros_impl::{main, test};
use quote::quote;

fn assert_compile_error(output: proc_macro2::TokenStream, expected_token: &str) {
    let file: syn::File = syn::parse2(output).unwrap();
    let diagnostic = file
        .items
        .iter()
        .find_map(|item| match item {
            syn::Item::Macro(item) if item.mac.path.segments.last().unwrap().ident == "compile_error" => Some(item),
            _ => None,
        })
        .unwrap();

    let message: syn::LitStr = syn::parse2(diagnostic.mac.tokens.clone()).unwrap();
    assert!(message.value().contains(expected_token));
}

#[test]
fn controlled_clock_forces_builder() {
    let output = test(
        quote!(),
        quote!(
            async fn example(cx: arty::task::Context, clock: arty::runtime::ClockControl) {}
        ),
    );
    syn::parse2::<syn::File>(output.clone()).unwrap();
    let text = output.to_string();
    for expected in [
        quote!(::arty::runtime::Runtime::builder()),
        quote!(.clock(::core::clone::Clone::clone(&__arty_clock_control))),
    ] {
        assert!(text.contains(&expected.to_string()), "{expected}");
    }
    assert!(!text.contains(&quote!(.monitor(::arty::runtime::policy::MonitorPolicy::disabled())).to_string()));
    assert!(!text.contains(&quote!(Runtime::new()).to_string()));
}

#[test]
fn extra_test_arguments_report_compile_errors() {
    // Each fragment uniquely identifies one macro-owned validation branch.
    for (input, expected_token) in [
        (
            quote!(
                async fn example(cx: Context, (clock,): Clock) {}
            ),
            "have an identifier",
        ),
        (
            quote!(
                async fn example(cx: Context, r#cx: Clock) {}
            ),
            "distinct",
        ),
        (
            quote!(
                async fn example(cx: Context, clock: Clock, third: Clock) {}
            ),
            "unexpected arguments",
        ),
    ] {
        assert_compile_error(test(quote!(), input), expected_token);
    }
    let output = main(
        quote!(),
        quote!(
            async fn example(cx: Context, clock: Clock) {}
        ),
    );
    assert_compile_error(output, "unexpected arguments");
}
