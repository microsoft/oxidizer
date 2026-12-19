// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{
    Attribute, Error, Expr, ExprLit, FnArg, GenericParam, Ident, ItemFn, Lit, LitStr, Meta, MetaList, MetaNameValue, Result, Safety,
    Signature, Token, parse_quote, parse2,
};

use crate::shared::{metabench_path, native_ident, parse_ident_value, reject_if_too_complex, support_ident};

struct BenchmarkArguments {
    identity: Ident,
    group_name: Expr,
    benchmark_name: LitStr,
    native: Punctuated<MetaNameValue, Token![,]>,
}

impl Parse for BenchmarkArguments {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let lookahead = input.fork();
        let named = lookahead.parse::<Ident>().is_ok() && lookahead.peek(Token![=]);
        if named {
            Self::parse_named(input)
        } else {
            Self::parse_positional(input)
        }
    }
}

impl BenchmarkArguments {
    fn parse_named(input: ParseStream<'_>) -> Result<Self> {
        let arguments = Punctuated::<MetaNameValue, Token![,]>::parse_terminated(input)?;
        let mut identity = None;
        let mut group_name = None;
        let mut benchmark_name = None;
        let mut native = Punctuated::new();

        for argument in arguments {
            if argument.path.is_ident("identity") {
                if identity.is_some() {
                    return Err(Error::new_spanned(argument, "`identity` may only be specified once"));
                }
                identity = Some(parse_ident_value(&argument.value, "identity")?);
            } else if argument.path.is_ident("group_name") {
                if group_name.is_some() {
                    return Err(Error::new_spanned(argument, "`group_name` may only be specified once"));
                }
                group_name = Some(argument.value);
            } else if argument.path.is_ident("benchmark_name") {
                if benchmark_name.is_some() {
                    return Err(Error::new_spanned(argument, "`benchmark_name` may only be specified once"));
                }
                benchmark_name = Some(parse_string_value(&argument.value, "benchmark_name")?);
            } else {
                push_native_argument(&mut native, argument)?;
            }
        }

        Ok(Self {
            identity: identity.ok_or_else(|| input.error("missing `identity`"))?,
            group_name: group_name.ok_or_else(|| input.error("missing `group_name`"))?,
            benchmark_name: benchmark_name.ok_or_else(|| input.error("missing `benchmark_name`"))?,
            native,
        })
    }

    fn parse_positional(input: ParseStream<'_>) -> Result<Self> {
        let identity = input.parse()?;
        input.parse::<Token![,]>()?;
        reject_mixed_field(input, "group_name")?;
        let group_name = input.parse()?;
        input.parse::<Token![,]>()?;
        reject_mixed_field(input, "benchmark_name")?;
        let benchmark_name = input.parse()?;

        let mut native = Punctuated::new();
        if input.peek(Token![,]) {
            // #[gamma::skip(try.propagate_to_unwrap, reason = "peek verified the next token is a comma; parsing that same token cannot fail")]
            input.parse::<Token![,]>()?;
            // #[gamma::skip(cond.always_true, reason = "parse_terminated on an empty stream produces the same empty native argument list")]
            if !input.is_empty() {
                for argument in Punctuated::<MetaNameValue, Token![,]>::parse_terminated(input)? {
                    push_native_argument(&mut native, argument)?;
                }
            }
        }

        Ok(Self {
            identity,
            group_name,
            benchmark_name,
            native,
        })
    }
}

fn reject_mixed_field(input: ParseStream<'_>, expected: &str) -> Result<()> {
    let lookahead = input.fork();
    if lookahead.parse::<Ident>().is_ok_and(|field| field == expected) && lookahead.peek(Token![=]) {
        Err(input.error("positional and named benchmark arguments cannot be mixed"))
    } else {
        Ok(())
    }
}

fn push_native_argument(native: &mut Punctuated<MetaNameValue, Token![,]>, argument: MetaNameValue) -> Result<()> {
    let (source_name, native_name) = if argument.path.is_ident("gungraun_config") {
        ("gungraun_config", "config")
    } else if argument.path.is_ident("gungraun_setup") {
        ("gungraun_setup", "setup")
    } else if argument.path.is_ident("gungraun_teardown") {
        ("gungraun_teardown", "teardown")
    } else {
        return Err(Error::new_spanned(argument.path, "unsupported benchmark option"));
    };
    if native.iter().any(|existing| existing.path.is_ident(native_name)) {
        return Err(Error::new_spanned(
            argument.path,
            format!("`{source_name}` may only be specified once"),
        ));
    }
    // #[gamma::skip(try.propagate_to_unwrap, reason = "the whitelist above accepts exactly the three paths that native_argument handles successfully")]
    native.push(native_argument(argument)?);
    Ok(())
}

fn native_argument(mut argument: MetaNameValue) -> Result<MetaNameValue> {
    if argument.path.is_ident("gungraun_config") {
        argument.path = parse_quote!(config);
    } else if argument.path.is_ident("gungraun_setup") {
        argument.path = parse_quote!(setup);
    } else if argument.path.is_ident("gungraun_teardown") {
        argument.path = parse_quote!(teardown);
    } else {
        return Err(Error::new_spanned(argument.path, "unsupported benchmark option"));
    }
    Ok(argument)
}

fn parse_string_value(value: &Expr, field: &str) -> Result<LitStr> {
    let Expr::Lit(ExprLit { lit: Lit::Str(value), .. }) = value else {
        return Err(Error::new_spanned(value, format!("`{field}` must be a string literal")));
    };
    Ok(LitStr::new(&value.value(), value.span()))
}

