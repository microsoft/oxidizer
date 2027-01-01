// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public utility contracts.

mod format_any_value {
    use std::collections::HashMap;

    use observed_utils::format_any_value;
    use opentelemetry::Key;
    use opentelemetry::logs::AnyValue;

    #[test]
    fn format_string() {
        let value = AnyValue::String("hello world".into());
        assert_eq!(format_any_value(&value).to_string(), "hello world");
    }

    #[test]
    fn format_int() {
        let value = AnyValue::Int(42);
        assert_eq!(format_any_value(&value).to_string(), "42");
    }

    #[test]
    fn format_double() {
        let value = AnyValue::Double(2.72);
        assert_eq!(format_any_value(&value).to_string(), "2.72");
    }

    #[test]
    fn format_bool() {
        let value = AnyValue::Boolean(true);
        assert_eq!(format_any_value(&value).to_string(), "true");
    }

    #[test]
    fn format_bytes() {
        let value = AnyValue::Bytes(Box::new(vec![0x01, 0xab, 0xff]));
        assert_eq!(format_any_value(&value).to_string(), "01abff");
    }

    #[test]
    fn format_list() {
        let value = AnyValue::ListAny(Box::new(vec![
            AnyValue::Int(1),
            AnyValue::String("two".into()),
            AnyValue::Boolean(false),
        ]));
        assert_eq!(format_any_value(&value).to_string(), "[1, two, false]");
    }

    #[test]
    fn format_empty_list() {
        let value = AnyValue::ListAny(Box::default());
        assert_eq!(format_any_value(&value).to_string(), "[]");
    }

    #[test]
    fn format_map() {
        let mut map = HashMap::new();
        map.insert(Key::from("a"), AnyValue::Int(1));
        map.insert(Key::from("b"), AnyValue::String("two".into()));
        let value = AnyValue::Map(Box::new(map));

        // `HashMap` iteration order is unspecified, so compare entries without relying on order.
        let rendered = format_any_value(&value).to_string();
        let inner = rendered
            .strip_prefix('{')
            .and_then(|s| s.strip_suffix('}'))
            .expect("map renders inside braces");
        let mut entries: Vec<&str> = inner.split(", ").collect();
        entries.sort_unstable();
        assert_eq!(entries, ["a: 1", "b: two"]);
    }

    #[test]
    fn format_empty_map() {
        let value = AnyValue::Map(Box::default());
        assert_eq!(format_any_value(&value).to_string(), "{}");
    }

    #[test]
    fn format_nested_map_in_list() {
        let mut map = HashMap::new();
        map.insert(Key::from("k"), AnyValue::Boolean(true));
        let value = AnyValue::ListAny(Box::new(vec![AnyValue::Map(Box::new(map))]));
        assert_eq!(format_any_value(&value).to_string(), "[{k: true}]");
    }
}

mod metric_number {
    use observed::Value;
    use observed_utils::metric_number_of;

    #[test]
    fn numeric_values_convert() {
        assert_eq!(metric_number_of(&Value::from(42_i64)), Some(42.0));
        assert_eq!(metric_number_of(&Value::from(7_u64)), Some(7.0));
        assert_eq!(metric_number_of(&Value::from(2.72_f64)), Some(2.72));
    }

    #[test]
    fn non_numeric_values_are_none() {
        assert_eq!(metric_number_of(&Value::from("hello")), None);
        assert_eq!(metric_number_of(&Value::from(true)), None);
        assert_eq!(metric_number_of(&Value::from(vec![1_i64])), None);
    }
}

mod otel {
    use std::ptr;
    use std::sync::Arc;

    use observed::{Severity, Value};
    use observed_utils::{any_value_of, otel_severity_of, otel_value_of};
    use opentelemetry::logs::AnyValue;

    #[test]
    fn scalars_convert_to_any_value() {
        assert_eq!(any_value_of(Value::from(true)), AnyValue::Boolean(true));
        assert_eq!(any_value_of(Value::from(7_i64)), AnyValue::Int(7));
        assert_eq!(any_value_of(Value::from(1.5_f64)), AnyValue::Double(1.5));
        assert_eq!(any_value_of(Value::from("hi")), AnyValue::String("hi".into()));
    }

