// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Derives the `Escape` trait for newtype wrappers around URI-escaped types.
///
/// This derive macro implements `Escape` for tuple structs with exactly one field.
/// The implementation calls `escape()` on the inner type, making it suitable for
/// use in URI templates with standard `{param}` (percent-encoded) placeholders.
///
/// # Requirements
///
/// - Must be a tuple struct (newtype pattern) with exactly one field
/// - The inner type must implement [`Escape`]
///
/// # Examples
///
/// ```
/// # use templated_uri::{Escape, EscapedString};
/// #[derive(Escape)]
/// struct UserId(EscapedString);
/// ```
///
/// This allows `UserId` to be used in URI templates where it will be properly encoded.
pub use templated_uri_macros::Escape;
/// Derives [`Raw`](crate::Raw) for a newtype, delegating to the inner
/// field's [`Display`](std::fmt::Display) impl.
///
/// Use this for types meant to fill RFC 6570 reserved-expansion placeholders (`{+param}`),
/// where reserved characters like `/` must be emitted verbatim rather than percent-encoded.
/// For ordinary `{param}` placeholders, derive [`Escape`] instead.
///
/// # Requirements
///
/// - Must be a tuple struct (newtype pattern) with exactly one field
/// - The inner type must implement [`Display`](std::fmt::Display)
///
/// # Examples
///
/// ```
/// use templated_uri::Raw;
///
/// #[derive(Raw)]
/// struct PathSegment(String);
/// ```
pub use templated_uri_macros::Raw;
/// Generates URI templating and data privacy implementations for structs and enums.
///
/// This macro processes RFC 6570 URI templates and generates implementations for:
/// - `PathAndQueryTemplate`: Methods for URI template expansion and formatting
/// - `Debug`: Custom debug representation showing the template
/// - `RedactedDisplay`: Data privacy-aware display with selective field redaction
/// - `From<T> for PathAndQuery`: Conversion to a URI path
///
/// # Struct Usage
///
/// For structs, specify a URI template. Field names must match template parameter names.
///
/// ```
/// # use templated_uri::templated;
/// #[templated(template = "/topic/{topic_id}", unredacted)]
/// struct ListTopics {
///     topic_id: u32,
/// }
/// ```
///
/// ## Template Syntax
///
/// Supports RFC 6570 URI template operators:
/// - `{param}`: URI-escaped (percent-encoded)
/// - `{+param}`: Unrestricted (allows reserved characters like `/`)
/// - `{/param1,param2}`: Path segment expansion (`/value1/value2`)
/// - `{?param1,param2}`: Query parameter expansion (`?param1=value1&param2=value2`)
///
/// ## Undefined Values (`Option<T>`)
///
/// Fields may be wrapped in `Option<T>` to represent RFC 6570 *undefined* variables.
/// When a field is `None`, the variable and its associated prefix/separator are omitted.
///
/// The inner type `T` must satisfy the same trait bounds the macro requires for any
/// non-optional field in the same position: `T: Escape` for restricted expansions
/// (`{var}`, `{/var}`, `{?var}`, `{;var}`, `{.var}`), `T: Raw` for reserved expansions
/// (`{+var}`), and `T: RedactedDisplay` unless the field carries `#[unredacted]` (or
/// the struct does). For example, `Option<String>` works for `{+var}` but not for `{var}`,
/// because `String` implements `Raw` but not `Escape`.
///
/// ```rust
/// # use templated_uri::{templated, EscapedString};
/// #[templated(template = "/search{?query,limit}", unredacted)]
/// struct Search {
///     query: EscapedString,
///     limit: Option<u32>,
/// }
/// ```
///
/// ## Data Privacy
///
/// By default, all fields use `RedactedDisplay` for privacy protection. Use attributes to control:
/// - `#[templated(template = "...", unredacted)]`: Disable redaction for all fields
/// - `#[unredacted]`: Disable redaction for a specific field
///
/// ```
/// # use templated_uri::{Escape, EscapedString, templated};
/// use data_privacy::{classified, taxonomy};
/// #[taxonomy(org_id_taxonomy)]
/// enum OrgIdTaxonomy {
///     /// Organizationally identifiable information.
///     Oii,
/// }
///
/// #[classified(OrgIdTaxonomy::Oii)]
/// #[derive(Escape)]
/// struct OrgId(EscapedString);
///
/// #[templated(template = "/{org_id}/product/{product_id}")]
/// struct ProductPath {
///     org_id: OrgId, // Will be redacted
///     #[unredacted]
///     product_id: EscapedString, // Will NOT be redacted
/// }
/// ```
///
/// # Enum Usage
///
/// For enums, each variant must contain exactly one field that implements `PathAndQueryTemplate`.
/// The macro generates delegating implementations that forward to the inner type.
/// This example uses `unredacted` only to focus on enum delegation. Real path types with
/// sensitive IDs should omit it and use classified field types.
///
/// ```
/// # use templated_uri::{EscapedString, templated};
/// #[templated(template = "/users/{user_id}", unredacted)]
/// struct UserPath {
///     user_id: EscapedString,
/// }
///
/// #[templated(template = "/products/{product_id}", unredacted)]
/// struct ProductPath {
///     product_id: EscapedString,
/// }
///
/// #[templated]
/// enum ApiPath {
///     User(UserPath),
///     Product(ProductPath),
/// }
/// ```
///
/// The enum will delegate all trait methods to whichever variant is active, and also generates
/// `From<VariantType>` implementations for easy construction.
pub use templated_uri_macros::templated;
