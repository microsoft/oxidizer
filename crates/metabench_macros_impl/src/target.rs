// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::HashSet;

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Error, Expr, ExprLit, Ident, Lit, LitBool, MetaNameValue, Path, Result, Token, braced, bracketed, parse2, token};

use crate::shared::{metabench_path, native_ident, parse_ident_value, reject_if_too_complex, support_ident};

fn expect_field(input: ParseStream<'_>, expected: &str) -> Result<()> {
    let field = input.parse::<Ident>()?;
    if field == expected {
        Ok(())
    } else {
        Err(Error::new_spanned(field, format!("expected `{expected}`")))
    }
}

fn next_field_is(input: ParseStream<'_>, expected: &str) -> bool {
    input.fork().parse::<Ident>().is_ok_and(|field| field == expected)
}

struct Target {
    criterion: CriterionRegistration,
    native_options: TokenStream2,
    groups: Vec<Group>,
    allocator: Option<Path>,
}

enum CriterionRegistration {
    Default(Path),
    Configured(TokenStream2),
}

struct Group {
    name: Ident,
    benchmarks: Punctuated<Ident, Token![,]>,
    config: Option<Expr>,
    compare_by_id: Option<LitBool>,
    max_parallel: Option<Expr>,
    setup: Option<Expr>,
    teardown: Option<Expr>,
}

impl Group {
    fn simple(benchmark: Ident) -> Self {
        let mut benchmarks = Punctuated::new();
        benchmarks.push(benchmark.clone());
        Self {
            name: benchmark,
            benchmarks,
            config: None,
            compare_by_id: None,
            max_parallel: None,
            setup: None,
            teardown: None,
        }
    }
}

impl Parse for Group {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let name = input.parse()?;
        let content;
        braced!(content in input);
        let fields = Punctuated::<MetaNameValue, Token![,]>::parse_terminated(&content)?;
        let mut benchmarks = None;
        let mut config = None;
        let mut compare_by_id = None;
        let mut max_parallel = None;
        let mut setup = None;
        let mut teardown = None;

        for field in fields {
            if field.path.is_ident("benchmarks") {
                if benchmarks.is_some() {
                    return Err(Error::new_spanned(field, "`benchmarks` may only be specified once"));
                }
                let Expr::Array(array) = field.value else {
                    return Err(Error::new_spanned(field.value, "`benchmarks` must be an array of identity names"));
                };
                let mut identities = Punctuated::new();
                for element in &array.elems {
                    identities.push(parse_ident_value(element, "benchmark identity")?);
                }
                if identities.is_empty() {
                    return Err(Error::new_spanned(array, "a group must contain at least one benchmark"));
                }
                benchmarks = Some(identities);
            } else if field.path.is_ident("gungraun_config") {
                set_once(&mut config, field.value, &field.path)?;
            } else if field.path.is_ident("gungraun_compare_by_id") {
                let Expr::Lit(ExprLit { lit: Lit::Bool(value), .. }) = field.value else {
                    return Err(Error::new_spanned(
                        field.value,
                        "`gungraun_compare_by_id` must be a boolean literal",
                    ));
                };
                set_once(&mut compare_by_id, value, &field.path)?;
            } else if field.path.is_ident("gungraun_max_parallel") {
                set_once(&mut max_parallel, field.value, &field.path)?;
            } else if field.path.is_ident("gungraun_setup") {
                set_once(&mut setup, field.value, &field.path)?;
            } else if field.path.is_ident("gungraun_teardown") {
                set_once(&mut teardown, field.value, &field.path)?;
            } else {
                return Err(Error::new_spanned(field.path, "unsupported group option"));
            }
        }

        Ok(Self {
            name,
            benchmarks: benchmarks.ok_or_else(|| content.error("missing `benchmarks`"))?,
            config,
            compare_by_id,
            max_parallel,
            setup,
            teardown,
        })
    }
}

fn set_once<T>(slot: &mut Option<T>, value: T, path: &Path) -> Result<()> {
    if slot.replace(value).is_some() {
        Err(Error::new_spanned(path, "group option may only be specified once"))
    } else {
        Ok(())
    }
}

