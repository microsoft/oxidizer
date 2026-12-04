// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Implementation of the `#[event(...)]` attribute macro.
//!
//! Two phases:
//! 1. **Parse phase**: parse the `#[event(...)]` arguments and the annotated
//!    `ItemStruct` (with its sibling log/metric helper attributes) into
//!    intermediate structs.
//! 2. **Code generation phase**: generate a `TokenStream` (the re-emitted struct
//!    plus its `VisitFields` and `Event` impls) from the parsed definitions.
//!
//! See the [`event`](macro@crate::event) attribute macro documentation for the full
//! attribute syntax reference.

use std::borrow::Cow;

use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote};
use smallvec::SmallVec;
use syn::ext::IdentExt as _;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Attribute, Error, Expr, Field, Fields, Generics, Ident, ItemStruct, LitStr, Meta, Result, Token, Type};

use crate::field_attrs::{
    Dimension, FieldRedaction, IfNone, LogRouting, MetricRouting, SharedFieldAttrs, is_borrowed_str, is_mutable_reference_type,
    is_reference_type, option_inner_type,
};

// ================================================================================================
// Attribute argument structs
// ================================================================================================

/// Parsed definition of an event struct.
struct EventDef<'a> {
    ident: &'a Ident,
    /// The canonical event name from `#[event("...")]`.
    event_name: &'a str,
    generics: &'a Generics,
    log: Option<LogArgs>,
    /// Event-level metric (a fieldless `#[counter]`), which records `1` per
    /// emission. Always a counter instrument.
    metric: Option<EventMetric>,
    disabled: bool,
    fields: Vec<FieldDef<'a>>,
}

/// Arguments to the `#[event("name" [, disabled])]` attribute macro.
#[derive(Debug)]
pub(crate) struct EventArgs {
    pub name: String,
    pub disabled: bool,
}

impl Parse for EventArgs {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let name: LitStr = input.parse().map_err(|err| {
            Error::new(
                err.span(),
                "`#[event(...)]` requires a string event name, e.g. `#[event(\"http.request\")]`",
            )
        })?;
        let mut disabled = false;
        while input.peek(Token![,]) {
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "The loop condition proves the exact comma token that this parse consumes.")]
            input.parse::<Token![,]>()?;
            if input.is_empty() {
                // #[gamma::skip(loop.break_to_continue, tag = "equivalent", reason = "An empty stream cannot contain the comma required by the next loop iteration.")]
                break;
            }
            let flag: Ident = input.parse()?;
            if flag == "disabled" {
                disabled = true;
            } else {
                return Err(Error::new_spanned(
                    &flag,
                    format!("unknown `#[event(...)]` flag `{flag}`; expected `disabled`"),
                ));
            }
        }
        Ok(Self {
            name: name.value(),
            disabled,
        })
    }
}

/// Resolved `#[<severity>(...)]` log declaration. The severity comes from the
/// attribute name; the optional positional string is the log body/message.
struct LogArgs {
    severity: SeverityKind,
    name: Option<String>,
    message: Option<String>,
}

/// Parsed body of a `#[<severity>("message" [, name = "..."])]` attribute.
struct LogAttrBody {
    message: Option<String>,
    name: Option<String>,
}

impl Parse for LogAttrBody {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let mut message = None;
        if input.peek(LitStr) {
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "peek proves the exact LitStr token parsed here.")]
            message = Some(input.parse::<LitStr>()?.value());
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        let mut name = None;
        let named = Punctuated::<NamedStr, Token![,]>::parse_terminated(input)?;
        for NamedStr { key, value } in named {
            if key == "name" {
                set_str_once(&mut name, value, &key, "name")?;
            } else {
                return Err(Error::new_spanned(&key, format!("unknown log option `{key}`; expected `name`")));
            }
        }
        Ok(Self { message, name })
    }
}

/// Resolved struct-level instrument declaration.
///
/// `kind` selects the instrument type (`counter`, `updown_counter`, `gauge`, or
/// `histogram`) and is taken from the attribute name (`#[gauge(...)]`).
///
/// `field` names the struct field whose value the instrument records, written as
/// the leading positional identifier (`#[histogram(duration_ms, ...)]`). It is
/// optional for `counter` (a fieldless counter records `1` per emission) and
/// required for every other instrument kind.
///
/// `name` overrides the instrument's metric name (defaults to the event name).
/// `desc` and `unit` supply the corresponding OpenTelemetry metadata. `boundaries`
/// supplies the bucket boundaries of a `histogram`.
struct InstrumentArgs {
    kind: InstrumentKindValue,
    field: Option<Ident>,
    name: Option<String>,
    description: Option<String>,
    unit: Option<String>,
    boundaries: Option<Expr>,
}

/// Parsed body of a `#[<kind>([field] [, name = ...] [, desc = ...] [, unit = ...] [, boundaries = ...])]`
/// metric attribute (the instrument `kind` comes from the attribute name).
struct MetricAttrBody {
    field: Option<Ident>,
    name: Option<String>,
    description: Option<String>,
    unit: Option<String>,
    boundaries: Option<Expr>,
}

impl Parse for MetricAttrBody {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        // A leading bare identifier (not `ident = ...`) is the positional field.
        let mut field = None;
        if input.peek(Ident) && !input.peek2(Token![=]) {
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "peek proves the exact Ident token parsed here.")]
            field = Some(input.parse()?);
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        let mut name = None;
        let mut description = None;
        let mut unit = None;
        let mut boundaries = None;
        let options = Punctuated::<MetricOption, Token![,]>::parse_terminated(input)?;
        for option in options {
            match option {
                MetricOption::Text(NamedStr { key, value }) => match key.to_string().as_str() {
                    "name" => set_str_once(&mut name, value, &key, "name")?,
                    "desc" => set_str_once(&mut description, value, &key, "desc")?,
                    "unit" => set_str_once(&mut unit, value, &key, "unit")?,
                    other => {
                        return Err(Error::new_spanned(
                            &key,
                            format!("unknown metric option `{other}`; expected `name`, `desc`, `unit`, or `boundaries`"),
                        ));
                    }
                },
                MetricOption::Boundaries { key, value } => {
                    if boundaries.is_some() {
                        return Err(Error::new_spanned(key, "duplicate `boundaries` setting"));
                    }
                    boundaries = Some(*value);
                }
            }
        }
        Ok(Self {
            field,
            name,
            description,
            unit,
            boundaries,
        })
    }
}

