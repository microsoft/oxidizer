// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Argument parsing for the fakeable attribute macro.

use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Ident, Lit, LitBool, LitStr, Path, Result, Token};

/// Arguments for the `#[fakeable(...)]` attribute macro.
#[derive(Debug, Clone)]
pub(super) struct FakeableArgs {
    /// Consumer feature enabling fakes, or `None` for unit tests only.
    pub(super) fakes_feature: Option<String>,
    /// The path to the fake implementation type (for structs only).
    pub(super) fake_impl: Option<Path>,
    /// The name of the constructor method for creating fake instances (for structs only).
    pub(super) fake_constructor: Option<String>,
    /// Whether to generate mockall fake (for impl blocks only).
    pub(super) generate_mockall_fake: Option<bool>,
    /// The module where mockall fake should be generated (for impl blocks only).
    #[cfg(any(test, feature = "mockall"))]
    pub(super) mockall_fake_module: Option<String>,
    /// Effective visibility of the generated mock container (for impl blocks only).
    pub(super) mockall_fake_visibility: Option<syn::Visibility>,
}

impl Parse for FakeableArgs {
    fn parse(input: ParseStream) -> Result<Self> {
        // The outer option records presence; the inner option selects a feature or unit tests only.
        let mut fakes_feature = None;
        let mut fake_impl = None;
        let mut fake_constructor = None;
        let mut generate_mockall_fake = None;
        let mut mockall_fake_module = None;
        let mut mockall_fake_visibility = None;

        let args: Punctuated<FakeableArg, Token![,]> = Punctuated::parse_terminated(input)?;

        for arg in args {
            match arg {
                FakeableArg::FakesFeature(value) => {
                    if fakes_feature.is_some() {
                        return Err(syn::Error::new_spanned(&value, "fakes_feature specified multiple times"));
                    }
                    let feature = match value {
                        Lit::Str(value) => Some(value.value()),
                        Lit::Bool(value) if !value.value => None,
                        value => {
                            return Err(syn::Error::new_spanned(value, "fakes_feature must be a feature name or false"));
                        }
                    };
                    fakes_feature = Some(feature);
                }
                FakeableArg::FakeImpl(path) => {
                    if fake_impl.is_some() {
                        return Err(syn::Error::new_spanned(path, "fake_impl specified multiple times"));
                    }
                    fake_impl = Some(path);
                }
                FakeableArg::FakeConstructor(name) => {
                    if fake_constructor.is_some() {
                        return Err(syn::Error::new_spanned(&name, "fake_constructor specified multiple times"));
                    }
                    fake_constructor = Some(name.value());
                }
                FakeableArg::GenerateMockallFake(enabled) => {
                    if generate_mockall_fake.is_some() {
                        return Err(syn::Error::new_spanned(&enabled, "generate_mockall_fake specified multiple times"));
                    }
                    generate_mockall_fake = Some(enabled.value);
                }
                FakeableArg::MockallFakeModule(module) => {
                    if mockall_fake_module.is_some() {
                        return Err(syn::Error::new_spanned(&module, "mockall_fake_module specified multiple times"));
                    }
                    mockall_fake_module = Some(module.value());
                }
                FakeableArg::MockallFakeVisibility(value) => {
                    if mockall_fake_visibility.is_some() {
                        return Err(syn::Error::new_spanned(&value, "mockall_fake_visibility specified multiple times"));
                    }
                    let visibility = syn::parse_str(&value.value()).map_err(|_error| {
                        syn::Error::new_spanned(
                            &value,
                            "mockall_fake_visibility must be a Rust visibility, or an empty string for private",
                        )
                    })?;
                    mockall_fake_visibility = Some(visibility);
                }
            }
        }

        // Default to "test-util" if not specified, per M-TEST-UTIL:
        // https://microsoft.github.io/rust-guidelines/guidelines/libs/resilience/index.html#M-TEST-UTIL
        let fakes_feature = fakes_feature.unwrap_or_else(|| Some("test-util".to_string()));

        Ok(Self {
            fakes_feature,
            fake_impl,
            fake_constructor,
            generate_mockall_fake,
            #[cfg(any(test, feature = "mockall"))]
            mockall_fake_module,
            mockall_fake_visibility,
        })
    }
}

#[derive(Debug, Clone)]
enum FakeableArg {
    FakesFeature(Lit),
    FakeImpl(Path),
    FakeConstructor(LitStr),
    GenerateMockallFake(LitBool),
    MockallFakeModule(LitStr),
    MockallFakeVisibility(LitStr),
}

impl Parse for FakeableArg {
    fn parse(input: ParseStream) -> Result<Self> {
        let name: Ident = input.parse()?;
        input.parse::<Token![=]>()?;

        match name.to_string().as_str() {
            "fakes_feature" | "fakes_attribute" => {
                let value: Lit = input.parse()?;
                Ok(Self::FakesFeature(value))
            }
            "fake_impl" => {
                let path: Path = input.parse()?;
                Ok(Self::FakeImpl(path))
            }
            "fake_constructor" => {
                let value: LitStr = input.parse()?;
                validate_identifier(&value, "fake_constructor")?;
                Ok(Self::FakeConstructor(value))
            }
            "generate_mockall_fake" => {
                // Only accept boolean true
                let lookahead = input.lookahead1();
                if lookahead.peek(syn::LitBool) {
                    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "The preceding lookahead proves the next token is the same LitBool that is parsed here.")]
                    let value: syn::LitBool = input.parse()?;
                    if value.value {
                        Ok(Self::GenerateMockallFake(value))
                    } else {
                        Err(syn::Error::new_spanned(value, "generate_mockall_fake must be true"))
                    }
                } else {
                    Err(syn::Error::new(input.span(), "generate_mockall_fake must be true"))
                }
            }
            "mockall_fake_module" => {
                let value: LitStr = input.parse()?;
                if value.value() != "." {
                    validate_identifier(&value, "mockall_fake_module")?;
                }
                Ok(Self::MockallFakeModule(value))
            }
            "mockall_fake_visibility" => Ok(Self::MockallFakeVisibility(input.parse()?)),
            _ => Err(syn::Error::new_spanned(
                name,
                "unknown argument; expected fakes_feature (or fakes_attribute), fake_impl, fake_constructor, generate_mockall_fake, mockall_fake_module, or mockall_fake_visibility",
            )),
        }
    }
}

fn validate_identifier(value: &LitStr, argument: &str) -> Result<()> {
    syn::parse_str::<Ident>(&value.value())
        .map(|_| ())
        .map_err(|_error| syn::Error::new_spanned(value, format!("{argument} must be a valid Rust identifier")))
}