impl Parse for Target {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        expect_field(input, "criterion")?;
        input.parse::<Token![=]>()?;
        let criterion = if input.peek(token::Brace) {
            let configured;
            braced!(configured in input);
            // #[gamma::skip(try.propagate_to_unwrap, reason = "parsing all remaining balanced tokens as TokenStream2 is infallible")]
            CriterionRegistration::Configured(configured.parse()?)
        } else {
            CriterionRegistration::Default(input.parse()?)
        };
        input.parse::<Token![,]>()?;

        let native_options = if next_field_is(input, "gungraun") {
            // #[gamma::skip(try.propagate_to_unwrap, reason = "next_field_is verified the same identifier on a fork without consuming input")]
            expect_field(input, "gungraun")?;
            input.parse::<Token![=]>()?;
            let native_options;
            braced!(native_options in input);
            input.parse::<Token![,]>()?;
            // #[gamma::skip(try.propagate_to_unwrap, reason = "parsing all remaining balanced tokens as TokenStream2 is infallible")]
            native_options.parse()?
        } else {
            TokenStream2::new()
        };

        let groups: Vec<Group> = if next_field_is(input, "benchmarks") {
            // #[gamma::skip(try.propagate_to_unwrap, reason = "next_field_is verified the same identifier on a fork without consuming input")]
            expect_field(input, "benchmarks")?;
            input.parse::<Token![=]>()?;
            let benchmarks;
            bracketed!(benchmarks in input);
            let benchmarks = Punctuated::<Ident, Token![,]>::parse_terminated(&benchmarks)?;
            if benchmarks.is_empty() {
                return Err(input.error("a target must contain at least one benchmark"));
            }
            benchmarks.into_iter().map(Group::simple).collect()
        } else {
            if next_field_is(input, "allocator") {
                return Err(input.error("`allocator` must follow `benchmarks` or `groups` in metabench::main!"));
            }
            expect_field(input, "groups")?;
            input.parse::<Token![=]>()?;
            let groups;
            braced!(groups in input);
            let groups = Punctuated::<Group, Token![,]>::parse_terminated(&groups)?;
            if groups.is_empty() {
                return Err(input.error("a target must contain at least one group"));
            }
            groups.into_iter().collect()
        };
        let mut seen_groups = HashSet::new();
        let mut seen_benchmarks = HashSet::new();
        for group in &groups {
            if !seen_groups.insert(group.name.to_string()) {
                return Err(Error::new_spanned(&group.name, "a group may only be declared once"));
            }
            for benchmark in &group.benchmarks {
                if !seen_benchmarks.insert(benchmark.to_string()) {
                    return Err(Error::new_spanned(benchmark, "a benchmark identity may only belong to one group"));
                }
            }
        }

        let allocator = if input.peek(Token![,]) {
            // #[gamma::skip(try.propagate_to_unwrap, reason = "peek verified the next token is a comma; parsing that same token cannot fail")]
            input.parse::<Token![,]>()?;
            if input.is_empty() {
                None
            } else {
                expect_field(input, "allocator")?;
                input.parse::<Token![=]>()?;
                let allocator = Some(input.parse()?);
                if input.peek(Token![,]) {
                    // #[gamma::skip(try.propagate_to_unwrap, reason = "peek verified the next token is a comma; parsing that same token cannot fail")]
                    input.parse::<Token![,]>()?;
                }
                allocator
            }
        } else {
            None
        };
        if !input.is_empty() {
            return Err(input.error("unexpected target option"));
        }

        Ok(Self {
            criterion,
            native_options,
            groups,
            allocator,
        })
    }
}