/// One `key = value` option of a metric attribute. `boundaries` takes an expression of type
/// `&'static [f64]`, every other option a string.
enum MetricOption {
    Text(NamedStr),
    Boundaries { key: Ident, value: Box<Expr> },
}

impl Parse for MetricOption {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let key: Ident = input.parse()?;
        input.parse::<Token![=]>()?;
        if key == "boundaries" {
            return Ok(Self::Boundaries {
                key,
                value: Box::new(input.parse()?),
            });
        }
        let value: LitStr = input.parse()?;
        Ok(Self::Text(NamedStr { key, value: value.value() }))
    }
}

/// A `key = "value"` pair used inside log and metric attribute bodies.
struct NamedStr {
    key: Ident,
    value: String,
}

impl Parse for NamedStr {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let key: Ident = input.parse()?;
        input.parse::<Token![=]>()?;
        let value: LitStr = input.parse()?;
        Ok(Self { key, value: value.value() })
    }
}

/// Assigns `value` to `slot` if unset, otherwise reports a duplicate-`what` error.
fn set_str_once(slot: &mut Option<String>, value: String, key: &Ident, what: &str) -> Result<()> {
    if slot.is_some() {
        return Err(Error::new_spanned(key, format!("duplicate `{what}` setting")));
    }
    *slot = Some(value);
    Ok(())
}

/// A struct-level instrument declaration before it is resolved against the
/// event's fields.
struct MetricSpec<'a> {
    args: InstrumentArgs,
    /// The instrument attribute, retained for error spans.
    attr: &'a Attribute,
}

/// Event-level metric metadata (fieldless counter, records `1` per emission).
struct EventMetric {
    name: Option<String>,
    description: Option<String>,
    unit: Option<String>,
}

/// Metric metadata resolved onto a single field. The field's value is the
/// measurement recorded for the instrument.
struct FieldMetric {
    name: String,
    kind: InstrumentKindValue,
    description: Option<String>,
    unit: Option<String>,
    boundaries: Option<Expr>,
}

/// Parsed definition of a single field.
struct FieldDef<'a> {
    ident: &'a Ident,
    ty: &'a syn::Type,
    /// Log-signal routing for the field (logged by default under its own name).
    log: LogRouting,
    /// Metric-dimension routing for the field.
    metric_dimension: MetricRouting,
    /// `Some` when a struct-level instrument targets this field via `field = ...`.
    metric_value: Option<FieldMetric>,
    redaction: FieldRedaction,
    /// Behavior when an `Option<T>` field holds no value (`None`).
    if_none: IfNone,
    /// Set by `#[flatten]`: the value visits its own fields through `observed::VisitFields`.
    flatten: bool,
}

impl FieldDef<'_> {
    /// Returns the field's log key, or `None` when the field is excluded from
    /// the log signal. A field is logged under its own name by default. A
    /// flattened field has no key of its own.
    ///
    /// The name is unraw-ed, so a field written as `r#type` is logged under the
    /// domain key `type` rather than leaking Rust's raw-identifier escape into
    /// telemetry.
    fn log_key(&self) -> Option<Cow<'_, str>> {
        if self.flatten {
            return None;
        }
        match &self.log {
            LogRouting::Default => Some(Cow::Owned(self.ident.unraw().to_string())),
            LogRouting::Rename(name) => Some(Cow::Borrowed(name)),
            LogRouting::Exclude => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InstrumentKindValue {
    Counter,
    UpDownCounter,
    Gauge,
    Histogram,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum SeverityKind {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
}

impl SeverityKind {
    /// Maps a log-severity attribute name (`#[info]`, `#[warning]`, ...) to a
    /// severity, or `None` if the identifier is not a known severity.
    ///
    /// The `Warn` severity is spelled `warning` (not `warn`) because `warn` is a
    /// built-in lint attribute that cannot be used as a custom attribute.
    #[must_use]
    pub(crate) fn from_ident(ident: &Ident) -> Option<Self> {
        Some(match ident.to_string().as_str() {
            "trace" => Self::Trace,
            "debug" => Self::Debug,
            "info" => Self::Info,
            "warning" => Self::Warn,
            "error" => Self::Error,
            "fatal" => Self::Fatal,
            _ => return None,
        })
    }
}

impl ToTokens for SeverityKind {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let ident = match self {
            Self::Trace => "Trace",
            Self::Debug => "Debug",
            Self::Info => "Info",
            Self::Warn => "Warn",
            Self::Error => "Error",
            Self::Fatal => "Fatal",
        };
        format_ident!("{ident}").to_tokens(tokens);
    }
}

impl InstrumentKindValue {
    /// Maps a metric-kind attribute name (`#[counter]`, `#[gauge]`, ...) to an
    /// instrument kind, or `None` if the identifier is not a known kind.
    fn from_ident(ident: &Ident) -> Option<Self> {
        Some(match ident.to_string().as_str() {
            "counter" => Self::Counter,
            "updown_counter" => Self::UpDownCounter,
            "gauge" => Self::Gauge,
            "histogram" => Self::Histogram,
            _ => return None,
        })
    }
}

impl ToTokens for InstrumentKindValue {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        format_ident!("{}", self.variant_name()).to_tokens(tokens);
    }
}

impl InstrumentKindValue {
    /// The attribute spelling of the kind (`kind = <name>`), used in error
    /// messages. This is the lowercase `snake_case` form users write.
    fn attr_name(self) -> &'static str {
        match self {
            Self::Counter => "counter",
            Self::UpDownCounter => "updown_counter",
            Self::Gauge => "gauge",
            Self::Histogram => "histogram",
        }
    }

    /// The `InstrumentKind` enum variant name used in the generated
    /// `InstrumentKind::<name>` path.
    fn variant_name(self) -> &'static str {
        match self {
            Self::Counter => "Counter",
            Self::UpDownCounter => "UpDownCounter",
            Self::Gauge => "Gauge",
            Self::Histogram => "Histogram",
        }
    }
}