    #[test]
    fn arrays_convert_to_any_value_lists() {
        assert_eq!(
            any_value_of(Value::from(vec![true, false])),
            AnyValue::ListAny(Box::new(vec![AnyValue::Boolean(true), AnyValue::Boolean(false)]))
        );
        assert_eq!(
            any_value_of(Value::from(vec![1_i64, 2])),
            AnyValue::ListAny(Box::new(vec![AnyValue::Int(1), AnyValue::Int(2)]))
        );
        assert_eq!(
            any_value_of(Value::from(vec![1.0_f64, 2.0])),
            AnyValue::ListAny(Box::new(vec![AnyValue::Double(1.0), AnyValue::Double(2.0)]))
        );
        assert_eq!(
            any_value_of(Value::from(vec![String::from("a"), String::from("b")])),
            AnyValue::ListAny(Box::new(vec![AnyValue::String("a".into()), AnyValue::String("b".into())]))
        );
    }

    #[test]
    fn scalars_convert_to_otel_value() {
        assert_eq!(otel_value_of(Value::from(true)), opentelemetry::Value::Bool(true));
        assert_eq!(otel_value_of(Value::from(7_i64)), opentelemetry::Value::I64(7));
        assert_eq!(otel_value_of(Value::from(1.5_f64)), opentelemetry::Value::F64(1.5));
        assert_eq!(otel_value_of(Value::from("hi")), opentelemetry::Value::String("hi".into()));
    }

    #[test]
    fn shared_text_converts_without_copying_representation() {
        let shared: Arc<str> = Arc::from("owned");

        let AnyValue::String(any) = any_value_of(Value::from(Arc::clone(&shared))) else {
            panic!("shared text must convert to AnyValue::String");
        };
        assert_eq!(any.as_str(), "owned");
        assert!(ptr::eq(any.as_str().as_ptr(), shared.as_ptr()));

        let opentelemetry::Value::String(otel) = otel_value_of(Value::from(Arc::clone(&shared))) else {
            panic!("shared text must convert to opentelemetry::Value::String");
        };
        assert_eq!(otel.as_str(), "owned");
        assert!(ptr::eq(otel.as_str().as_ptr(), shared.as_ptr()));
    }

    #[test]
    fn arrays_convert_to_otel_arrays() {
        assert_eq!(
            otel_value_of(Value::from(vec![true, false])),
            opentelemetry::Value::Array(opentelemetry::Array::Bool(vec![true, false]))
        );
        assert_eq!(
            otel_value_of(Value::from(vec![1_i64, 2])),
            opentelemetry::Value::Array(opentelemetry::Array::I64(vec![1, 2]))
        );
        assert_eq!(
            otel_value_of(Value::from(vec![1.0_f64, 2.0])),
            opentelemetry::Value::Array(opentelemetry::Array::F64(vec![1.0, 2.0]))
        );
        assert_eq!(
            otel_value_of(Value::from(vec![String::from("a")])),
            opentelemetry::Value::Array(opentelemetry::Array::String(vec!["a".into()]))
        );
    }

    #[test]
    fn unsigned_values_convert() {
        assert_eq!(any_value_of(Value::from(7_u64)), AnyValue::Int(7));
        assert_eq!(otel_value_of(Value::from(7_u64)), opentelemetry::Value::I64(7));
    }

    #[test]
    fn unsigned_values_at_i64_max_convert_exactly() {
        let edge = i64::MAX as u64;
        assert_eq!(any_value_of(Value::from(edge)), AnyValue::Int(i64::MAX));
        assert_eq!(otel_value_of(Value::from(edge)), opentelemetry::Value::I64(i64::MAX));
    }

    #[test]
    fn unsigned_values_past_i64_max_saturate() {
        for big in [i64::MAX as u64 + 1, u64::MAX] {
            assert_eq!(any_value_of(Value::from(big)), AnyValue::Int(i64::MAX));
            assert_eq!(otel_value_of(Value::from(big)), opentelemetry::Value::I64(i64::MAX));
        }
    }

    #[test]
    fn severities_convert() {
        use opentelemetry::logs::Severity as Otel;

        assert_eq!(otel_severity_of(Severity::Trace), Otel::Trace);
        assert_eq!(otel_severity_of(Severity::Debug), Otel::Debug);
        assert_eq!(otel_severity_of(Severity::Info), Otel::Info);
        assert_eq!(otel_severity_of(Severity::Warn), Otel::Warn);
        assert_eq!(otel_severity_of(Severity::Error), Otel::Error);
        assert_eq!(otel_severity_of(Severity::Fatal), Otel::Fatal);
    }
}

mod sensitive_slice {
    use std::collections::{HashMap, VecDeque};

    use data_privacy::simple_redactor::{SimpleRedactor, SimpleRedactorMode};
    use data_privacy::{DataClass, RedactedToString, RedactionEngine, Sensitive};
    use observed_utils::SensitiveSlice;

    const TEST_CLASS: DataClass = DataClass::new("test", "test");

    fn passthrough_engine() -> RedactionEngine {
        RedactionEngine::builder().suppress_redaction(TEST_CLASS).build()
    }