fn expand_target(target: Target, metabench: &TokenStream2) -> TokenStream2 {
    let Target {
        criterion,
        native_options,
        groups,
        allocator,
    } = target;
    let criterion = match criterion {
        CriterionRegistration::Default(benchmarks) => quote!(#benchmarks),
        CriterionRegistration::Configured(configuration) => quote!({ #configuration }),
    };
    let group_declarations = groups.iter().map(|group| expand_native_group(group, metabench));
    let group_names = groups.iter().map(|group| native_ident("group", &group.name.to_string()));
    let identities = groups.iter().flat_map(|group| {
        let native_group = native_ident("group", &group.name.to_string());
        group
            .benchmarks
            .iter()
            .map(move |identity| quote!(#identity.__in_gungraun_group(stringify!(#native_group))))
    });
    let allocator = allocator.map(|allocator| quote!(, allocator = #allocator));
    let target_key = groups
        .iter()
        .flat_map(|group| std::iter::once(&group.name).chain(group.benchmarks.iter()))
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(":");
    let identities_name = support_ident("identities", &target_key);
    let target_module = support_ident("target", &target_key);
    let probe_groups = groups.iter().map(|group| expand_probe_group(group, metabench));
    let probes_name = support_ident("probes", &target_key);

    quote! {
        #(#group_declarations)*

        const #identities_name: &[#metabench::BenchmarkIdentity] = &[
            #(#identities),*
        ];
        const #probes_name: &[#metabench::__private::ProbeGroup] = &[#(#probe_groups),*];

        mod #target_module {
            use super::*;

            #metabench::__metabench_main!(
                criterion = #criterion,
                gungraun = {
                    #native_options
                    library_benchmark_groups = #(#group_names),*
                },
                identities = #identities_name
                , probes = #probes_name
                #allocator
            );

            pub(super) fn run() {
                main();
            }
        }

        pub(crate) fn main() {
            #target_module::run();
        }
    }
}

fn expand_native_group(group: &Group, metabench: &TokenStream2) -> TokenStream2 {
    let name = &group.name;
    let logical_group = name.to_string();
    let group_name = native_ident("group", &logical_group);
    let raw_group_name = support_ident("unguarded_group", &logical_group);
    let group_module = support_ident("group_module", &logical_group);
    let adapter_names = group
        .benchmarks
        .iter()
        .map(|identity| native_ident("benchmark", &identity.to_string()))
        .collect::<Vec<_>>();
    let adapter_imports = group.benchmarks.iter().zip(&adapter_names).map(|(identity, adapter_name)| {
        let adapter_module = support_ident("native", &identity.to_string());
        let probe_module = support_ident("probe", &identity.to_string());
        // Gungraun only runs on Linux. Other hosts can type-check its registration
        // through the probe adapter without compiling a second perf harness.
        quote! {
            #[cfg(target_os = "linux")]
            use super::#adapter_module::#adapter_name;
            #[cfg(not(target_os = "linux"))]
            use super::#probe_module::#adapter_name;
        }
    });
    let config = group.config.as_ref().map(|value| quote!(config = #value;));
    let compare_by_id = group.compare_by_id.as_ref().map(|value| quote!(compare_by_id = #value;));
    let max_parallel = group.max_parallel.as_ref().map(|value| quote!(max_parallel = #value;));
    let setup = group.setup.as_ref().map(|value| quote!(setup = #value;));
    let teardown = group.teardown.as_ref().map(|value| quote!(teardown = #value;));

    quote! {
        mod #group_module {
            use super::*;
            use #metabench::__private::gungraun;
            #(#adapter_imports)*

            #metabench::__private::gungraun::library_benchmark_group!(
                name = #raw_group_name;
                #config
                #compare_by_id
                #max_parallel
                #setup
                #teardown
                benchmarks = #(#adapter_names),*
            );

            pub mod #group_name {
                pub use super::#raw_group_name::*;

                pub fn __run(
                    mode: #metabench::__private::gungraun::__internal::InternalBenchRunMode,
                    group_index: usize,
                    bench_index: usize,
                    iter_index: ::core::option::Option<usize>,
                ) {
                    #metabench::__private::run_gungraun_perf(mode, || {
                        super::#raw_group_name::__run(mode, group_index, bench_index, iter_index);
                    });
                }
            }
        }

        use #group_module::#group_name;
    }
}

fn expand_probe_group(group: &Group, metabench: &TokenStream2) -> TokenStream2 {
    let native_group = native_ident("group", &group.name.to_string());
    let benchmarks = group.benchmarks.iter().map(|identity| {
        let module = support_ident("probe", &identity.to_string());
        let adapter = native_ident("benchmark", &identity.to_string());
        quote!(#metabench::__private::ProbeBenchmark {
            identity: #identity.__in_gungraun_group(stringify!(#native_group)),
            cases: #module::#adapter::__BENCHES,
        })
    });
    quote!(#metabench::__private::ProbeGroup {
        benchmarks: &[#(#benchmarks),*],
        setup: #native_group::__run_setup,
        teardown: #native_group::__run_teardown,
    })
}

/// Generates private native Gungraun groups and the target entry point.
pub fn main(input: TokenStream2) -> Result<TokenStream2> {
    main_with_resolver(input, metabench_path)
}

fn main_with_resolver(input: TokenStream2, resolve: impl FnOnce() -> Result<TokenStream2>) -> Result<TokenStream2> {
    reject_if_too_complex(&input)?;
    let target = parse2(input)?;
    let metabench = resolve()?;
    Ok(expand_target(target, &metabench))
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use quote::quote;

    use super::{Target, expand_target, main_with_resolver};

    #[test]
    fn multiple_native_group_registrations_preserve_each_exact_group_kind_and_benchmark_association() {
        let output = expand(quote! {
            criterion = c,
            groups = {
                FIRST { benchmarks = [ONE, TWO] },
                SECOND { benchmarks = [THREE] }
            }
        })
        .unwrap();
        for (group, benchmarks) in [("FIRST", &["ONE", "TWO"][..]), ("SECOND", &["THREE"][..])] {
            let native = super::native_ident("group", group);
            for benchmark in benchmarks {
                let expected = format!("{benchmark}.__in_gungraun_group(stringify!({native}))");
                assert_eq!(output.matches(&expected).count(), 2, "{expected}");
                for wrong_kind in ["", "xyzzy"] {
                    let wrong = super::native_ident(wrong_kind, group);
                    assert!(!output.contains(&format!("{benchmark}.__in_gungraun_group(stringify!({wrong}))")));
                }
            }
        }
    }

    #[test]
    fn identity_registration_uses_the_declared_native_group() {
        let output = expand(quote!(criterion = c, groups = { NAMED { benchmarks = [ONE, TWO] } })).unwrap();
        let native_group = super::native_ident("group", "NAMED");
        for identity in ["ONE", "TWO"] {
            assert!(output.contains(&format!("{identity}.__in_gungraun_group(stringify!({native_group}))")));
        }
    }

    fn compact(tokens: &proc_macro2::TokenStream) -> String {
        tokens.to_string().split_whitespace().collect()
    }

    #[test]
    fn target_expansion_uses_resolved_dependency_name() {
        let output = main_with_resolver(quote!(criterion = benches, benchmarks = [ONE]), || Ok(quote!(::renamed_metabench))).unwrap();
        let output = compact(&output);

        assert!(output.contains("::renamed_metabench::BenchmarkIdentity"));
        assert!(!output.contains("::metabench"));
    }

    #[test]
    fn fully_configured_main_with_resolver_uses_only_the_resolved_dependency_name() {
        let output = main_with_resolver(
            quote! {
                criterion = {
                    factory = criterion_factory,
                    benchmarks = criterion_benchmarks,
                    unit = "ns",
                },
                gungraun = {
                    config = gungraun_config();
                    setup = suite_setup();
                    teardown = suite_teardown();
                },
                groups = {
                    WORKLOADS {
                        benchmarks = [ONE],
                        gungraun_config = group_config,
                        gungraun_setup = group_setup(),
                        gungraun_teardown = group_teardown(),
                    },
                },
                allocator = custom_allocator,
            },
            || Ok(quote!(::renamed_metabench)),
        )
        .unwrap();
        let output = compact(&output);

        assert!(output.contains("::renamed_metabench::BenchmarkIdentity"));
        assert!(output.contains("::renamed_metabench::__metabench_main!"));
        assert!(!output.contains("::metabench"));
    }

    fn expand_tokens(input: proc_macro2::TokenStream) -> syn::Result<proc_macro2::TokenStream> {
        syn::parse2::<Target>(input).map(|target| expand_target(target, &quote!(::metabench)))
    }

    fn expand(input: proc_macro2::TokenStream) -> syn::Result<String> {
        expand_tokens(input).map(|tokens| compact(&tokens))
    }

    fn strip_reference(mut expression: &syn::Expr) -> &syn::Expr {
        loop {
            expression = match expression {
                syn::Expr::Reference(reference) => &reference.expr,
                syn::Expr::Paren(paren) => &paren.expr,
                syn::Expr::Group(group) => &group.expr,
                _ => return expression,
            };
        }
    }

    fn field<'a>(value: &'a syn::ExprStruct, name: &str) -> Option<&'a syn::Expr> {
        value
            .fields
            .iter()
            .find_map(|field| matches!(&field.member, syn::Member::Named(member) if member == name).then_some(&field.expr))
    }

    fn struct_items(expression: &syn::Expr) -> impl Iterator<Item = &syn::ExprStruct> {
        let array = match strip_reference(expression) {
            syn::Expr::Array(array) => Some(&array.elems),
            _ => None,
        };
        array
            .into_iter()
            .flatten()
            .filter_map(|expression| match strip_reference(expression) {
                syn::Expr::Struct(value) => Some(value),
                _ => None,
            })
    }

    fn probe_groups(file: &syn::File) -> Vec<&syn::ExprStruct> {
        file.items
            .iter()
            .flat_map(|item| {
                let syn::Item::Const(item) = item else {
                    return Vec::new();
                };
                struct_items(&item.expr)
                    .filter(|value| value.path.segments.last().unwrap().ident == "ProbeGroup")
                    .collect()
            })
            .collect()
    }

    /// Finds macro bodies at every nested module level in an expansion.
    fn macro_tokens(items: &[syn::Item]) -> Vec<&proc_macro2::TokenStream> {
        let mut tokens = Vec::new();
        for item in items {
            match item {
                syn::Item::Macro(item) => tokens.push(&item.mac.tokens),
                syn::Item::Mod(item) => {
                    if let Some((_, items)) = &item.content {
                        tokens.extend(macro_tokens(items));
                    }
                }
                _ => {}
            }
        }
        tokens
    }

    /// Verifies that one probe entry uses the generated items for its benchmark and group.
    fn assert_probe_benchmark(group: &syn::ExprStruct, benchmark: &syn::ExprStruct, identity: &str, group_name: &str) {
        let syn::Expr::MethodCall(identity_call) = strip_reference(field(benchmark, "identity").unwrap()) else {
            panic!("ProbeBenchmark.identity must be a method call");
        };
        assert!(matches!(
            &*identity_call.receiver,
            syn::Expr::Path(path) if path.path.is_ident(identity)
        ));
        assert_eq!(identity_call.method, "__in_gungraun_group");

        let syn::Expr::Path(cases_path) = strip_reference(field(benchmark, "cases").unwrap()) else {
            panic!("ProbeBenchmark.cases must be a generated path");
        };
        let expected_probe = super::support_ident("probe", identity);
        let expected_adapter = super::native_ident("benchmark", identity);
        assert_eq!(
            cases_path
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect::<Vec<_>>(),
            [expected_probe.to_string(), expected_adapter.to_string(), "__BENCHES".to_string()],
            "ProbeBenchmark cases must come from its own benchmark adapter"
        );

        let syn::Expr::Path(setup_path) = strip_reference(field(group, "setup").unwrap()) else {
            panic!("ProbeGroup.setup must be a callback path");
        };
        let syn::Expr::Path(teardown_path) = strip_reference(field(group, "teardown").unwrap()) else {
            panic!("ProbeGroup.teardown must be a callback path");
        };
        let expected_group = super::native_ident("group", group_name);
        assert_eq!(
            setup_path
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect::<Vec<_>>(),
            [expected_group.to_string(), "__run_setup".to_string()]
        );
        assert_eq!(
            teardown_path
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect::<Vec<_>>(),
            [expected_group.to_string(), "__run_teardown".to_string()],
            "ProbeGroup setup and teardown must target the benchmark's generated group"
        );
    }

    /// Verifies the only benchmark in a probe group.
    fn assert_single_probe_group(group: &syn::ExprStruct, identity: &str, group_name: &str) {
        let benchmarks = struct_items(field(group, "benchmarks").unwrap()).collect::<Vec<_>>();
        assert_eq!(benchmarks.len(), 1);
        assert_probe_benchmark(group, benchmarks[0], identity, group_name);
    }

    #[test]
    fn target_group_diagnostics() {
        for (input, expected) in [
            (
                "G { benchmarks = [ID], benchmarks = [OTHER] }",
                "`benchmarks` may only be specified once",
            ),
            ("G { benchmarks = 1 }", "`benchmarks` must be an array of identity names"),
            ("G { benchmarks = [\"ID\"] }", "`benchmark identity` must be a Rust identifier"),
            (
                "G { benchmarks = [a::ID] }",
                "`benchmark identity` must be a single Rust identifier",
            ),
        ] {
            assert_eq!(syn::parse_str::<super::Group>(input).err().unwrap().to_string(), expected);
        }
        for option in [
            "gungraun_config",
            "gungraun_compare_by_id",
            "gungraun_max_parallel",
            "gungraun_teardown",
        ] {
            let input = format!("G {{ benchmarks = [ID], {option} = true, {option} = false }}");
            assert_eq!(
                syn::parse_str::<super::Group>(&input).err().unwrap().to_string(),
                "group option may only be specified once"
            );
        }
        for input in ["", "G { benchmarks = }", "G { benchmarks = [ID, 1] }"] {
            assert!(syn::parse_str::<super::Group>(input).is_err());
        }
        for input in [
            "criterion, benchmarks = [ID]",
            "criterion = , benchmarks = [ID]",
            "criterion = c, gungraun = {} benchmarks = [ID]",
            "criterion = c, gungraun {}, benchmarks = [ID]",
            "criterion = c, benchmarks [ID]",
            "criterion = c, benchmarks = [1]",
            "criterion = c, groups {}",
            "criterion = c, groups = { G {} }",
            "criterion = c, unknown = {}",
            "criterion = c, benchmarks = [ID], allocator",
            "criterion = c, benchmarks = [ID], allocator =",
        ] {
            assert!(syn::parse_str::<Target>(input).is_err(), "{input}");
        }
    }

    #[test]
    fn former_ui_failures_report_contractual_diagnostics() {
        // These macro-entry assertions intentionally preserve the diagnostics
        // that the removed consumer-side Cargo harness checked.
        for (input, expected) in [
            (
                quote!(
                    criterion = criterion_benchmarks,
                    groups = {
                        FIRST { benchmarks = [IDENTITY] },
                        SECOND { benchmarks = [IDENTITY] },
                    },
                ),
                "a benchmark identity may only belong to one group",
            ),
            (
                quote!(
                    criterion = criterion_benchmarks,
                    groups = {
                        GROUP { benchmarks = [FIRST] },
                        GROUP { benchmarks = [SECOND] },
                    },
                ),
                "a group may only be declared once",
            ),
            (
                quote!(
                    criterion = criterion_benchmarks,
                    groups = {
                        GROUP {
                            benchmarks = [IDENTITY],
                            gungraun_setup = first,
                            gungraun_setup = second,
                        },
                    },
                ),
                "group option may only be specified once",
            ),
            (
                quote!(
                    criterion = criterion_benchmarks,
                    groups = {
                        GROUP {
                            benchmarks = [IDENTITY],
                            gungraun_compare_by_id = expression(),
                        },
                    },
                ),
                "`gungraun_compare_by_id` must be a boolean literal",
            ),
            (
                quote!(
                    criterion = criterion_benchmarks,
                    groups = {
                        GROUP {
                            gungraun_setup = setup,
                        },
                    },
                ),
                "missing `benchmarks`",
            ),
            (
                quote!(
                    criterion = criterion_benchmarks,
                    benchmarks = [IDENTITY],
                    groups = {
                        GROUP { benchmarks = [IDENTITY] },
                    },
                ),
                "expected `allocator`",
            ),
            (
                quote!(
                    criterion = criterion_benchmarks,
                    groups = {
                        GROUP {
                            benchmarks = [IDENTITY],
                            unsupported = true,
                        },
                    },
                ),
                "unsupported group option",
            ),
        ] {
            let error = main_with_resolver(input, || Ok(quote!(::metabench))).unwrap_err().to_string();
            assert!(error.contains(expected), "expected diagnostic fragment {expected:?}, got {error:?}");
        }
    }

    #[test]
    fn target_generated_names_and_trailing_comma() {
        let output = expand(quote!(criterion = c, groups = { G { benchmarks = [ONE, TWO] } }, allocator = A,)).unwrap();
        let key = "G:ONE:TWO";
        for (kind, prefix) in [("identities", "const"), ("probes", "const"), ("target", "mod")] {
            let name = super::support_ident(kind, key);
            assert!(output.contains(&format!("{prefix}{name}")), "{kind}");
        }
        let group = super::native_ident("group", "G");
        let module = super::support_ident("group_module", "G");
        assert!(output.contains(&format!("stringify!({group})")));
        assert!(output.contains(&format!("mod{module}")));
        assert!(output.contains("allocator=A"));
    }

    #[test]
    fn simple_and_configured_targets_expand() {
        let simple = expand(quote!(
            criterion = criterion_benches,
            benchmarks = [ONE, TWO],
            allocator = std::alloc::System
        ))
        .unwrap();
        assert!(simple.contains("criterion=criterion_benches"));
        assert!(simple.contains("allocator=std::alloc::System"));
        assert!(simple.contains("ONE.__in_gungraun_group"));
        assert!(simple.contains("TWO.__in_gungraun_group"));
        assert!(simple.contains("ProbeGroup{benchmarks:&["));
        let parsed: syn::File = syn::parse2(
            expand_tokens(quote!(
                criterion = criterion_benches,
                benchmarks = [ONE, TWO],
                allocator = std::alloc::System
            ))
            .unwrap(),
        )
        .unwrap();
        let groups = probe_groups(&parsed);
        assert_eq!(groups.len(), 2);
        for (group, identity) in groups.iter().zip(["ONE", "TWO"]) {
            assert_single_probe_group(group, identity, identity);
        }

        let configured = expand_tokens(quote! {
            criterion = {
                factory = configured_criterion,
                benchmarks = criterion_benches,
                unit = "cycles",
            },
            gungraun = {
                config = suite_config();
                setup = suite_setup();
                teardown = suite_teardown();
            },
            groups = {
                GROUP {
                    benchmarks = [ONE, TWO],
                    gungraun_config = group_config(),
                    gungraun_compare_by_id = true,
                    gungraun_max_parallel = 2,
                    gungraun_setup = my_setup(),
                    gungraun_teardown = my_teardown(),
                },
            },
        })
        .unwrap();
        let configured_file = syn::parse2::<syn::File>(configured.clone()).unwrap();
        let configured_group = probe_groups(&configured_file);
        assert_eq!(configured_group.len(), 1);
        let configured_benchmarks = struct_items(field(configured_group[0], "benchmarks").unwrap()).collect::<Vec<_>>();
        assert_eq!(configured_benchmarks.len(), 2);
        for (benchmark, identity) in configured_benchmarks.iter().zip(["ONE", "TWO"]) {
            assert_probe_benchmark(configured_group[0], benchmark, identity, "GROUP");
        }
        assert!(
            macro_tokens(&configured_file.items)
                .into_iter()
                .map(compact)
                .any(|tokens| tokens.contains("setup=my_setup();teardown=my_teardown();")),
            "generated group macro must route setup and teardown to the configured callbacks"
        );
        let configured = compact(&configured);
        assert!(configured.contains("factory=configured_criterion"));
        assert!(configured.contains("unit=\"cycles\""));
        assert!(configured.contains("compare_by_id=true"));
        assert!(configured.contains("max_parallel=2"));
    }

    #[test]
    fn all_generated_gungraun_paths_use_the_private_reexport() {
        let output = expand(quote!(criterion = criterion_benches, benchmarks = [ONE])).unwrap();

        assert!(output.contains("use::metabench::__private::gungraun"));
        assert!(output.contains("::metabench::__private::gungraun::library_benchmark_group!"));
        assert!(!output.contains("::metabench::gungraun"));
    }

    #[test]
    fn native_groups_reuse_probe_adapters_on_unsupported_hosts() {
        let output = expand(quote!(criterion = benches, groups = { GROUP { benchmarks = [ONE, TWO] } })).unwrap();
        for identity in ["ONE", "TWO"] {
            let native = super::support_ident("native", identity);
            let probe = super::support_ident("probe", identity);
            let benchmark = super::native_ident("benchmark", identity);
            assert!(output.contains(&format!("#[cfg(target_os=\"linux\")]usesuper::{native}::{benchmark};")));
            assert!(output.contains(&format!("#[cfg(not(target_os=\"linux\"))]usesuper::{probe}::{benchmark};")));
        }
    }

    #[test]
    fn native_groups_dispatch_through_the_perf_guard_without_renaming_identities() {
        let output = expand(quote!(criterion = benches, groups = { GROUP { benchmarks = [ONE] } })).unwrap();
        let group = super::native_ident("group", "GROUP");
        let raw_group = super::support_ident("unguarded_group", "GROUP");

        assert!(output.contains(&format!("name={raw_group};")));
        assert!(output.contains(&format!("pubmod{group}")));
        assert!(output.contains(&format!(
            "::metabench::__private::run_gungraun_perf(mode,||{{super::{raw_group}::__run(mode,group_index,bench_index,iter_index);"
        )));
        assert!(output.contains(&format!("library_benchmark_groups={group}")));
        assert!(output.contains(&format!("ONE.__in_gungraun_group(stringify!({group}))")));
    }

    #[test]
    fn misplaced_allocator_has_an_actionable_order_diagnostic() {
        let error = expand(quote!(criterion = benches, allocator = std::alloc::System, benchmarks = [ONE],)).unwrap_err();
        assert!(error.to_string().contains("`allocator` must follow `benchmarks` or `groups`"));
    }

    #[test]
    fn malformed_target_shapes_are_rejected_deterministically() {
        let cases = [
            (quote!(), "expected identifier"),
            (quote!(benchmarks = [ONE], criterion = benches), "expected `criterion`"),
            (quote!(criterion = benches), "expected `,`"),
            (quote!(criterion = benches, benchmarks = []), "at least one benchmark"),
            (quote!(criterion = benches, groups = {}), "at least one group"),
            (
                quote!(criterion = benches, groups = { GROUP { benchmarks = [] } }),
                "at least one benchmark",
            ),
            (
                quote!(criterion = benches, groups = { GROUP { gungraun_config = config() } }),
                "missing `benchmarks`",
            ),
            (
                quote!(criterion = benches, groups = { GROUP { benchmarks = [ONE], unsupported = true } }),
                "unsupported group option",
            ),
            (
                quote!(
                    criterion = benches,
                    groups = {
                        GROUP { benchmarks = [ONE] },
                        GROUP { benchmarks = [TWO] },
                    }
                ),
                "group may only be declared once",
            ),
            (
                quote!(
                    criterion = benches,
                    groups = {
                        FIRST { benchmarks = [ONE] },
                        SECOND { benchmarks = [ONE] },
                    }
                ),
                "benchmark identity may only belong to one group",
            ),
            (
                quote!(
                    criterion = benches,
                    groups = { GROUP { benchmarks = [ONE], gungraun_compare_by_id = expression() } }
                ),
                "must be a boolean literal",
            ),
            (
                quote!(
                    criterion = benches,
                    groups = { GROUP { benchmarks = [ONE], gungraun_setup = first, gungraun_setup = second } }
                ),
                "group option may only be specified once",
            ),
            (
                quote!(criterion = benches, benchmarks = [ONE], unexpected = true),
                "expected `allocator`",
            ),
            (
                quote!(
                    criterion = benches,
                    benchmarks = [ONE],
                    allocator = std::alloc::System,
                    trailing = true
                ),
                "unexpected target option",
            ),
        ];

        for (tokens, expected) in cases {
            let first = syn::parse2::<Target>(tokens.clone()).err().unwrap().to_string();
            let second = syn::parse2::<Target>(tokens).err().unwrap().to_string();
            assert_eq!(first, second);
            assert!(first.contains(expected), "{first:?} did not contain {expected:?}");
        }
    }

    #[test]
    fn nested_token_shapes_never_panic_and_preserve_acceptance() {
        let expressions = [
            quote!(factory()),
            quote!({ factory() }),
            quote!((factory(), other()).0),
            quote!(factory::<Vec<(u8, u16)>>()),
            quote!(if cfg!(unix) { first() } else { second() }),
        ];

        for expression in expressions {
            let input = quote! {
                criterion = benches,
                groups = {
                    GROUP {
                        benchmarks = [ONE],
                        gungraun_config = #expression,
                        gungraun_max_parallel = #expression,
                        gungraun_setup = #expression,
                        gungraun_teardown = #expression,
                    },
                },
            };
            let first = syn::parse2::<Target>(input.clone()).map(|target| compact(&expand_target(target, &quote!(::metabench))));
            let second = syn::parse2::<Target>(input).map(|target| compact(&expand_target(target, &quote!(::metabench))));
            assert_eq!(first.unwrap(), second.unwrap());
        }
    }
}