/// How a primitive numeric type may be used as a metric instrument's value.
///
/// Only types [`observed::Value`] can carry are listed. `u128`/`i128` are
/// deliberately absent: no telemetry backend represents them, so `Value` offers
/// no conversion and the macro rejects them with a dedicated diagnostic rather
/// than truncating.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum NumericKind {
    /// A signed integer: `i8`, `i16`, `i32`, `i64`, `isize`.
    SignedInt,
    /// An unsigned integer: `u8`, `u16`, `u32`, `u64`, `usize`.
    UnsignedInt,
    /// A float: `f32`, `f64`.
    Float,
}

/// Classifies a primitive numeric type, matched syntactically on the last path
/// segment (so `u64` and `std::primitive::u64` are recognized, but a type
/// aliased to an integer is not).
///
/// Returns `None` for non-numeric types,
/// unrecognized paths, and the unsupported 128-bit widths. Group and
/// parenthesis wrappers are transparent; `Option<T>` deliberately is **not**, so
/// an optional field can never satisfy an instrument's value-type requirement.
#[must_use]
pub(crate) fn numeric_kind(ty: &Type) -> Option<NumericKind> {
    let Type::Path(type_path) = strip_type_wrappers(ty) else {
        return None;
    };
    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "This type comes from a parsed event field; Syn requires parsed type paths to contain at least one segment.")]
    let ident = type_path.path.segments.last()?.ident.to_string();
    match ident.as_str() {
        "u8" | "u16" | "u32" | "u64" | "usize" => Some(NumericKind::UnsignedInt),
        "i8" | "i16" | "i32" | "i64" | "isize" => Some(NumericKind::SignedInt),
        "f32" | "f64" => Some(NumericKind::Float),
        _ => None,
    }
}

/// Returns true for the 128-bit integer widths, which are recognized only so
/// they can be rejected with a specific diagnostic instead of the generic
/// "not a supported numeric type" one.
#[must_use]
pub(crate) fn is_128_bit_int(ty: &Type) -> bool {
    let Type::Path(type_path) = strip_type_wrappers(ty) else {
        return false;
    };
    type_path
        .path
        .segments
        .last()
        .is_some_and(|s| matches!(s.ident.to_string().as_str(), "u128" | "i128"))
}

/// Strips transparent `Paren`/`Group` wrappers from a type.
#[must_use]
pub(crate) fn strip_type_wrappers(ty: &Type) -> &Type {
    match ty {
        Type::Paren(inner) => strip_type_wrappers(&inner.elem),
        Type::Group(inner) => strip_type_wrappers(&inner.elem),
        other => other,
    }
}

// ================================================================================================
// Parse phase
// ================================================================================================

fn parse_event_def<'a>(
    ident: &'a Ident,
    generics: &'a Generics,
    attrs: &'a [Attribute],
    fields_data: &'a Fields,
    args: &'a EventArgs,
) -> Result<EventDef<'a>> {
    match fields_data {
        Fields::Named(_) | Fields::Unit => {}
        Fields::Unnamed(_) => {
            return Err(Error::new_spanned(
                ident,
                "#[event] can only be applied to structs with named fields",
            ));
        }
    }

    let mut log: Option<LogArgs> = None;
    // Keep an event counter plus one field instrument inline instead of allocating
    // a Vec. Events with more instruments spill to the heap.
    let mut metric_specs: SmallVec<[MetricSpec; 2]> = SmallVec::new();

    for attr in attrs {
        let Some(ident) = attr.path().get_ident() else {
            continue;
        };
        if let Some(severity) = SeverityKind::from_ident(ident) {
            if log.is_some() {
                return Err(Error::new_spanned(
                    attr,
                    "only one log-severity attribute (`#[trace]`, `#[debug]`, `#[info]`, \
                     `#[warning]`, `#[error]`, `#[fatal]`) is allowed",
                ));
            }
            let body = parse_log_attr(attr)?;
            log = Some(LogArgs {
                severity,
                name: body.name,
                message: body.message,
            });
        } else if let Some(kind) = InstrumentKindValue::from_ident(ident) {
            let body = parse_metric_attr(attr)?;
            if body.boundaries.is_some() && !matches!(kind, InstrumentKindValue::Histogram) {
                return Err(Error::new_spanned(
                    attr,
                    format!("`boundaries` applies only to `#[histogram]`, not to `#[{}]`", kind.attr_name()),
                ));
            }
            metric_specs.push(MetricSpec {
                args: InstrumentArgs {
                    kind,
                    field: body.field,
                    name: body.name,
                    description: body.description,
                    unit: body.unit,
                    boundaries: body.boundaries,
                },
                attr,
            });
        }
    }

    let mut field_defs = Vec::with_capacity(fields_data.len());
    for field in fields_data {
        field_defs.push(parse_field_def(field)?);
    }

    let event_name = &args.name;
    let metric = resolve_metrics(metric_specs, &mut field_defs, event_name)?;

    Ok(EventDef {
        ident,
        event_name,
        generics,
        log,
        metric,
        disabled: args.disabled,
        fields: field_defs,
    })
}

/// Parses the body of a log-severity attribute (`#[info]`, `#[warning("body")]`, ...).
fn parse_log_attr(attr: &Attribute) -> Result<LogAttrBody> {
    match &attr.meta {
        Meta::Path(_) => Ok(LogAttrBody { message: None, name: None }),
        Meta::List(_) => attr.parse_args::<LogAttrBody>(),
        Meta::NameValue(_) => Err(Error::new_spanned(
            attr,
            "a log-severity attribute takes an optional message string and `name = \"...\"`, \
             not `= value`",
        )),
    }
}

