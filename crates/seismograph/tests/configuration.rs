// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Configuration serialization and validation contracts.

use std::fmt::Debug;

use seismograph::recorder::{Configuration, EventBufferCapacity, EventSampling, Policies, Policy};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

#[test]
fn default_configuration_serializes_all_fields() {
    #[cfg(not(miri))]
    insta::assert_json_snapshot!("default_configuration", Configuration::new());
    assert_eq!(
        serde_json::from_value::<Configuration>(json!({})).unwrap(),
        Configuration::default()
    );
    #[cfg(not(miri))]
    insta::assert_json_snapshot!("default_policies", Policies::new());
    assert_eq!(serde_json::from_value::<Policies>(json!({})).unwrap(), Policies::default());
}

#[test]
fn full_configuration_enables_every_policy_with_backtraces() {
    let configuration = Configuration::full();
    for policy in [
        configuration.policies.allocations,
        configuration.policies.general_events,
        configuration.policies.arc_dereferences,
        configuration.policies.runtime_tasks,
        configuration.policies.io,
        configuration.policies.cache,
    ] {
        assert!(policy.enabled);
        assert!(policy.capture_backtraces);
        assert_eq!(policy.event_sampling, EventSampling::ALL);
    }
    assert_eq!(configuration.event_capacity_per_thread, EventBufferCapacity::DEFAULT);
    let policies = Policies::new()
        .allocations(Policy::enabled().capture_backtraces(true))
        .general_events(Policy::enabled().capture_backtraces(true))
        .arc_dereferences(Policy::enabled().capture_backtraces(true))
        .runtime_tasks(Policy::enabled().capture_backtraces(true))
        .io(Policy::enabled().capture_backtraces(true))
        .cache(Policy::enabled().capture_backtraces(true));
    assert_eq!(policies, configuration.policies);
    #[cfg(not(miri))]
    insta::assert_json_snapshot!("full_configuration", configuration);
}

#[test]
fn configuration_sets_each_policy() {
    let policy = Policy::enabled();
    let configuration = Configuration::new()
        .allocations(policy)
        .general_events(policy)
        .arc_dereferences(policy)
        .runtime_tasks(policy)
        .io(policy)
        .cache(policy);

    for configured in [
        configuration.policies.allocations,
        configuration.policies.general_events,
        configuration.policies.arc_dereferences,
        configuration.policies.runtime_tasks,
        configuration.policies.io,
        configuration.policies.cache,
    ] {
        assert_eq!(configured, policy);
    }
}

#[test]
fn partial_configuration_preserves_defaults_and_round_trips() {
    let input = json!({
        "general_events": {
            "enabled": true,
            "capture_backtraces": true,
            "event_sampling": 100
        },
        "io": { "enabled": true },
        "event_capacity_per_thread": 128
    });
    let configuration: Configuration = serde_json::from_value(input).unwrap();
    let expected = Configuration::new()
        .general_events(
            Policy::enabled()
                .capture_backtraces(true)
                .event_sampling(EventSampling::one_in(100).unwrap()),
        )
        .io(Policy::enabled())
        .event_capacity_per_thread(EventBufferCapacity::new(128));
    assert_eq!(configuration, expected);
    #[cfg(not(miri))]
    insta::assert_json_snapshot!("partial_configuration", configuration);
}

#[test]
fn explicit_defaults_are_preserved_in_output() {
    let configuration: Configuration = serde_json::from_value(json!({
        "allocations": {
            "enabled": false,
            "capture_backtraces": false,
            "event_sampling": 1
        },
        "event_capacity_per_thread": EventBufferCapacity::DEFAULT.get()
    }))
    .unwrap();
    assert_eq!(configuration, Configuration::default());
}

#[test]
fn numeric_configuration_types_validate_input() {
    assert_eq!(EventSampling::new(), EventSampling::default());
    for denominator in [1, 100, 1_048_576] {
        assert_eq!(EventSampling::try_from(denominator).unwrap().get(), denominator);
        let sampling: EventSampling = serde_json::from_value(json!(denominator)).unwrap();
        assert_eq!(sampling.get(), denominator);
        assert_eq!(serde_json::to_value(sampling).unwrap(), json!(denominator));
    }
    let _ = EventSampling::try_from(0).unwrap_err();
    let _ = EventSampling::try_from(1_048_577).unwrap_err();
    for capacity in [64, 128, 1_048_576] {
        let capacity_value: EventBufferCapacity = serde_json::from_value(json!(capacity)).unwrap();
        assert_eq!(capacity_value.get(), capacity);
        assert_eq!(serde_json::to_value(capacity_value).unwrap(), json!(capacity));
    }
    for (invalid, expected) in [
        (json!(0), "event sampling denominator must be between 1 and 1048576"),
        (json!(-1), "expected usize"),
        (json!(1_048_577), "event sampling denominator must be between 1 and 1048576"),
        (json!(1.5), "expected usize"),
        (json!("100"), "expected usize"),
        (json!(null), "expected usize"),
    ] {
        assert_json_error::<EventSampling>(invalid.clone(), expected);
        assert_json_error::<Configuration>(
            json!({
                "io": { "event_sampling": invalid }
            }),
            expected,
        );
    }
    for (invalid, expected) in [
        (json!(0), "event buffer capacity must be a power of two between 64 and 1048576"),
        (json!(32), "event buffer capacity must be a power of two between 64 and 1048576"),
        (json!(65), "event buffer capacity must be a power of two between 64 and 1048576"),
        (
            json!(2_097_152),
            "event buffer capacity must be a power of two between 64 and 1048576",
        ),
        (json!(-1), "expected usize"),
        (json!(64.5), "expected usize"),
        (json!("64"), "expected usize"),
        (json!(null), "expected usize"),
    ] {
        assert_json_error::<EventBufferCapacity>(invalid.clone(), expected);
        assert_json_error::<Configuration>(
            json!({
                "event_capacity_per_thread": invalid
            }),
            expected,
        );
    }
}

#[test]
fn unknown_configuration_keys_are_ignored_for_forward_compatibility() {
    let configuration: Configuration = serde_json::from_value(json!({
        "future_policy": { "enabled": true },
        "runtime_tasks": { "enabled": true },
        "unknown_setting": 42
    }))
    .unwrap();
    assert_eq!(configuration, Configuration::new().runtime_tasks(Policy::enabled()));
}

fn assert_json_error<T: Debug + DeserializeOwned>(input: Value, expected: &str) {
    let error = serde_json::from_value::<T>(input).expect_err("invalid JSON value must be rejected");
    assert!(
        error.to_string().contains(expected),
        "expected error containing {expected:?}, got {error}"
    );
}
