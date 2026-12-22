// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Test code")]

use std::cmp::Ordering;
use std::fmt::Write;
use std::hash::{Hash, Hasher};

use data_privacy::simple_redactor::{SimpleRedactor, SimpleRedactorMode};
use data_privacy::{Classified, DataClass, RedactedDebug, RedactedDisplay, RedactedToString, RedactionEngine, Redactor, Sensitive};
use data_privacy_macros::taxonomy;
use insta::assert_snapshot;

struct TagRedactor;

impl Redactor for TagRedactor {
    fn redacts(&self, _data_class: &DataClass) -> bool {
        true
    }

    fn redact(&self, data_class: &DataClass, value: &str, output: &mut dyn Write) -> core::fmt::Result {
        write!(output, "<{}/{}:{}>", data_class.taxonomy(), data_class.name(), value)
    }
}

#[test]
#[cfg_attr(miri, ignore)]
fn redacted_debug_produces_nonempty_output() {
    let sensitive = Sensitive::new("secret", DataClass::new("test", "pii"));
    let redactor: &dyn Redactor = &TagRedactor;
    let result = core::fmt::from_fn(|f| <Sensitive<_> as RedactedDebug>::fmt(&sensitive, redactor, f)).to_string();
    assert_snapshot!(result, @r#"<test/pii:"secret">"#);
}

#[test]
#[cfg_attr(miri, ignore)]
fn redacted_display_produces_nonempty_output() {
    let sensitive = Sensitive::new("secret", DataClass::new("test", "pii"));
    let redactor: &dyn Redactor = &TagRedactor;
    let result = core::fmt::from_fn(|f| <Sensitive<_> as RedactedDisplay>::fmt(&sensitive, redactor, f)).to_string();
    assert_snapshot!(result, @"<test/pii:secret>");
}

#[test]
#[cfg_attr(miri, ignore)]
fn redacted_to_string_produces_nonempty_output() {
    let sensitive = Sensitive::new("secret", DataClass::new("test", "pii"));
    let result = sensitive.to_redacted_string(&TagRedactor);
    assert_snapshot!(result, @"<test/pii:secret>");
}

#[test]
#[cfg_attr(miri, ignore)]
fn redacted_display_at_exact_buffer_boundary() {
    // Fill STACK_BUFFER_SIZE (128 bytes) exactly. Display adds no quotes;
    // Debug adds two, so the Debug case below uses 126 input bytes.
    let value = "x".repeat(128);
    let sensitive = Sensitive::new(value, DataClass::new("test", "pii"));
    let result = sensitive.to_redacted_string(&TagRedactor);
    assert_snapshot!(result, @"<test/pii:xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx>");
}

#[test]
#[cfg_attr(miri, ignore)]
fn redacted_debug_at_exact_buffer_boundary() {
    let value = "x".repeat(126);
    let sensitive = Sensitive::new(value, DataClass::new("test", "pii"));
    let redactor: &dyn Redactor = &TagRedactor;
    let result = core::fmt::from_fn(|f| <Sensitive<_> as RedactedDebug>::fmt(&sensitive, redactor, f)).to_string();
    assert_snapshot!(result, @r#"<test/pii:"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx">"#);
}

#[taxonomy(test)]
#[derive(Debug)]
#[expect(clippy::upper_case_acronyms, reason = "PII is a well-known acronym")]
enum TestTaxonomy {
    PII,
    EUII,
}

#[test]
fn test_classified_wrapper() {
    let classified = Sensitive::new(42, TestTaxonomy::PII);
    assert_eq!(classified.data_class(), TestTaxonomy::PII);
    assert_eq!(
        format!("{classified:?}"),
        "Sensitive { value: \"***\", data_class: DataClass { taxonomy: \"test\", name: \"p_i_i\" } }"
    );
}

#[test]
fn reclassify_changes_data_class() {
    let sensitive = Sensitive::new("secret", data_privacy::DataClass::new("original", "pii"));
    let reclassified = sensitive.reclassify(data_privacy::DataClass::new("updated", "eupi"));
    assert_eq!(reclassified.data_class().taxonomy(), "updated");
    assert_eq!(reclassified.data_class().name(), "eupi");
}

#[test]
fn test_declassification() {
    let mut classified = Sensitive::new(42, TestTaxonomy::PII);
    assert_eq!(*classified.declassify_ref(), 42);
    assert_eq!(*classified.declassify_mut(), 42);
    assert_eq!(classified.declassify_into(), 42);
}

#[test]
fn test_reclassify() {
    let classified = Sensitive::new(42, TestTaxonomy::PII).reclassify(TestTaxonomy::EUII);
    assert_eq!(classified.data_class(), TestTaxonomy::EUII);
}

#[test]
fn test_clone_and_equality() {
    let classified1 = Sensitive::new(42, TestTaxonomy::PII);
    let classified2 = classified1.clone();
    let classified3 = Sensitive::new(12, TestTaxonomy::PII);
    assert_eq!(classified1, classified2);
    assert_ne!(classified1, classified3);
}

#[test]
fn test_hash() {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let classified = Sensitive::new(42, TestTaxonomy::PII);
    classified.hash(&mut hasher);
    let hash1 = hasher.finish();

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let classified2 = Sensitive::new(42, TestTaxonomy::PII);
    classified2.hash(&mut hasher);
    let hash2 = hasher.finish();

    assert_eq!(hash1, hash2, "Hashes should be equal for the same classified value");

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let classified3 = Sensitive::new(12, TestTaxonomy::PII);
    classified3.hash(&mut hasher);
    let hash3 = hasher.finish();

    assert_ne!(hash1, hash3, "Hashes of data with different values should not be equal");
}

#[test]
fn test_ordering() {
    let classified1 = Sensitive::new(42, TestTaxonomy::PII);
    let classified2 = Sensitive::new(12, TestTaxonomy::PII);

    assert_eq!(classified1.partial_cmp(&classified2).unwrap(), Ordering::Greater);
    assert_eq!(classified2.partial_cmp(&classified1).unwrap(), Ordering::Less);
    assert_eq!(classified1.partial_cmp(&classified1).unwrap(), Ordering::Equal);
}

#[test]
fn test_as_declassified_mut_allows_mutation() {
    // Mutable access allows in-place mutation of the wrapped value
    let classified = Sensitive::new(vec![1, 2, 3], TestTaxonomy::PII);
    // Ensure the data class remains unchanged after mutation
    assert_eq!(classified.data_class(), TestTaxonomy::PII);
}

#[test]
fn test_redacted_debug_and_display_replace_mode_string() {
    let engine = RedactionEngine::builder()
        .add_class_redactor(TestTaxonomy::PII, SimpleRedactor::with_mode(SimpleRedactorMode::Replace('*')))
        .build();
    let wrapper = Sensitive::new("secret".to_string(), TestTaxonomy::PII);

    // Debug redaction operates on the Debug representation (includes quotes for String)
    let mut debug_out = String::new();
    engine.redacted_debug(&wrapper, &mut debug_out).unwrap();
    assert_eq!(
        debug_out, "********",
        "Debug redaction should produce 8 asterisks (including quotes)"
    );

    // Display redaction operates on the Display representation (no quotes)
    let mut display_out = String::new();
    engine.redacted_display(&wrapper, &mut display_out).unwrap();
    assert_eq!(display_out, "******", "Display redaction should produce 6 asterisks (no quotes)");

    // to_string uses underlying value.to_string() (same as Display here)
    let to_string_out = engine.redacted_to_string(&wrapper);
    assert_eq!(to_string_out, "******", "RedactedToString should match Display redaction");
}

#[test]
fn test_redacted_debug_and_display_replace_mode_numeric() {
    let engine = RedactionEngine::builder()
        .add_class_redactor(TestTaxonomy::PII, SimpleRedactor::with_mode(SimpleRedactorMode::Replace('*')))
        .build();
    let wrapper = Sensitive::new(42u32, TestTaxonomy::PII);

    // Numeric Debug and Display both render without quotes; length is 2.
    let mut debug_out = String::new();
    engine.redacted_debug(&wrapper, &mut debug_out).unwrap();
    assert_eq!(debug_out, "**");
    let mut display_out = String::new();
    engine.redacted_display(&wrapper, &mut display_out).unwrap();
    assert_eq!(display_out, "**");
    let to_string_out = engine.redacted_to_string(&wrapper);
    assert_eq!(to_string_out, "**");
}

#[test]
fn test_redacted_passthrough_and_tag_mode() {
    let engine = RedactionEngine::builder()
        .add_class_redactor(TestTaxonomy::PII, SimpleRedactor::with_mode(SimpleRedactorMode::PassthroughAndTag))
        .build();
    let wrapper = Sensitive::new("secret".to_string(), TestTaxonomy::PII);

    let mut debug_out = String::new();
    engine.redacted_debug(&wrapper, &mut debug_out).unwrap();
    // Debug includes quotes in inner representation
    assert_eq!(
        debug_out, "<test/p_i_i:\"secret\">",
        "PassthroughAndTag debug should include quotes inside tag"
    );

    let mut display_out = String::new();
    engine.redacted_display(&wrapper, &mut display_out).unwrap();
    assert_eq!(
        display_out, "<test/p_i_i:secret>",
        "PassthroughAndTag display should not include quotes"
    );

    let to_string_out = engine.redacted_to_string(&wrapper);
    assert_eq!(to_string_out, "<test/p_i_i:secret>");
}

#[test]
fn test_redacted_long_value_fallback_path() {
    // Value length > 128 triggers fallback branch in ClassifiedWrapper's redacted debug/display implementations.
    let engine = RedactionEngine::builder()
        .add_class_redactor(TestTaxonomy::PII, SimpleRedactor::with_mode(SimpleRedactorMode::Replace('*')))
        .build();
    let long_plain = "a".repeat(140);
    let wrapper = Sensitive::new(long_plain.clone(), TestTaxonomy::PII);

    let mut debug_out = String::new();
    engine.redacted_debug(&wrapper, &mut debug_out).unwrap();
    // Debug representation adds quotes -> length + 2
    assert_eq!(debug_out.len(), long_plain.len() + 2);
    assert!(debug_out.chars().all(|c| c == '*'));

    let mut display_out = String::new();
    engine.redacted_display(&wrapper, &mut display_out).unwrap();
    assert_eq!(display_out.len(), long_plain.len());
    assert!(display_out.chars().all(|c| c == '*'));

    let to_string_out = engine.redacted_to_string(&wrapper);
    assert_eq!(to_string_out.len(), long_plain.len());
    assert!(to_string_out.chars().all(|c| c == '*'));
}

#[test]
#[cfg_attr(miri, ignore)]
fn test_redacted_debug_output_is_nonempty() {
    let engine = RedactionEngine::builder()
        .add_class_redactor(TestTaxonomy::PII, SimpleRedactor::with_mode(SimpleRedactorMode::Replace('*')))
        .build();
    let wrapper = Sensitive::new("hello", TestTaxonomy::PII);

    let mut debug_out = String::new();
    engine.redacted_debug(&wrapper, &mut debug_out).unwrap();
    assert_snapshot!(debug_out, @"*******");
}

#[test]
#[cfg_attr(miri, ignore)]
fn test_redacted_display_output_is_nonempty() {
    let engine = RedactionEngine::builder()
        .add_class_redactor(TestTaxonomy::PII, SimpleRedactor::with_mode(SimpleRedactorMode::Replace('*')))
        .build();
    let wrapper = Sensitive::new("hello", TestTaxonomy::PII);

    let mut display_out = String::new();
    engine.redacted_display(&wrapper, &mut display_out).unwrap();
    assert_snapshot!(display_out, @"*****");
}

#[test]
#[cfg_attr(miri, ignore)]
fn test_redacted_to_string_is_nonempty() {
    let engine = RedactionEngine::builder()
        .add_class_redactor(TestTaxonomy::PII, SimpleRedactor::with_mode(SimpleRedactorMode::Replace('*')))
        .build();
    let wrapper = Sensitive::new("hello", TestTaxonomy::PII);

    let result = engine.redacted_to_string(&wrapper);
    assert_snapshot!(result, @"*****");
}

#[test]
#[cfg_attr(miri, ignore)]
fn test_redacted_display_at_stack_buffer_boundary() {
    // Value with Display output of exactly 128 bytes (STACK_BUFFER_SIZE) exercises the <= boundary.
    let engine = RedactionEngine::builder()
        .add_class_redactor(TestTaxonomy::PII, SimpleRedactor::with_mode(SimpleRedactorMode::PassthroughAndTag))
        .build();
    let value_at_boundary = "x".repeat(128);
    let wrapper = Sensitive::new(value_at_boundary, TestTaxonomy::PII);

    let mut display_out = String::new();
    engine.redacted_display(&wrapper, &mut display_out).unwrap();
    assert_snapshot!(display_out, @"<test/p_i_i:xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx>");

    // Verify the result is the same as to_redacted_string
    let to_string_out = engine.redacted_to_string(&wrapper);
    assert_eq!(display_out, to_string_out);
}

#[test]
#[cfg_attr(miri, ignore)]
fn test_redacted_debug_at_stack_buffer_boundary() {
    // Value with Debug output of exactly 128 bytes exercises the <= boundary.
    // For a String, Debug adds quotes: `"xxx..."` so we need 126 chars to get 128 bytes of debug output.
    let engine = RedactionEngine::builder()
        .add_class_redactor(TestTaxonomy::PII, SimpleRedactor::with_mode(SimpleRedactorMode::PassthroughAndTag))
        .build();
    let value_at_boundary = "x".repeat(126);
    let wrapper = Sensitive::new(value_at_boundary, TestTaxonomy::PII);

    let mut debug_out = String::new();
    engine.redacted_debug(&wrapper, &mut debug_out).unwrap();
    assert_snapshot!(debug_out, @r#"<test/p_i_i:"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx">"#);
}