/// Parses the body of a metric-kind attribute (`#[counter(...)]`, `#[gauge(f, ...)]`, ...).
fn parse_metric_attr(attr: &Attribute) -> Result<MetricAttrBody> {
    match &attr.meta {
        Meta::Path(_) => Ok(MetricAttrBody {
            field: None,
            name: None,
            // #[gamma::skip(option.none_to_some, tag = "equivalent", reason = "Generated metric metadata resolves both an absent description and an empty description to the same empty string.")]
            description: None,
            // #[gamma::skip(option.none_to_some, tag = "equivalent", reason = "Generated metric metadata resolves both an absent unit and an empty unit to the same empty string.")]
            unit: None,
            boundaries: None,
        }),
        Meta::List(_) => attr.parse_args::<MetricAttrBody>(),
        Meta::NameValue(_) => Err(Error::new_spanned(
            attr,
            "a metric attribute takes an optional field and `name`/`desc`/`unit`/`boundaries` options, \
             not `= value`",
        )),
    }
}

/// Resolves struct-level instrument declarations against the event's fields.
///
/// Each `#[<kind>(<field>, ...)]` attaches its instrument to the
/// named field (whose value becomes the measurement). A fieldless
/// `#[counter]` becomes the event-level metric that records `1`
/// per emission. In both cases the instrument's metric name defaults to the
/// event name; an explicit `name = "..."` overrides it. Returns the
/// event-level metric, if any.
fn resolve_metrics(specs: SmallVec<[MetricSpec<'_>; 2]>, fields: &mut [FieldDef<'_>], event_name: &str) -> Result<Option<EventMetric>> {
    let mut event_metric: Option<EventMetric> = None;

    for spec in specs {
        let MetricSpec { args, attr } = spec;
        let kind = args.kind;

        let Some(field_ident) = args.field else {
            // Fieldless instrument: only `counter` is allowed, and it
            // records `1` per emission as the event-level metric.
            if !matches!(kind, InstrumentKindValue::Counter) {
                return Err(Error::new_spanned(
                    attr,
                    format!(
                        "`#[{}(...)]` requires a field naming the struct field \
                         that holds the metric value, e.g. `#[{}(duration_ms)]`",
                        kind.attr_name(),
                        kind.attr_name(),
                    ),
                ));
            }
            if event_metric.is_some() {
                return Err(Error::new_spanned(
                    attr,
                    "only one event-level metric (a fieldless `#[counter]`) is allowed",
                ));
            }
            event_metric = Some(EventMetric {
                name: args.name,
                description: args.description,
                unit: args.unit,
            });
            continue;
        };

        let field = fields.iter_mut().find(|f| f.ident == &field_ident).ok_or_else(|| {
            Error::new_spanned(
                attr,
                format!(
                    "`#[{}({field_ident})]` references field \
                         `{field_ident}`, which does not exist in the struct",
                    kind.attr_name(),
                ),
            )
        })?;

        if field.flatten {
            return Err(Error::new_spanned(
                attr,
                format!(
                    "`#[{}({field_ident})]` cannot record field `{field_ident}`: a `#[flatten]` field holds \
                     fields, not a measurement",
                    kind.attr_name(),
                ),
            ));
        }
        if field.metric_value.is_some() {
            return Err(Error::new_spanned(
                attr,
                format!("field `{field_ident}` already has a metric instrument"),
            ));
        }
        if field.metric_dimension.is_dimension() {
            return Err(Error::new_spanned(
                attr,
                format!(
                    "field `{field_ident}` cannot be both a metric value and a metric dimension \
                     (`#[dimension(metric = ...)]`)",
                ),
            ));
        }
        // An instrument records a measurement on every emission, so its value field must always
        // hold one. For an `Option<T>` the `#[if_none(...)]` default fills `None` with a
        // placeholder *string*, which is not a valid measurement for a numeric instrument -- the
        // downstream processor would then either drop the point or fail on the type mismatch.
        if option_inner_type(field.ty).is_some() {
            return Err(Error::new_spanned(
                attr,
                format!(
                    "`#[{}({field_ident})]` requires field `{field_ident}` to hold a value on \
                     every emission, but it is an `Option<T>`; a metric value cannot be optional. \
                     Use a non-optional field, or record it as a metric dimension instead \
                     (`#[dimension(metric = ...)]`)",
                    kind.attr_name(),
                ),
            ));
        }

        enforce_value_type(kind, field, attr)?;

        field.metric_value = Some(FieldMetric {
            name: args.name.unwrap_or_else(|| event_name.to_string()),
            kind,
            description: args.description,
            unit: args.unit,
            boundaries: args.boundaries,
        });
    }

    Ok(event_metric)
}

/// Enforces the metric value contract.
///
/// A metric instrument records a measurement on every emission, so its value
/// field has to arrive as a number. Two things can stop that, and both used to
/// pass validation and then drop the measurement at runtime:
///
/// - **Redaction.** Anything that is not `#[unredacted]` is rendered through
///   `Value::from_redacted`, which always produces a string. A metric processor
///   cannot take a measurement from a string.
/// - **The value type.** `Value` carries `i8`-`i64`/`isize`, `u8`-`u64`/`usize`
///   and `f32`/`f64`. Anything else - a string newtype, a bool, `u128`/`i128` -
///   has no numeric representation to record.
///
/// On top of that, `counter` requires an unsigned integer and `updown_counter`
/// a signed one; `gauge` and `histogram` accept any supported numeric type,
/// floats included. `Option<T>` never satisfies any of these, but it is
/// rejected earlier with a dedicated diagnostic.
fn enforce_value_type(kind: InstrumentKindValue, field: &FieldDef<'_>, attr: &syn::Attribute) -> Result<()> {
    let field_ident = &field.ident;
    let attr_name = kind.attr_name();

    if !matches!(field.redaction, FieldRedaction::Unredacted) {
        return Err(Error::new_spanned(
            attr,
            format!(
                "`#[{attr_name}({field_ident})]` requires field `{field_ident}` to be `#[unredacted]`; a classified value is \
                 rendered through the redaction engine as a string, which carries no measurement for the instrument to record",
            ),
        ));
    }

    if is_128_bit_int(field.ty) {
        return Err(Error::new_spanned(
            attr,
            format!(
                "`#[{attr_name}({field_ident})]` does not support 128-bit integers; no telemetry backend represents them, so \
                 `observed::Value` has no conversion. Use a 64-bit width instead",
            ),
        ));
    }

    let Some(actual) = numeric_kind(field.ty) else {
        return Err(Error::new_spanned(
            attr,
            format!(
                "`#[{attr_name}({field_ident})]` requires field `{field_ident}` to be a numeric type that \
                 `observed::Value` can carry (i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, f32, f64)",
            ),
        ));
    };

    // Counter and up-down counter narrow the accepted set by signedness;
    // gauge and histogram accept every supported numeric, so the checks above
    // are their whole contract. Pairing each kind with its diagnostic wording
    // here keeps the match exhaustive without a fourth, unreachable arm.
    let (required, word, examples) = match kind {
        InstrumentKindValue::Counter => (NumericKind::UnsignedInt, "unsigned", "u8, u16, u32, u64, usize"),
        InstrumentKindValue::UpDownCounter => (NumericKind::SignedInt, "signed", "i8, i16, i32, i64, isize"),
        InstrumentKindValue::Gauge | InstrumentKindValue::Histogram => return Ok(()),
    };

    if actual == required {
        return Ok(());
    }

    Err(Error::new_spanned(
        attr,
        format!("`#[{attr_name}(...)]` requires field `{field_ident}` to be a {word} integer type ({examples})"),
    ))
}

