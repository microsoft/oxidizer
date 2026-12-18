// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Reusable redaction recipe for building [`RedactionEngine`] instances.
//!
//! [`RedactionPolicy`] holds the (`DataClass`, [`Redactor`]) entries used by
//! [`Builder`](crate::Builder) and [`ProcessorBuilder`](crate::ProcessorBuilder)
//! to construct the [`RedactionEngine`] instances for log and metric processors.

use std::collections::HashMap;

use data_privacy::{DataClass, IntoDataClass, RedactionEngine, Redactor};
use performables::arc::Arc;

/// A reusable recipe for building a [`RedactionEngine`].
///
/// Construct with [`RedactionPolicy::new`] and add entries with
/// [`class`](Self::class). Pass to
/// [`Builder::redaction`](crate::Builder::redaction) or
/// [`ProcessorBuilder::redaction`](crate::ProcessorBuilder::redaction).
///
/// Cloning a policy is cheap — the inner redactor instances are shared via
/// `Arc`.
///
/// # Example
///
/// ```
/// use data_privacy::DataClass;
/// use data_privacy::simple_redactor::SimpleRedactor;
/// use observed_destination_stdout::stdout_logs;
/// use observed_otel::RedactionPolicy;
///
/// const PUBLIC: DataClass = DataClass::new("test", "public");
///
/// let policy = RedactionPolicy::new().class(PUBLIC, SimpleRedactor::new());
///
/// let sink = observed_otel::builder()
///     .redaction(policy)
///     .log(stdout_logs())
///     .build()?;
/// # Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
/// ```
#[derive(Clone, Default)]
pub struct RedactionPolicy {
    classes: HashMap<DataClass, Arc<dyn Redactor + Send + Sync>>,
}

impl RedactionPolicy {
    /// Creates an empty policy. With no entries, every `DataClass` falls
    /// through to the upstream default fallback redactor (erase).
    #[must_use]
    // #[gamma::skip(fn_value.default, tag = "equivalent", reason = "The constructor body is already exactly Self::default()")]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a per-class redactor. Only one redactor can be active per
    /// `DataClass`: if `class` is called more than once with the same
    /// `DataClass` on a single policy, the last call wins.
    #[must_use]
    pub fn class(mut self, data_class: impl IntoDataClass, redactor: impl Redactor + Send + Sync + 'static) -> Self {
        self.classes.insert(
            data_class.into_data_class(),
            Arc::new(redactor).coerce::<dyn Redactor + Send + Sync>(|arc| arc),
        );
        self
    }

    /// Constructs a fresh [`RedactionEngine`] from this policy's class
    /// entries.
    #[must_use]
    pub fn build(&self) -> RedactionEngine {
        let mut builder = RedactionEngine::builder();
        for (dc, redactor) in &self.classes {
            builder = builder.add_class_redactor(dc.clone(), ArcRedactor(Arc::clone(redactor)));
        }
        builder.build()
    }
}

impl std::fmt::Debug for RedactionPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(std::any::type_name::<Self>())
            .field("classes", &self.classes.len())
            .finish_non_exhaustive()
    }
}

/// Lets a single `Arc<dyn Redactor>` be handed to multiple
/// `RedactionEngineBuilder` instances without duplicating redactor state.
struct ArcRedactor(Arc<dyn Redactor + Send + Sync>);

impl Redactor for ArcRedactor {
    fn redacts(&self, data_class: &DataClass) -> bool {
        self.0.redacts(data_class)
    }

    fn redact(&self, data_class: &DataClass, value: &str, output: &mut dyn std::fmt::Write) -> std::fmt::Result {
        self.0.redact(data_class, value, output)
    }
}

#[cfg(test)]
mod tests {
    use data_privacy::simple_redactor::{SimpleRedactor, SimpleRedactorMode};

    use super::*;

    const DC_A: DataClass = DataClass::new("test", "a");
    const DC_B: DataClass = DataClass::new("test", "b");

    fn redact(engine: &RedactionEngine, dc: &DataClass, value: &str) -> String {
        let mut out = String::new();
        engine.redact(dc, value, &mut out).expect("redact ok");
        out
    }

    #[test]
    fn empty_policy_uses_default_fallback() {
        let policy = RedactionPolicy::new();
        let engine = policy.build();
        // Default fallback erases everything.
        assert_eq!(redact(&engine, &DC_A, "secret"), "");
    }

    #[test]
    fn debug_reports_configured_class_count() {
        let policy = RedactionPolicy::new().class(DC_A, SimpleRedactor::with_mode(SimpleRedactorMode::Passthrough));

        assert!(format!("{policy:?}").contains("classes: 1"));
    }

    #[test]
    fn class_entry_applies_to_matching_class() {
        let engine = RedactionPolicy::new()
            .class(DC_A, SimpleRedactor::with_mode(SimpleRedactorMode::Passthrough))
            .build();

        assert!(!engine.redacts(&DC_A));
        assert_eq!(redact(&engine, &DC_A, "secret"), "secret");
        assert_eq!(redact(&engine, &DC_B, "secret"), "");
    }

    #[test]
    fn class_entry_reports_when_values_are_redacted() {
        let engine = RedactionPolicy::new()
            .class(DC_A, SimpleRedactor::with_mode(SimpleRedactorMode::Erase))
            .build();

        assert!(engine.redacts(&DC_A));
    }

    #[test]
    fn duplicate_class_within_single_policy_keeps_last_write() {
        // Only one redactor is active per DataClass; the second `.class()`
        // call for DC_A overrides the first.
        let policy = RedactionPolicy::new()
            .class(DC_A, SimpleRedactor::with_mode(SimpleRedactorMode::Erase))
            .class(DC_A, SimpleRedactor::with_mode(SimpleRedactorMode::Passthrough));
        let engine = policy.build();
        assert_eq!(redact(&engine, &DC_A, "secret"), "secret");
    }
}