    fn redacting_engine() -> RedactionEngine {
        RedactionEngine::builder()
            .add_class_redactor(TEST_CLASS, SimpleRedactor::with_mode(SimpleRedactorMode::Insert("X".into())))
            .build()
    }

    fn s(value: &str) -> Sensitive<String> {
        Sensitive::new(value.to_owned(), TEST_CLASS)
    }

    #[test]
    fn items_render_through_the_supplied_redactor() {
        let values = [s("alpha"), s("beta")];
        let slice = SensitiveSlice::<5>::new(values.iter());

        // A rewriting redactor proves that formatting delegates each item to the caller's policy.
        assert_eq!(slice.to_redacted_string(&redacting_engine()), "X, X");
        assert_eq!(slice.to_redacted_string(&passthrough_engine()), "alpha, beta");
    }

    #[test]
    fn empty_collection() {
        let values: [Sensitive<String>; 0] = [];
        let slice = SensitiveSlice::<5>::new(values.iter());
        assert_eq!(slice.to_redacted_string(&passthrough_engine()), "");
    }

    #[test]
    fn single_element() {
        let values = [s("hello")];
        let slice = SensitiveSlice::<5>::new(values.iter());
        assert_eq!(slice.to_redacted_string(&passthrough_engine()), "hello");
    }

    #[test]
    fn multiple_within_limit() {
        let values = [s("a"), s("b"), s("c")];
        let slice = SensitiveSlice::<5>::new(values.iter());
        assert_eq!(slice.to_redacted_string(&passthrough_engine()), "a, b, c");
    }

    #[test]
    fn exactly_at_limit() {
        let values = [s("a"), s("b"), s("c")];
        let slice = SensitiveSlice::<3>::new(values.iter());
        assert_eq!(slice.to_redacted_string(&passthrough_engine()), "a, b, c");
    }

    #[test]
    fn over_limit_truncates() {
        let values = [s("a"), s("b"), s("c"), s("d")];
        let slice = SensitiveSlice::<2>::new(values.iter());
        assert_eq!(slice.to_redacted_string(&passthrough_engine()), "a, b, ...");
    }

    #[test]
    fn custom_delimiter() {
        let values = [s("x"), s("y"), s("z")];
        let slice = SensitiveSlice::<5, ';'>::new(values.iter());
        assert_eq!(slice.to_redacted_string(&passthrough_engine()), "x; y; z");
    }

    #[test]
    fn custom_delimiter_with_truncation() {
        let values = [s("a"), s("b")];
        let slice = SensitiveSlice::<1, '|'>::new(values.iter());
        assert_eq!(slice.to_redacted_string(&passthrough_engine()), "a| ...");
    }

    #[test]
    fn hashmap_keys() {
        let mut map = HashMap::new();
        map.insert(s("key1"), 1);
        let slice = SensitiveSlice::<5>::new(map.keys());
        assert_eq!(slice.to_redacted_string(&passthrough_engine()), "key1");
    }

    #[test]
    fn vecdeque_iter() {
        let deque: VecDeque<Sensitive<String>> = [s("alpha"), s("beta")].into_iter().collect();
        let slice = SensitiveSlice::<5>::new(deque.iter());
        assert_eq!(slice.to_redacted_string(&passthrough_engine()), "alpha, beta");
    }

    #[test]
    fn slice_iter() {
        let values = [s("one"), s("two"), s("three")];
        let slice = SensitiveSlice::<5>::new(values.iter());
        assert_eq!(slice.to_redacted_string(&passthrough_engine()), "one, two, three");
    }

    #[test]
    fn debug_is_nonempty_without_leaking_items() {
        let secrets = ["secret-alpha", "secret-beta", "secret-gamma"];
        let values = [s(secrets[0]), s(secrets[1]), s(secrets[2])];

        let slice = SensitiveSlice::<5>::new(values.iter());
        let truncated = SensitiveSlice::<2>::new(values.iter());

        for rendered in [format!("{slice:?}"), format!("{truncated:?}")] {
            assert!(!rendered.is_empty());

            for secret in secrets {
                assert!(!rendered.contains(secret));
            }
        }
    }

    #[test]
    fn clone_preserves_items_and_overflow() {
        let values = [s("a"), s("b"), s("c")];
        let slice = SensitiveSlice::<2>::new(values.iter());
        let cloned = slice.clone();

        assert_eq!(
            cloned.to_redacted_string(&passthrough_engine()),
            slice.to_redacted_string(&passthrough_engine())
        );
        assert_eq!(cloned.to_redacted_string(&passthrough_engine()), "a, b, ...");
    }
}