fn parse_field_def(field: &Field) -> Result<FieldDef<'_>> {
    let ident = field
        .ident
        .as_ref()
        .expect("parse_event_def rejects tuple structs before parsing fields");

    let mut shared = SharedFieldAttrs::default();
    let mut flatten = false;

    for attr in &field.attrs {
        if shared.try_parse(attr)? {
            // #[gamma::skip(loop.delete_continue, tag = "equivalent", reason = "Consumed shared attributes have names disjoint from `flatten` and from metric instruments, so the remaining checks cannot match them.")]
            continue;
        }
        if attr.path().is_ident("flatten") {
            if !matches!(&attr.meta, Meta::Path(_)) {
                return Err(Error::new_spanned(
                    attr,
                    "`#[flatten]` is a marker and does not accept arguments or a value",
                ));
            }
            if flatten {
                return Err(Error::new_spanned(attr, "duplicate `#[flatten]` attribute"));
            }
            flatten = true;
        } else if attr
            .path()
            .get_ident()
            .is_some_and(|i| InstrumentKindValue::from_ident(i).is_some())
        {
            return Err(Error::new_spanned(
                attr,
                "a metric instrument is a struct-level attribute; place it on the event struct \
                 and name this field positionally, e.g. `#[histogram(duration_ms)]`",
            ));
        }
    }

    if flatten && (shared.dimension.is_some() || shared.redaction.is_some() || shared.if_none.is_some()) {
        return Err(Error::new_spanned(
            field,
            "`#[flatten]` cannot be combined with `#[dimension]`, `#[unredacted]`, `#[data_class]` or `#[if_none]`; \
             the `observed::VisitFields` implementation of the value routes and redacts each of its fields",
        ));
    }

    let (log, metric_dimension) = match shared.dimension {
        Some(Dimension { log, metric }) => (log, metric),
        None => (LogRouting::Default, MetricRouting::None),
    };

    if shared.if_none.is_some() && option_inner_type(&field.ty).is_none() {
        return Err(Error::new_spanned(field, "`#[if_none(...)]` is only valid on `Option<T>` fields"));
    }

    // A field is read through `&self` while the event is visited, so an exclusive
    // borrow can never be handed out. Rejecting it here names the field; letting it
    // through fails later inside the expansion, against generated code the author
    // never wrote. `Option<&mut T>` is checked too, because the inner type is what
    // the visit body dereferences.
    reject_mutable_reference(field)?;

    Ok(FieldDef {
        ident,
        ty: &field.ty,
        log,
        metric_dimension,
        metric_value: None,
        redaction: shared.redaction.unwrap_or_default(),
        if_none: shared.if_none.unwrap_or_default(),
        flatten,
    })
}

/// Rejects an event field that is (or wraps) a mutable reference.
fn reject_mutable_reference(field: &Field) -> Result<()> {
    let inner = option_inner_type(&field.ty);
    let inspected = inner.unwrap_or(&field.ty);
    if !is_mutable_reference_type(inspected) {
        return Ok(());
    }
    let wrapper = if inner.is_some() { "`Option<&mut T>` field" } else { "field" };
    Err(Error::new_spanned(
        &field.ty,
        format!(
            "an event {wrapper} cannot hold a mutable reference; event fields are read through `&self` when the event is \
             visited, so they support only shared references. Use `&T` instead of `&mut T`",
        ),
    ))
}

// ================================================================================================
// Code generation
// ================================================================================================

/// Entry point for `#[event("name" [, disabled])]`.
///
/// Consumes the struct's log/metric/field helper attributes, strips them from
/// the re-emitted struct, and appends the generated `VisitFields` and `Event` impls. Because the
/// attribute macro expands before its sibling attributes are resolved, the
/// helper attributes never need to resolve as real macros. (The `warn` severity
/// is spelled `#[warning(...)]` to avoid the built-in `warn` lint attribute,
/// which rustc validates before macro expansion.)
pub(crate) fn event_attr(attr: TokenStream, item: TokenStream) -> Result<TokenStream> {
    let args: EventArgs = syn::parse2(attr)?;
    let item_struct: ItemStruct = syn::parse2(item)?;
    let impl_tokens = generate_event(
        &item_struct.ident,
        &item_struct.generics,
        &item_struct.attrs,
        &item_struct.fields,
        &args,
    )?;
    let cleaned = strip_helper_attrs(item_struct);
    Ok(quote! {
        #cleaned
        #impl_tokens
    })
}

/// Generates just the `VisitFields` and `Event` trait impls (without re-emitting the struct).
pub(crate) fn generate_event(
    ident: &Ident,
    generics: &Generics,
    attrs: &[Attribute],
    fields: &Fields,
    args: &EventArgs,
) -> Result<TokenStream> {
    let def = parse_event_def(ident, generics, attrs, fields, args)?;
    validate_message_placeholders(&def)?;
    Ok(generate_event_impl(&def))
}