fn is_case_meta(meta: &Meta) -> bool {
    meta.path()
        .segments
        .first()
        .is_some_and(|segment| segment.ident == "bench" || segment.ident == "benches")
}

#[derive(Default)]
struct ForwardedAttributes {
    callable: Vec<TokenStream2>,
    conditional: Vec<TokenStream2>,
    cases: Vec<TokenStream2>,
}

fn cfg_attr_parts(list: &MetaList) -> Result<(Meta, Vec<Meta>)> {
    let arguments = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?;
    if arguments.len() < 2 {
        return Err(Error::new_spanned(
            list,
            "`cfg_attr` requires a condition and at least one attribute",
        ));
    }
    let mut arguments = arguments.into_iter();
    let condition = arguments.next().expect("length checked above to contain a cfg_attr condition");
    Ok((condition, arguments.collect()))
}

fn rebuild_cfg_attr(span: Span, condition: &Meta, attributes: &[TokenStream2]) -> TokenStream2 {
    quote_spanned!(span=> cfg_attr(#condition, #(#attributes),*))
}

fn partition_meta(meta: &Meta) -> Result<ForwardedAttributes> {
    if is_case_meta(meta) {
        return Ok(ForwardedAttributes {
            cases: vec![quote!(#meta)],
            ..ForwardedAttributes::default()
        });
    }
    if meta.path().is_ident("inline") {
        return Ok(ForwardedAttributes::default());
    }
    if meta.path().is_ident("cfg") {
        let tokens = quote!(#meta);
        return Ok(ForwardedAttributes {
            callable: vec![tokens.clone()],
            conditional: vec![tokens],
            cases: Vec::new(),
        });
    }
    if let Meta::List(list) = meta
        && list.path.is_ident("cfg_attr")
    {
        let span = list.path.segments[0].ident.span();
        let (condition, attributes) = cfg_attr_parts(list)?;
        let mut callable = Vec::new();
        let mut conditional = Vec::new();
        let mut cases = Vec::new();
        for attribute in attributes {
            let partitioned = partition_meta(&attribute)?;
            callable.extend(partitioned.callable);
            conditional.extend(partitioned.conditional);
            cases.extend(partitioned.cases);
        }
        return Ok(ForwardedAttributes {
            callable: (!callable.is_empty())
                .then(|| rebuild_cfg_attr(span, &condition, &callable))
                .into_iter()
                .collect(),
            conditional: (!conditional.is_empty())
                .then(|| rebuild_cfg_attr(span, &condition, &conditional))
                .into_iter()
                .collect(),
            cases: (!cases.is_empty())
                .then(|| rebuild_cfg_attr(span, &condition, &cases))
                .into_iter()
                .collect(),
        });
    }

    Ok(ForwardedAttributes {
        callable: vec![quote!(#meta)],
        ..ForwardedAttributes::default()
    })
}

fn partition_attributes(attributes: Vec<Attribute>) -> Result<ForwardedAttributes> {
    let mut result = ForwardedAttributes::default();
    for attribute in attributes {
        let span = attribute.pound_token.span;
        let partitioned = partition_meta(&attribute.meta)?;
        result
            .callable
            .extend(partitioned.callable.into_iter().map(|meta| quote_spanned!(span=> #[#meta])));
        result
            .conditional
            .extend(partitioned.conditional.into_iter().map(|meta| quote_spanned!(span=> #[#meta])));
        result
            .cases
            .extend(partitioned.cases.into_iter().map(|meta| quote_spanned!(span=> #[#meta])));
    }
    Ok(result)
}

fn adapter_signature(signature: &Signature, adapter_name: &Ident) -> Result<(TokenStream2, Vec<Ident>)> {
    if let Some(asyncness) = &signature.asyncness {
        return Err(Error::new_spanned(
            asyncness,
            "async benchmark functions are unsupported because Gungraun does not await returned futures",
        ));
    }
    if let Some(parameter) = signature.generics.const_params().next() {
        return Err(Error::new_spanned(
            parameter,
            "const-generic benchmark functions are unsupported because Gungraun cannot forward the adapter const parameter",
        ));
    }
    if let Some(variadic) = &signature.variadic {
        return Err(Error::new_spanned(
            variadic,
            "variadic benchmark functions are unsupported because their arguments cannot be forwarded",
        ));
    }
    if let Safety::Unsafe(unsafety) = &signature.safety {
        return Err(Error::new_spanned(
            unsafety,
            "unsafe benchmark functions are unsupported because the generated adapter cannot uphold their safety \
             contract; wrap the unsafe call in a safe function that establishes its preconditions and benchmark that instead",
        ));
    }

    let generics = &signature.generics;
    let params = &generics.params;
    let lt_token = &generics.lt_token;
    let gt_token = &generics.gt_token;
    let where_clause = &generics.where_clause;
    let output = &signature.output;
    let mut inputs = Vec::with_capacity(signature.inputs.len());
    let mut call_arguments = Vec::with_capacity(signature.inputs.len());
    for (index, argument) in signature.inputs.iter().enumerate() {
        let FnArg::Typed(argument) = argument else {
            return Err(Error::new_spanned(argument, "benchmark functions cannot have a receiver"));
        };
        let name = format_ident!("__metabench_argument_{index}", span = Span::mixed_site());
        let attrs = &argument.attrs;
        let ty = &argument.ty;
        inputs.push(quote!(#(#attrs)* #name: #ty));
        call_arguments.push(name);
    }

    Ok((
        quote!(fn #adapter_name #lt_token #params #gt_token (#(#inputs),*) #output #where_clause),
        call_arguments,
    ))
}

fn expand_benchmark(arguments: BenchmarkArguments, mut function: ItemFn, metabench: &TokenStream2) -> Result<TokenStream2> {
    let BenchmarkArguments {
        identity,
        group_name,
        benchmark_name,
        native,
    } = arguments;
    let attributes = partition_attributes(std::mem::take(&mut function.attrs))?;
    let callable_attributes = attributes.callable;
    let conditional_attributes = attributes.conditional;
    let case_attributes = attributes.cases;
    function.attrs.push(syn::parse_quote!(#[inline(never)]));

    let callable_name = &function.sig.ident;
    let logical_identity = identity.to_string();
    let adapter_name = native_ident("benchmark", &logical_identity);
    let native_group_name = native_ident("group", &logical_identity);
    let (adapter_signature, call_arguments) = adapter_signature(&function.sig, &adapter_name)?;
    let generic_arguments = function.sig.generics.params.iter().filter_map(|parameter| match parameter {
        GenericParam::Type(parameter) => Some(&parameter.ident),
        GenericParam::Lifetime(_) | GenericParam::Const(_) => None,
    });
    let generic_arguments = generic_arguments.collect::<Vec<_>>();
    let turbofish = (!generic_arguments.is_empty()).then(|| quote!(::<#(#generic_arguments),*>));
    // Gungraun nests each adapter in its benchmark and wrapper modules, beneath
    // our support module. Resolve the original function outside all three.
    let call = quote!(super::super::super::#callable_name #turbofish (#(#call_arguments),*));
    let native_attribute = if native.is_empty() {
        quote!(#[#metabench::__private::gungraun::library_benchmark])
    } else {
        quote!(#[#metabench::__private::gungraun::library_benchmark(#native)])
    };
    let adapter_module = support_ident("native", &logical_identity);
    let probe_module = support_ident("probe", &logical_identity);
    let visibility = &function.vis;

    Ok(quote! {
        #(#callable_attributes)*
        #function

        #(#conditional_attributes)*
        #visibility const #identity: #metabench::BenchmarkIdentity =
            #metabench::BenchmarkIdentity::__new(
                #group_name,
                #benchmark_name,
                stringify!(#native_group_name),
                stringify!(#adapter_name),
                true,
            );

        #(#conditional_attributes)*
        #[cfg(target_os = "linux")]
            #[expect(
                clippy::allow_attributes,
                clippy::allow_attributes_without_reason,
                reason = "the Gungraun adapter macro emits lint-control attributes"
            )]
            mod #adapter_module {
            use super::*;
            use #metabench::__private::gungraun;

            #native_attribute
            #(#case_attributes)*
            #adapter_signature {
                #call
            }
        }

            #(#conditional_attributes)*
            #[expect(
                clippy::allow_attributes,
                clippy::allow_attributes_without_reason,
                reason = "the Gungraun case macro emits lint-control attributes"
            )]
            mod #probe_module {
                use super::*;
                use #metabench::__private::gungraun;

                #native_attribute
                #(#case_attributes)*
                #adapter_signature {
                    let allocations = #metabench::__private::begin_allocation_measurement();
                    let perf = #metabench::__private::begin_perf_measurement();
                    let vtune = #metabench::__private::begin_vtune_measurement();
                    let output = #call;
                    ::core::mem::drop(vtune);
                    ::core::mem::drop(perf);
                    ::core::mem::drop(allocations);
                    output
                }
        }
    })
}

/// Defines one logical benchmark and generates its native Gungraun adapter.
///
/// The first three arguments are the generated identity, a const group-name
/// expression, and the benchmark-name string. They may instead use the named
/// `identity`, `group_name`, and `benchmark_name` form; the two forms cannot be
/// mixed.
///
/// `gungraun_config`, `gungraun_setup`, and `gungraun_teardown` configure the
/// generated native benchmark. Native `#[bench::...]` and `#[benches::...]`
/// attributes on the function are forwarded unchanged.
///
/// The generated adapter invokes the preserved function, so Criterion and
/// Gungraun execute the same workload body. The preserved function is always
/// marked `#[inline(never)]` so both engines call the same compiled workload
/// symbol; any caller-supplied `inline` attribute is replaced.
///
/// Async, const-generic, and unsafe functions are rejected because the
/// generated adapter cannot correctly invoke those adapter shapes or uphold
/// an unsafe function's safety contract. Ordinary generic, const, and
/// explicitly ABI-qualified functions are supported. Collection controls exist
/// only in a separate private probe adapter, never in the preserved function.
/// Adapter calls resolve directly to the preserved function even when its name
/// matches a generated argument or collector-control local.
pub fn benchmark(arguments: TokenStream2, item: TokenStream2) -> Result<TokenStream2> {
    benchmark_with_resolver(arguments, item, metabench_path)
}

fn benchmark_with_resolver(
    arguments: TokenStream2,
    item: TokenStream2,
    resolve: impl FnOnce() -> Result<TokenStream2>,
) -> Result<TokenStream2> {
    reject_if_too_complex(&arguments)?;
    let arguments = parse2(arguments)?;
    let metabench = resolve()?;
    let function = parse2(item)?;
    expand_benchmark(arguments, function, &metabench)
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use quote::{ToTokens, quote};
    use syn::{Expr, GenericArgument, Item, ItemFn, Stmt};

    use super::{BenchmarkArguments, adapter_signature, benchmark_with_resolver, expand_benchmark, partition_attributes};

    #[test]
    fn item_parse_errors_follow_successful_dependency_resolution() {
        let mut resolved = false;
        let error = super::benchmark_with_resolver(
            quote!(IDENTITY, GROUP, "name"),
            quote!(
                struct NotAFunction;
            ),
            || {
                resolved = true;
                Ok(quote!(::metabench))
            },
        )
        .unwrap_err();
        assert!(resolved);
        assert_eq!(error.to_string(), "expected `fn`");
    }

    fn compact(tokens: &proc_macro2::TokenStream) -> String {
        tokens.to_string().split_whitespace().collect()
    }

    #[test]
    fn benchmark_expansion_uses_resolved_dependency_name() {
        let output = benchmark_with_resolver(
            quote!(IDENTITY, GROUP, "name"),
            quote!(
                fn workload() {}
            ),
            || Ok(quote!(::renamed_metabench)),
        )
        .unwrap();
        let output = compact(&output);

        assert!(output.contains("::renamed_metabench::BenchmarkIdentity"));
        assert!(!output.contains("::metabench"));
    }

    fn expand(arguments: proc_macro2::TokenStream, function: proc_macro2::TokenStream) -> syn::Result<String> {
        let arguments = syn::parse2::<BenchmarkArguments>(arguments)?;
        let function = syn::parse2::<ItemFn>(function)?;
        expand_benchmark(arguments, function, &quote!(::metabench)).map(|tokens| compact(&tokens))
    }

    #[test]
    fn benchmark_argument_diagnostics() {
        for (input, expected) in [
            (
                "identity = ID, group_name = \"g\", group_name = \"h\", benchmark_name = \"b\"",
                "`group_name` may only be specified once",
            ),
            (
                "identity = ID, group_name = \"g\", benchmark_name = \"b\", benchmark_name = \"c\"",
                "`benchmark_name` may only be specified once",
            ),
            (
                "group_name = \"g\", benchmark_name = \"b\"",
                "unexpected end of input, missing `identity`",
            ),
            (
                "identity = ID, benchmark_name = \"b\"",
                "unexpected end of input, missing `group_name`",
            ),
            (
                "ID, group_name = \"g\", \"b\"",
                "positional and named benchmark arguments cannot be mixed",
            ),
            (
                "ID, \"g\", benchmark_name = \"b\"",
                "positional and named benchmark arguments cannot be mixed",
            ),
            ("ID, group_name, \"b\"", ""),
            (
                "ID, \"g\", \"b\", gungraun_setup = setup, gungraun_setup = other",
                "`gungraun_setup` may only be specified once",
            ),
            (
                "ID, \"g\", \"b\", gungraun_teardown = teardown, gungraun_teardown = other",
                "`gungraun_teardown` may only be specified once",
            ),
            ("ID, \"g\", \"b\", unsupported = 1", "unsupported benchmark option"),
            (
                "ID, \"g\", \"b\", gungraun_teardown = teardown, unsupported = 1",
                "unsupported benchmark option",
            ),
        ] {
            let result = syn::parse_str::<BenchmarkArguments>(input);
            if expected.is_empty() {
                result.unwrap();
            } else {
                assert_eq!(result.err().unwrap().to_string(), expected, "{input}");
            }
        }

        for input in ["identity = ID, group_name =", "ID,", "ID, \"g\", 1", "ID, \"g\", \"b\", x"] {
            assert!(syn::parse_str::<BenchmarkArguments>(input).is_err(), "{input}");
        }
        syn::parse_str::<BenchmarkArguments>("ID, \"g\", \"b\",").unwrap();
        let invalid: syn::MetaNameValue = syn::parse_quote!(unknown = 1);
        assert_eq!(
            super::native_argument(invalid).err().unwrap().to_string(),
            "unsupported benchmark option"
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "the diagnostic table must preserve every removed consumer UI failure in one contract matrix"
    )]
    fn former_ui_failures_report_contractual_diagnostics() {
        // These direct expansion assertions intentionally preserve the diagnostics
        // that the removed consumer-side Cargo harness checked.
        let cases = [
            (
                quote!(IDENTITY, "group", "async"),
                quote!(
                    async fn workload() {}
                ),
                "async benchmark functions are unsupported because Gungraun does not await returned futures",
            ),
            (
                quote!(identity = FIRST, identity = SECOND, group_name = "group", benchmark_name = "name"),
                quote!(
                    fn workload() {}
                ),
                "`identity` may only be specified once",
            ),
            (
                quote!(
                    identity = IDENTITY,
                    group_name = "first",
                    group_name = "second",
                    benchmark_name = "name"
                ),
                quote!(
                    fn workload() {}
                ),
                "`group_name` may only be specified once",
            ),
            (
                quote!(
                    identity = IDENTITY,
                    group_name = "group",
                    benchmark_name = "name",
                    gungraun_config = first(),
                    gungraun_config = second()
                ),
                quote!(
                    fn workload() {}
                ),
                "`gungraun_config` may only be specified once",
            ),
            (
                quote!(identity = module::IDENTITY, group_name = "group", benchmark_name = "name"),
                quote!(
                    fn workload() {}
                ),
                "`identity` must be a single Rust identifier",
            ),
            (
                quote!(identity = IDENTITY, group_name = "group", benchmark_name = 42),
                quote!(
                    fn workload() {}
                ),
                "`benchmark_name` must be a string literal",
            ),
            (
                quote!(identity = IDENTITY, group_name = "group"),
                quote!(
                    fn workload() {}
                ),
                "missing `benchmark_name`",
            ),
            (
                quote!(IDENTITY, group_name = "group", benchmark_name = "name"),
                quote!(
                    fn workload() {}
                ),
                "positional and named benchmark arguments cannot be mixed",
            ),
            (
                quote!(identity = IDENTITY, group_name = "group", benchmark_name = "name", unknown = true),
                quote!(
                    fn workload() {}
                ),
                "unsupported benchmark option",
            ),
            (
                quote!(CONST_GENERIC, "group", "const-generic"),
                quote!(
                    fn workload<const N: usize>(value: [u8; N]) -> usize {
                        value.len()
                    }
                ),
                "const-generic benchmark functions are unsupported because Gungraun cannot forward the adapter const parameter",
            ),
            (
                quote!(IDENTITY, "group", "receiver"),
                quote!(
                    fn workload(&self) {}
                ),
                "benchmark functions cannot have a receiver",
            ),
            (
                quote!(IDENTITY, "group", "unsafe"),
                quote!(
                    unsafe fn workload(value: u64) -> u64 {
                        value
                    }
                ),
                "unsafe benchmark functions are unsupported because the generated adapter cannot uphold their safety contract",
            ),
            (
                quote!(IDENTITY, "group", "variadic"),
                quote!(
                    unsafe extern "C" fn workload(first: u64, ...) {}
                ),
                "variadic benchmark functions are unsupported because their arguments cannot be forwarded",
            ),
        ];

        for (arguments, function, expected) in cases {
            let error = expand(arguments, function).unwrap_err().to_string();
            assert!(error.contains(expected), "expected diagnostic fragment {expected:?}, got {error:?}");
        }
    }

    #[test]
    fn benchmark_native_names_and_attributes() {
        let output = expand(
            quote!(ID, "g", "b"),
            quote!(
                fn workload() {}
            ),
        )
        .unwrap();
        let adapter = super::native_ident("benchmark", "ID");
        let group = super::native_ident("group", "ID");
        assert!(output.contains(&format!("fn{adapter}(")));
        assert!(output.contains(&format!("stringify!({group})")));
        assert!(output.contains("gungraun::library_benchmark]"));
        assert!(!output.contains("gungraun::library_benchmark()]"));
        let output = expand(
            quote!(ID, "g", "b", gungraun_setup = setup, gungraun_teardown = teardown),
            quote!(
                fn workload() {}
            ),
        )
        .unwrap();
        assert!(output.contains("library_benchmark(setup=setup,teardown=teardown)"));
        for function in [
            quote!(
                #[cfg_attr(unix)]
                fn f() {}
            ),
            quote!(
                #[cfg_attr(unix, cfg_attr(windows))]
                fn f() {}
            ),
            quote!(
                #[cfg_attr(unix, x =)]
                fn f() {}
            ),
            quote!(
                async fn f() {}
            ),
        ] {
            let error = expand(quote!(ID, "g", "b"), function).unwrap_err();
            assert!(!error.to_string().is_empty());
        }
        let meta: syn::Meta = syn::parse_quote!(cfg_attr(unix));
        assert_eq!(
            super::partition_meta(&meta).err().unwrap().to_string(),
            "`cfg_attr` requires a condition and at least one attribute"
        );
        let attributes: ItemFn = syn::parse_quote!(
            #[cfg_attr(unix)]
            fn f() {}
        );
        assert!(partition_attributes(attributes.attrs).is_err());
    }

    fn assert_same_syntax(actual: &impl ToTokens, expected: &impl ToTokens) {
        assert_eq!(actual.to_token_stream().to_string(), expected.to_token_stream().to_string());
    }

    fn assert_preserved_workload(preserved: &ItemFn, input: &ItemFn) {
        assert_same_syntax(&preserved.sig, &input.sig);
        assert_same_syntax(&preserved.vis, &input.vis);
        assert_same_syntax(&preserved.block, &input.block);
        let expected: ItemFn = syn::parse_quote! {
            /// Workload documentation.
            #[cfg(any(test, feature = "enabled"))]
            #[cfg_attr(unix, cold, cfg_attr(feature = "nested", cfg(all())))]
            #[inline(never)]
            fn expected() {}
        };
        assert_eq!(preserved.attrs.len(), expected.attrs.len());
        for (actual, expected) in preserved.attrs.iter().zip(&expected.attrs) {
            assert_same_syntax(actual, expected);
        }
    }

    fn assert_ordinary_adapter(adapter: &ItemFn, input: &ItemFn) {
        assert!(matches!(adapter.vis, syn::Visibility::Inherited));
        assert!(adapter.sig.constness.is_none());
        assert!(adapter.sig.abi.is_none());
        assert_same_syntax(&adapter.sig.generics, &input.sig.generics);
        assert_same_syntax(&adapter.sig.output, &input.sig.output);
        assert_eq!(adapter.sig.inputs.len(), input.sig.inputs.len());
        for (index, (actual, original)) in adapter.sig.inputs.iter().zip(&input.sig.inputs).enumerate() {
            let (syn::FnArg::Typed(actual), syn::FnArg::Typed(original)) = (actual, original) else {
                panic!("expected typed adapter arguments");
            };
            assert_same_syntax(&actual.ty, &original.ty);
            assert_eq!(actual.attrs.len(), original.attrs.len());
            for (actual, expected) in actual.attrs.iter().zip(&original.attrs) {
                assert_same_syntax(actual, expected);
            }
            let syn::Pat::Ident(pattern) = &*actual.pat else {
                panic!("expected a forwarding identifier");
            };
            assert_eq!(pattern.ident, format!("__metabench_argument_{index}"));
            assert!(pattern.by_ref.is_none() && pattern.mutability.is_none() && pattern.subpat.is_none());
        }
        let [Stmt::Expr(Expr::Call(call), None)] = adapter.block.stmts.as_slice() else {
            panic!("ordinary adapter must contain exactly one returned workload call");
        };
        let Expr::Path(callee) = &*call.func else {
            panic!("expected a direct workload call");
        };
        assert!(callee.qself.is_none());
        assert!(callee.path.leading_colon.is_none());
        assert_eq!(callee.path.segments.len(), 4);
        for segment in callee.path.segments.iter().take(3) {
            assert_eq!(segment.ident, "super");
            assert!(matches!(segment.arguments, syn::PathArguments::None));
        }
        assert_eq!(callee.path.segments[3].ident, input.sig.ident);
        let expected_types = input
            .sig
            .generics
            .type_params()
            .map(|parameter| parameter.ident.to_string())
            .collect::<Vec<_>>();
        match &callee.path.segments[3].arguments {
            syn::PathArguments::None => assert_eq!(expected_types, [] as [String; 0]),
            syn::PathArguments::AngleBracketed(arguments) => {
                assert!(arguments.colon2_token.is_some());
                let types = arguments
                    .args
                    .iter()
                    .map(|argument| {
                        let GenericArgument::Type(syn::Type::Path(ty)) = argument else {
                            panic!("only type parameters should be explicitly forwarded");
                        };
                        ty.to_token_stream().to_string()
                    })
                    .collect::<Vec<_>>();
                assert_eq!(types, expected_types);
            }
            syn::PathArguments::Parenthesized(_) => panic!("expected a turbofish"),
        }
        assert_eq!(call.args.len(), input.sig.inputs.len());
        for (index, argument) in call.args.iter().enumerate() {
            let expected: Expr = syn::parse_str(&format!("__metabench_argument_{index}")).unwrap();
            assert_same_syntax(argument, &expected);
        }
    }

    #[test]
    fn collector_and_argument_names_cannot_shadow_the_preserved_workload() {
        for name in ["allocations", "perf", "vtune", "output", "__metabench_argument_0", "drop"] {
            let name = syn::Ident::new(name, proc_macro2::Span::call_site());
            let input: ItemFn = syn::parse_quote! {
                fn #name(value: u64) -> u64 {
                    const BODY_SENTINEL: u64 = 41;
                    value + BODY_SENTINEL
                }
            };
            let arguments = syn::parse2::<BenchmarkArguments>(quote!(IDENTITY, GROUP, "name")).unwrap();
            let output = expand_benchmark(arguments, syn::parse2(input.to_token_stream()).unwrap(), &quote!(::metabench)).unwrap();
            let output: syn::File = syn::parse2(output).unwrap();
            let Item::Fn(preserved) = &output.items[0] else {
                panic!("expected the preserved workload");
            };
            assert_same_syntax(&preserved.sig, &input.sig);
            assert_same_syntax(&preserved.vis, &input.vis);
            assert_same_syntax(&preserved.block, &input.block);
            let expected_attribute: syn::Attribute = syn::parse_quote!(#[inline(never)]);
            assert_eq!(preserved.attrs.len(), 1);
            assert_same_syntax(&preserved.attrs[0], &expected_attribute);
            let adapters = output
                .items
                .iter()
                .filter_map(|item| {
                    let Item::Mod(module) = item else {
                        return None;
                    };
                    module.content.as_ref().unwrap().1.iter().find_map(|item| {
                        let Item::Fn(function) = item else {
                            return None;
                        };
                        Some(function)
                    })
                })
                .collect::<Vec<_>>();
            assert_eq!(adapters.len(), 2);
            assert_ordinary_adapter(adapters[0], &input);
            let Stmt::Local(local) = &adapters[1].block.stmts[3] else {
                panic!("expected the captured workload result");
            };
            let expected: Expr = syn::parse_quote!(super::super::super::#name(__metabench_argument_0));
            assert_same_syntax(&local.init.as_ref().unwrap().expr, &expected);
            for (statement, name) in adapters[1].block.stmts[4..7].iter().zip(["vtune", "perf", "allocations"]) {
                let name = syn::Ident::new(name, proc_macro2::Span::call_site());
                let expected: Stmt = syn::parse_quote!(::core::mem::drop(#name););
                assert_same_syntax(statement, &expected);
            }
        }
    }

    #[test]
    fn preserved_workload_and_ordinary_adapter_have_exact_structure() {
        let functions = [
            quote! {
                fn workload() -> u64 {
                    const BODY_SENTINEL: u64 = 41;
                    BODY_SENTINEL + 1
                }
            },
            quote! {
                pub(crate) fn workload(#[allow(unused)] mut value: u64, _: bool) -> u64 {
                    const BODY_SENTINEL: u64 = 41;
                    value += BODY_SENTINEL;
                    if value > 100 { return value - 1; }
                    value + 1
                }
            },
            quote! {
                pub const fn workload(value: u64) -> u64 {
                    const BODY_SENTINEL: u64 = 41;
                    value + BODY_SENTINEL
                }
            },
            quote! {
                pub(super) extern "C" fn workload(value: u64) -> u64 {
                    const BODY_SENTINEL: u64 = 41;
                    value + BODY_SENTINEL
                }
            },
            quote! {
                fn workload<'a>(value: &'a str) -> &'a str {
                    let BODY_SENTINEL = value;
                    BODY_SENTINEL
                }
            },
            quote! {
                pub fn workload<'a, T: Copy, U>(value: &'a T, extra: U) -> (&'a T, U)
                where T: Send, U: Clone {
                    let BODY_SENTINEL = extra.clone();
                    (value, BODY_SENTINEL)
                }
            },
        ];
        for function in functions {
            let input: ItemFn = syn::parse2(quote! {
                /// Workload documentation.
                #[cfg(any(test, feature = "enabled"))]
                #[cfg_attr(unix, cold, bench::one(1), inline(always), cfg_attr(feature = "nested", cfg(all()), benches::many(iter = 1..=2)))]
                #[inline(always)]
                #[bench::ordinary(1)]
                #function
            })
            .unwrap();
            let arguments = syn::parse2::<BenchmarkArguments>(quote!(IDENTITY, GROUP, "name")).unwrap();
            let retained_input = syn::parse2(input.to_token_stream()).unwrap();
            let output = expand_benchmark(arguments, retained_input, &quote!(::metabench)).unwrap();
            let output: syn::File = syn::parse2(output).unwrap();
            let preserved = output
                .items
                .iter()
                .filter_map(|item| match item {
                    Item::Fn(function) if function.sig.ident == "workload" => Some(function),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(preserved.len(), 1);
            assert_preserved_workload(preserved[0], &input);

            let ordinary_modules = output
                .items
                .iter()
                .filter_map(|item| match item {
                    Item::Mod(module) if module.ident.to_string().starts_with("__metabench_native_") => Some(module),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(ordinary_modules.len(), 1);
            let ordinary = ordinary_modules[0];
            let expected_conditions: ItemFn = syn::parse_quote! {
                #[cfg(any(test, feature = "enabled"))]
                #[cfg_attr(unix, cfg_attr(feature = "nested", cfg(all())))]
                #[cfg(target_os = "linux")]
                fn expected() {}
            };
            assert_eq!(ordinary.attrs.len(), expected_conditions.attrs.len() + 1);
            for (actual, expected) in ordinary.attrs.iter().zip(&expected_conditions.attrs) {
                assert_same_syntax(actual, expected);
            }
            let adapters = ordinary
                .content
                .as_ref()
                .unwrap()
                .1
                .iter()
                .filter_map(|item| match item {
                    Item::Fn(function) => Some(function),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(adapters.len(), 1);
            assert_ordinary_adapter(adapters[0], &input);
        }
    }

    #[test]
    fn workload_body_has_no_runtime_collector_checks() {
        let expanded = expand(
            quote!(IDENTITY, GROUP, "name"),
            quote!(
                fn workload(value: u64) -> u64 {
                    value + 1
                }
            ),
        )
        .unwrap();
        let workload = expanded.split("constIDENTITY").next().unwrap();
        assert!(!workload.contains("begin_allocation_measurement"));
        assert!(!workload.contains("begin_perf_measurement"));
        assert!(!workload.contains("begin_vtune_measurement"));
        assert!(expanded.contains("#[inline(never)]"));
        assert!(expanded.contains("value+1"));
        let native = expanded.split("mod__metabench_probe_").next().unwrap();
        assert!(!native.contains("begin_allocation_measurement"));
        assert!(!native.contains("begin_perf_measurement"));
        assert!(!native.contains("begin_vtune_measurement"));
        assert_eq!(expanded.matches("begin_allocation_measurement").count(), 1);
        assert_eq!(expanded.matches("begin_perf_measurement").count(), 1);
        assert_eq!(expanded.matches("begin_vtune_measurement").count(), 1);
    }

    #[test]
    fn positional_and_named_forms_expand_equivalently() {
        let positional = expand(
            quote!(IDENTITY, GROUP, "name"),
            quote!(
                fn workload() {}
            ),
        )
        .unwrap();
        let named = expand(
            quote!(identity = IDENTITY, group_name = GROUP, benchmark_name = "name"),
            quote!(
                fn workload() {}
            ),
        )
        .unwrap();

        assert_eq!(positional, named);
    }

    #[test]
    fn conditional_cases_are_forwarded_only_to_the_adapter() {
        let mut function: ItemFn = syn::parse_quote! {
            #[cfg(feature = "enabled")]
            #[cfg_attr(feature = "enabled", cold, bench::one(1), cfg_attr(unix, benches::many(iter = 1..=2)))]
            #[inline(always)]
            fn workload(value: u64) -> u64 { value }
        };
        let attributes = partition_attributes(std::mem::take(&mut function.attrs)).unwrap();
        let callable_attributes = attributes.callable;
        let conditional_attributes = attributes.conditional;
        let case_attributes = attributes.cases;
        let callable = compact(&quote!(#(#callable_attributes)*));
        let conditional = compact(&quote!(#(#conditional_attributes)*));
        let cases = compact(&quote!(#(#case_attributes)*));

        assert!(callable.contains("#[cfg(feature=\"enabled\")]"));
        assert!(callable.contains("#[cfg_attr(feature=\"enabled\",cold)]"));
        assert!(!callable.contains("bench::one"));
        assert!(!callable.contains("inline"));
        assert_eq!(conditional, "#[cfg(feature=\"enabled\")]");
        assert!(cases.contains("cfg_attr(feature=\"enabled\""));
        assert!(cases.contains("bench::one(1)"));
        assert!(cases.contains("cfg_attr(unix,benches::many(iter=1..=2))"));
        assert!(!cases.contains("cold"));
    }

    #[test]
    fn expansion_uses_private_gungraun_reexport_and_does_not_copy_the_body() {
        let output = expand(
            quote!(
                IDENTITY,
                GROUP,
                "name",
                gungraun_config = config(),
                gungraun_setup = setup,
                gungraun_teardown = teardown
            ),
            quote! {
                fn workload(value: u64) -> u64 {
                    const BODY_SENTINEL: u64 = 41;
                    value + BODY_SENTINEL
                }
            },
        )
        .unwrap();

        assert!(output.contains("::metabench::__private::gungraun::library_benchmark"));
        assert!(!output.contains("::metabench::gungraun"));
        assert_eq!(output.matches("BODY_SENTINEL").count(), 2);
        assert!(output.contains("config=config(),setup=setup,teardown=teardown"));
        assert!(output.contains("#[expect(clippy::allow_attributes,clippy::allow_attributes_without_reason"));
    }

    #[test]
    fn adapter_supports_generic_const_and_abi_functions() {
        let signatures = [
            quote!(
                fn workload<T: Copy>(value: T) -> T
                where
                    T: Send,
                {
                    value
                }
            ),
            quote!(
                extern "C" fn workload(value: u64) -> u64 {
                    value
                }
            ),
            quote!(
                const fn workload(value: u64) -> u64 {
                    value
                }
            ),
        ];

        for function in signatures {
            expand(quote!(IDENTITY, GROUP, "name"), function).unwrap();
        }
    }

    #[test]
    fn unsafe_benchmark_functions_have_an_actionable_error() {
        let unsafe_fn: ItemFn = syn::parse_quote!(
            unsafe fn workload(value: u64) -> u64 {
                value
            }
        );
        let unsafe_error = adapter_signature(&unsafe_fn.sig, &syn::parse_quote!(adapter)).unwrap_err();
        assert!(unsafe_error.to_string().contains("unsafe benchmark functions are unsupported"));
    }

    #[test]
    fn receivers_and_variadics_have_actionable_errors() {
        let receiver: ItemFn = syn::parse_quote!(
            fn workload(&self) {}
        );
        let receiver_error = adapter_signature(&receiver.sig, &syn::parse_quote!(adapter)).unwrap_err();
        assert!(receiver_error.to_string().contains("cannot have a receiver"));

        let variadic: ItemFn = syn::parse_quote!(
            unsafe extern "C" fn workload(first: u64, ...) {}
        );
        let variadic_error = adapter_signature(&variadic.sig, &syn::parse_quote!(adapter)).unwrap_err();
        assert!(variadic_error.to_string().contains("variadic benchmark functions are unsupported"));

        let asynchronous: ItemFn = syn::parse_quote!(
            async fn workload() {}
        );
        let asynchronous_error = adapter_signature(&asynchronous.sig, &syn::parse_quote!(adapter)).unwrap_err();
        assert!(asynchronous_error.to_string().contains("async benchmark functions are unsupported"));

        let const_generic: ItemFn = syn::parse_quote!(
            fn workload<const N: usize>(value: [u8; N]) {}
        );
        let const_generic_error = adapter_signature(&const_generic.sig, &syn::parse_quote!(adapter)).unwrap_err();
        assert!(
            const_generic_error
                .to_string()
                .contains("const-generic benchmark functions are unsupported")
        );
    }

    #[test]
    fn malformed_argument_shapes_are_rejected_deterministically() {
        let cases = [
            (quote!(), "expected identifier"),
            (quote!(IDENTITY), "expected `,`"),
            (quote!(IDENTITY, GROUP), "expected `,`"),
            (quote!(identity = IDENTITY, group_name = GROUP), "missing `benchmark_name`"),
            (
                quote!(identity = IDENTITY, identity = OTHER, group_name = GROUP, benchmark_name = "name"),
                "`identity` may only be specified once",
            ),
            (
                quote!(identity = IDENTITY, group_name = GROUP, benchmark_name = "name", unsupported = true),
                "unsupported benchmark option",
            ),
            (
                quote!(
                    identity = IDENTITY,
                    group_name = GROUP,
                    benchmark_name = "name",
                    gungraun_config = first(),
                    gungraun_config = second()
                ),
                "`gungraun_config` may only be specified once",
            ),
            (
                quote!(IDENTITY, group_name = GROUP, benchmark_name = "name"),
                "positional and named benchmark arguments cannot be mixed",
            ),
            (
                quote!(identity = "not-an-ident", group_name = GROUP, benchmark_name = "name"),
                "`identity` must be a Rust identifier",
            ),
            (
                quote!(identity = IDENTITY, group_name = GROUP, benchmark_name = 1),
                "`benchmark_name` must be a string literal",
            ),
        ];

        for (tokens, expected) in cases {
            let first = syn::parse2::<BenchmarkArguments>(tokens.clone()).err().unwrap().to_string();
            let second = syn::parse2::<BenchmarkArguments>(tokens).err().unwrap().to_string();
            assert_eq!(first, second);
            assert!(first.contains(expected), "{first:?} did not contain {expected:?}");
        }
    }
}