/// Returns whether `attr` is a struct-level helper consumed by `#[event]`
/// (a log-severity or metric-kind attribute) that must be stripped from the
/// re-emitted struct.
fn is_event_helper_attr(attr: &Attribute) -> bool {
    attr.path()
        .get_ident()
        .is_some_and(|ident| SeverityKind::from_ident(ident).is_some() || InstrumentKindValue::from_ident(ident).is_some())
}

/// Returns whether `attr` is a field-level helper (`#[dimension]`, `#[unredacted]`,
/// `#[data_class]`, `#[if_none]`, `#[flatten]`) that must be stripped from the re-emitted struct.
fn is_field_helper_attr(attr: &Attribute) -> bool {
    // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "The membership test uses any; order does not affect whether the attribute name is present.")]
    ["dimension", "unredacted", "data_class", "if_none", "flatten"]
        .iter()
        .any(|name| attr.path().is_ident(name))
}

/// Removes the `observed` helper attributes from the struct and its fields so the
/// re-emitted definition compiles without the (now consumed) attributes.
#[must_use]
pub(crate) fn strip_helper_attrs(mut item: ItemStruct) -> ItemStruct {
    item.attrs.retain(|attr| !is_event_helper_attr(attr));
    // `parse_event_def` rejects a tuple struct, and `event_attr` propagates that before reaching
    // here, so named fields (or none at all) are the only shapes that arrive.
    if let Fields::Named(fields) = &mut item.fields {
        for field in &mut fields.named {
            field.attrs.retain(|attr| !is_field_helper_attr(attr));
        }
    }
    item
}

/// Validates that all `{placeholder}` references in the log message correspond to
/// existing log attribute names. The attribute name is the `#[dimension(log = "...")]`
/// override if present, otherwise the field identifier. Excluded fields are not
/// valid targets.
fn validate_message_placeholders(def: &EventDef<'_>) -> Result<()> {
    let Some(message) = def.log.as_ref().and_then(|l| l.message.as_deref()) else {
        return Ok(());
    };

    // Quick scan: skip validation if there are no placeholders at all.
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "Without an opening brace the subsequent placeholder loop executes zero times and returns the same Ok result.")]
    if !message.contains('{') {
        return Ok(());
    }

    // Collect valid log key names.
    let log_key_names: Vec<_> = def.fields.iter().filter_map(FieldDef::log_key).collect();

    // Extract placeholders from the message template: substrings inside `{...}`.
    // Using `split_once` (rather than index arithmetic) keeps the scan free of
    // off-by-one offsets.
    let mut rest = message;
    while let Some((_, after_open)) = rest.split_once('{') {
        // Escaped `{{` — skip the second brace and keep scanning.
        if let Some(stripped) = after_open.strip_prefix('{') {
            // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            rest = stripped;
            continue;
        }
        // An unterminated `{` (no closing brace) is ignored.
        let Some((placeholder, remainder)) = after_open.split_once('}') else {
            // #[gamma::skip(loop.break_to_continue, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            break;
        };
        if !placeholder.is_empty() && !log_key_names.iter().any(|name| name == placeholder) {
            return Err(Error::new_spanned(
                def.ident,
                format!(
                    "log message references `{{{placeholder}}}` but no log attribute with that \
                     name exists; available attributes: [{}]",
                    log_key_names.join(", "),
                ),
            ));
        }
        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        rest = remainder;
    }

    Ok(())
}

/// Builds the `Option<LogDescription>` expression for the event's log signal
/// (or `None` when the event declares no severity attribute).
fn log_description_expr(def: &EventDef<'_>) -> TokenStream {
    let Some(log) = &def.log else {
        return quote! { ::core::option::Option::None };
    };
    let log_name = log.name.as_deref().unwrap_or(def.event_name);
    let severity = log.severity;
    let body_expr = if let Some(b) = &log.message {
        quote! { ::core::option::Option::Some(#b) }
    } else {
        quote! { ::core::option::Option::None }
    };
    quote! {
        ::core::option::Option::Some(
            ::observed::__private::log_description(
                #log_name,
                ::observed::Severity::#severity,
                #body_expr,
            )
        )
    }
}

/// Whether this field is routed to at least one signal.
///
/// [`generate_field_visit`] emits no code for a field that reaches neither, and
/// [`event_predicates`] adds no redaction bounds for one. Both call this so the
/// `where` clause always covers exactly the fields the body visits - when the
/// two drifted apart, the impl demanded bounds it never used and generic events
/// stopped compiling.
fn field_reaches_signal(field: &FieldDef<'_>, has_log: bool) -> bool {
    let routed_to_log = has_log && !matches!(field.log, LogRouting::Exclude);
    let routed_to_metric = field.metric_value.is_some() || field.metric_dimension.is_dimension();
    routed_to_log || routed_to_metric
}

/// Collects the `where` predicates the generated `VisitFields` and `Event` impls rely on.
///
/// `Event: Send + Sync` needs every generic field type to be `Send + Sync` -
/// the auto traits then carry `Self` - and each getter needs the bounds of its
/// own redaction path. A flattened field instead needs its type to implement
/// `observed::VisitFields`. Concrete field types are skipped; the compiler resolves
/// those without help.
///
/// The redaction bounds are added only for fields that reach a signal, since a
/// field routed nowhere generates no code to bound - which a metric-only event
/// does to every one of its non-dimension fields.
fn event_predicates(def: &EventDef<'_>) -> Vec<syn::WherePredicate> {
    let params = crate::field_attrs::type_param_idents(def.generics);
    let has_log = def.log.is_some();
    let mut predicates = Vec::new();
    for field in &def.fields {
        let ty = field.ty;
        let generic = crate::field_attrs::mentions_any_type_param(ty, &params);
        if field.flatten {
            if generic {
                predicates.push(syn::parse_quote!(#ty: ::observed::VisitFields));
            }
        } else if field_reaches_signal(field, has_log) {
            predicates.extend(crate::field_attrs::field_predicates(field.ty, &field.redaction, &params));
        }
        if generic {
            predicates.push(syn::parse_quote!(#ty: ::core::marker::Send + ::core::marker::Sync));
        }
    }
    predicates
}

fn generate_event_impl(def: &EventDef<'_>) -> TokenStream {
    let struct_ident = &def.ident;

    // Event identity comes from the required `#[event("...")]` attribute.
    let event_name = &def.event_name;

    // Add 'static bound to type parameters so TypeId::of works.
    let mut generics_with_static = def.generics.clone();
    for param in &mut generics_with_static.params {
        if let syn::GenericParam::Type(tp) = param {
            tp.bounds.push(syn::TypeParamBound::Lifetime(syn::Lifetime::new(
                "'static",
                proc_macro2::Span::call_site(),
            )));
        }
    }

    // Spell out the obligations the generated body relies on, so a generic event
    // reports them against the caller's type instead of failing inside the
    // expansion.
    crate::field_attrs::extend_where_clause(&mut generics_with_static, event_predicates(def));

    let (impl_generics, ty_generics, where_clause) = generics_with_static.split_for_impl();

    // Build type args with 'static substituted for lifetime params (lifetimes
    // are erased at runtime, so TypeId is the same regardless of actual lifetime).
    let static_type_args: Vec<_> = def
        .generics
        .params
        .iter()
        .map(|p| match p {
            syn::GenericParam::Lifetime(_) => quote! { 'static },
            syn::GenericParam::Type(tp) => {
                let ident = &tp.ident;
                quote! { #ident }
            }
            syn::GenericParam::Const(cp) => {
                let ident = &cp.ident;
                quote! { #ident }
            }
        })
        .collect();
    let type_id_args = if static_type_args.is_empty() {
        quote! {}
    } else {
        quote! { <#(#static_type_args),*> }
    };
    let type_id_expr = quote! {
        ::core::option::Option::Some(
            ::core::any::TypeId::of::<#struct_ident #type_id_args>()
        )
    };

    let log_expr = log_description_expr(def);

    let metric_expr = if let Some(metric) = &def.metric {
        let instrument_name = metric.name.as_deref().unwrap_or(def.event_name);
        let description = metric.description.as_deref().unwrap_or("");
        let unit = metric.unit.as_deref().unwrap_or("");
        // A fieldless event-level metric is always a counter (records `1`).
        quote! {
            ::core::option::Option::Some(
                ::observed::__private::metric_description(
                    #instrument_name,
                    ::observed::metadata::InstrumentKind::Counter,
                    #description,
                    #unit,
                    ::observed::metadata::MetricValueKind::U64,
                )
            )
        }
    } else {
        quote! { ::core::option::Option::None }
    };

    // A flattened value decides its own fields, so its type tells whether they can include measurements.
    let direct_field_metrics = def.fields.iter().any(|f| f.metric_value.is_some());
    let flattened_types = def.fields.iter().filter(|f| f.flatten).map(|f| f.ty);
    let has_field_metrics = quote! {
        #direct_field_metrics #(|| <#flattened_types as ::observed::VisitFields>::CONTAINS_METRICS)*
    };
    let disabled = def.disabled;
    let has_log = def.log.is_some();

    let visit_fields_body = generate_visit_fields_body(&def.fields, has_log);
    let fields = def
        .fields
        .iter()
        .filter(|field| !field.flatten && field_reaches_signal(field, has_log))
        .map(|field| generate_field_descriptor(field, has_log));
    let description = quote! {
        ::observed::__private::event_description(
            #event_name, #type_id_expr, #log_expr, #metric_expr, #disabled,
            &::observed::__private::event_fields([#(#fields),*]),
        )
    };
    let description = if def.fields.iter().any(|field| field.flatten) {
        quote! { ::observed::__private::with_field_metrics(#description, #has_field_metrics) }
    } else {
        description
    };

    quote! {
        const _: () = {
            impl #impl_generics ::observed::VisitFields for #struct_ident #ty_generics #where_clause {
                const CONTAINS_METRICS: bool = #has_field_metrics;

                fn visit_fields(
                    &self,
                    visitor: &mut ::observed::processing::FieldVisitorFn<'_>,
                ) -> ::core::ops::ControlFlow<()> {
                    #visit_fields_body
                    ::core::ops::ControlFlow::Continue(())
                }
            }

            impl #impl_generics ::observed::Event for #struct_ident #ty_generics #where_clause {
                const DESCRIPTION: ::observed::metadata::EventDescription =
                    #description;
            }
        };
    }
}

fn generate_visit_fields_body(fields: &[FieldDef<'_>], has_log: bool) -> TokenStream {
    let mut index = 0;
    fields
        .iter()
        .filter(|field| field.flatten || field_reaches_signal(field, has_log))
        .map(|field| {
            if field.flatten {
                let ident = field.ident;
                quote! { ::observed::__private::visit_flattened(&self.#ident, visitor)?; }
            } else {
                let visit = generate_field_visit(field, index);
                index += 1;
                visit
            }
        })
        .collect()
}

fn generate_field_descriptor(field: &FieldDef<'_>, has_log: bool) -> TokenStream {
    // Unraw-ed so a field written as `r#type` is exported under the domain key `type`.
    let default_key = field.ident.unraw().to_string();

    // Log routing
    let log_key = if !has_log {
        None
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "FieldDef::log_key returns exactly the same unraw field name for Default routing; only Cow ownership differs.")]
    } else if matches!(field.log, LogRouting::Default) {
        Some(Cow::Borrowed(default_key.as_str()))
    } else {
        field.log_key()
    };
    let log_entry = if let Some(key) = &log_key {
        quote! { ::core::option::Option::Some(::observed::__private::log_field(#key)) }
    } else {
        quote! { ::core::option::Option::None }
    };

    // Metric routing
    let metric_entry = if let Some(decl) = &field.metric_value {
        let name = &decl.name;
        let kind = decl.kind;
        let description = decl.description.as_deref().unwrap_or("");
        let unit = decl.unit.as_deref().unwrap_or("");
        let representation = match numeric_kind(field.ty) {
            Some(NumericKind::UnsignedInt) => format_ident!("U64"),
            Some(NumericKind::SignedInt) => format_ident!("I64"),
            Some(NumericKind::Float) => format_ident!("F64"),
            None => unreachable!("instrument value types are validated before code generation"),
        };
        let metric = quote! {
            ::observed::__private::metric_description(
                #name,
                ::observed::metadata::InstrumentKind::#kind,
                #description,
                #unit,
                ::observed::metadata::MetricValueKind::#representation,
            )
        };
        let metric = if let Some(boundaries) = &decl.boundaries {
            quote! { ::observed::__private::with_boundaries(#metric, #boundaries) }
        } else {
            metric
        };
        quote! {
            ::core::option::Option::Some(::observed::__private::metric_field(
                #default_key,
                ::core::option::Option::Some(#metric),
            ))
        }
    } else if let Some(key) = field.metric_dimension.resolve_key(&default_key) {
        quote! { ::core::option::Option::Some(::observed::__private::metric_field(#key, ::core::option::Option::None)) }
    } else {
        quote! { ::core::option::Option::None }
    };

    quote! { ::observed::__private::field_descriptor(#default_key, #log_entry, #metric_entry) }
}

fn generate_field_visit(field: &FieldDef<'_>, index: usize) -> TokenStream {
    let field_ident = field.ident;
    let descriptor = quote! { &<Self as ::observed::Event>::DESCRIPTION.fields()[#index] };

    // `Option<T>` fields dispatch on `#[if_none(...)]`: a `None` value is
    // either dropped or replaced with a placeholder string (default `"n/a"`).
    if let Some(inner_ty) = option_inner_type(field.ty) {
        return generate_option_field_visit(field, inner_ty, &descriptor);
    }

    let owned = || quote! { self.#field_ident.clone() };
    let by_ref = || {
        if is_reference_type(field.ty) {
            // The field is already a reference, so do not add a second borrow.
            quote! { self.#field_ident }
        } else {
            quote! { &self.#field_ident }
        }
    };
    let value = value_expr(&field.redaction, owned, by_ref, &quote! { engine }, is_borrowed_str(field.ty));
    let getter = if matches!(field.redaction, FieldRedaction::Unredacted) {
        quote! { |_| #value }
    } else {
        quote! { |engine| #value }
    };

    quote! {
        {
            visitor(#descriptor, & #getter )?;
        }
    }
}

/// Builds the `::observed::Value::…` expression for a field value.
///
/// All generated paths are fully qualified: the consumer's `#[data_class(...)]`
/// expression is interpolated into this output, so importing `Value` here would
/// shadow a consumer type of the same name and break otherwise valid input.
///
/// `owned` builds tokens for an owned `T` (for the `Into<Value>` path).
/// `by_ref` builds tokens for `&T` (for both redaction paths).
/// Only the selected builder runs. `engine` names the redaction engine bound
/// in the enclosing closure. The same helper drives optional and non-optional
/// fields, so the three redaction variants are defined once.
fn value_expr(
    redaction: &FieldRedaction,
    owned: impl FnOnce() -> TokenStream,
    by_ref: impl FnOnce() -> TokenStream,
    engine: &TokenStream,
    borrowed_str: bool,
) -> TokenStream {
    match redaction {
        // A borrowed `&str` cannot be stored by reference, so the macro spells
        // out the copy that `Value` has no `From<&str>` impl to hide.
        FieldRedaction::Unredacted if borrowed_str => {
            let by_ref = by_ref();
            quote! { ::observed::Value::from(::std::sync::Arc::<str>::from(#by_ref)) }
        }
        FieldRedaction::Unredacted => {
            let owned = owned();
            quote! { ::observed::Value::from(#owned) }
        }
        // `Sensitive<T>` is `RedactedDisplay` whenever `T: Display`, and a
        // reference to a `Display` type is itself `Display`, so the classified
        // value can be borrowed rather than cloned. `from_redacted` only
        // borrows the temporary `Sensitive`, so nothing needs to own the value.
        FieldRedaction::DataClass(expr) => {
            let by_ref = by_ref();
            quote! {
                ::observed::Value::from_redacted(
                    &::observed::__private::Sensitive::new(#by_ref, #expr),
                    #engine)
            }
        }
        FieldRedaction::Default => {
            let by_ref = by_ref();
            quote! { ::observed::Value::from_redacted(#by_ref, #engine) }
        }
    }
}

/// Generates the field-visit block for an `Option<T>` field.
///
/// - When the field is `Some(v)`, the inner value is captured exactly like a
///   non-optional field of type `T`.
/// - When the field is `None`, behavior follows `#[if_none(...)]`:
///   [`Drop`](IfNone::Drop) skips the field entirely (`visitor` is never
///   called), while [`Fill`](IfNone::Fill) records the placeholder string
///   in place of the missing value.
fn generate_option_field_visit(field: &FieldDef<'_>, inner_ty: &syn::Type, descriptor: &TokenStream) -> TokenStream {
    let field_ident = &field.ident;
    let inner_is_ref = is_reference_type(inner_ty);
    let engine = quote! { _engine };

    // `self.field.as_ref()` yields `Option<&inner>`, binding `__val: &inner`.
    // For `Value::from_redacted` we need `&T`: when the inner type is already a reference
    // (`__val: &&T`) we deref once; otherwise `__val: &T` is used directly. The
    // owned form clones an owned inner, or copies the reference for a reference inner.
    let val_owned = || {
        if inner_is_ref {
            quote! { *__val }
        } else {
            quote! { __val.clone() }
        }
    };
    let val_ref = || {
        if inner_is_ref {
            quote! { *__val }
        } else {
            quote! { __val }
        }
    };
    let some_value = value_expr(&field.redaction, val_owned, val_ref, &engine, is_borrowed_str(inner_ty));

    match &field.if_none {
        // `drop`: omit the field entirely when `None`.
        IfNone::Drop => quote! {
            if let ::core::option::Option::Some(__val) = self.#field_ident.as_ref() {
                visitor(#descriptor, &|_engine| #some_value )?;
            }
        },
        // Fill: record the placeholder string in place of a missing value.
        IfNone::Fill(placeholder) => quote! {
            {
                match self.#field_ident.as_ref() {
                    ::core::option::Option::Some(__val) => {
                        visitor(#descriptor, &|_engine| #some_value )?;
                    }
                    ::core::option::Option::None => {
                        visitor(#descriptor, &|_| ::observed::Value::from(#placeholder))?;
                    }
                }

            }
        },
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod metric_tests;
