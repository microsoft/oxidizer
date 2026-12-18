// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;

#[test]
fn header_preallocation_caps_sampling_and_does_not_scale_with_a_large_document_body() {
    let check = |input: &[u8], fields, bytes, expected_header: &[u8]| {
        let mut engine = Engine::from_config(input, ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        engine.ensure_headers(input).unwrap();
        let header = engine.header_record.as_ref().unwrap();
        assert_eq!(header.get(0), Some(expected_header));
        assert_eq!(header.field_capacity(), fields, "input length {}", input.len());
        assert_eq!(header.byte_capacity(), bytes, "input length {}", input.len());
    };
    for (length, fields, bytes) in [
        (2, 8, 32),
        (31, 8, 32),
        (32, 8, 32),
        (33, 8, 33),
        (36, 9, 36),
        (127, 31, 127),
        (128, 32, 128),
        (129, 8, 32),
        (4097, 8, 32),
        (8193, 8, 32),
    ] {
        let mut input = b"h\n".to_vec();
        input.resize(length, b'x');
        check(&input, fields, bytes, b"h");
    }

    let mut input = vec![b'h'; 4095];
    input.push(b'\n');
    input.extend_from_slice(b"data\n");
    check(&input, 1023, 4095, &input[..4095]);

    let mut short_header = b"small\n".to_vec();
    short_header.resize(256, b'x');
    check(&short_header, 8, 32, b"small");

    let mut quoted = vec![b'"'];
    quoted.extend_from_slice(&b"\"\"".repeat(2050));
    quoted.extend_from_slice(b"\"\ndata\n");
    check(&quoted, 1024, 4096, &vec![b'"'; 2050]);
}

#[test]
fn configured_headers_invalidate_named_filter_and_mapping_caches_and_keep_first_duplicate() {
    let input = b"data,values\n";
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    assert!(!engine.has_headers());
    engine.set_headers([b"name".as_slice(), b"other"].into_iter().collect());
    assert!(engine.has_headers());
    assert_eq!(engine.named_filter_column(input, b"name").unwrap(), Some(0));
    assert_eq!(engine.named_filter_column(input, b"name").unwrap(), Some(0));
    engine.resolve_typed_mapping(input, &["name"], &[]).unwrap();
    engine.set_headers([b"other".as_slice(), b"name", b"name"].into_iter().collect());
    assert!(engine.filter_column.is_none());
    assert!(engine.typed_mapping.is_none());
    assert_eq!(engine.header_index(input, b"name").unwrap(), Some(1));
    assert_eq!(engine.header_indices(input, b"name").unwrap(), [1, 2]);
    let error = engine.named_filter_column(input, b"name").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::DuplicateHeader);
    assert_eq!(error.location().field, 2);
    assert_eq!(error.field_name(), Some("name"));
}

#[test]
fn discovering_headers_keeps_null_markers_literal_and_out_of_null_aware_mode() {
    let input = b"\\N,name\n\\N,data\n";
    let mut settings = ParserSettings::headed(Dialect::CSV, Limits::DEFAULT);
    settings.nulls = Nulls::Mysql;
    let mut engine = Engine::from_config(input, settings);
    let headers = engine.headers(input).unwrap().unwrap();
    assert_eq!(headers.get(0), Some(b"\\N".as_slice()));
    assert_eq!(headers.is_null(0), Some(false));
    assert!(!headers.null_aware());
}

#[test]
fn wide_typed_mapping_propagates_missing_column_errors_instead_of_panicking() {
    static NAMES: &[&str] = &["c0", "c1", "missing"];
    let input = b"";
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    engine.set_headers((0..1025).map(|i| format!("c{i}")).collect());
    let error = engine.resolve_typed_mapping(input, NAMES, &[]).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Decode);
    assert_eq!(error.location().field, 2);
    assert_eq!(error.field_name(), Some("missing"));
    assert!(engine.header_lookup_ready);
}

#[test]
fn poisoned_header_discovery_and_filter_resolution_propagate_the_original_position() {
    let input = b"old\nleft,right\n";
    for initialized in [false, true] {
        let mut engine = Engine::from_config(input, ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        engine.location = 4;
        engine.record_index = 11;
        engine.headers_initialized = initialized;
        engine.failed = true;
        for error in [
            engine.ensure_headers(input).unwrap_err(),
            engine.resolve_named_filter_column(input, b"left").unwrap_err(),
        ] {
            assert_eq!(error.kind(), ErrorKind::ParserFailed);
            assert_eq!(
                error.location(),
                Location {
                    byte: 4,
                    line: 2,
                    record: 11,
                    field: 0
                }
            );
        }
        assert_eq!(engine.location, 4);
        assert!(engine.header_record.is_none());
    }
}

#[test]
fn unheaded_initialization_and_unsettled_lookup_never_consume_or_expose_headers() {
    let input = b"left,right\n";
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    engine.headers_initialized = false;
    engine.initialize_headers(input).unwrap();
    assert_eq!((engine.location, engine.record_index), (0, 0));
    assert!(engine.header_record.is_none());
    assert!(engine.headers_initialized);
    let headers: ByteRecord = [b"left".as_slice(), b"right"].into_iter().collect();
    engine.header_record = Some(headers);
    engine.headers_initialized = false;
    assert_eq!(engine.settled_header_indices(b"left"), [] as [usize; 0]);
    assert!(!engine.header_lookup_ready);
    engine.headers_initialized = true;
    assert_eq!(engine.settled_header_indices(b"left"), [0]);
    assert!(engine.header_lookup_ready);
}

#[test]
fn only_discovered_headers_are_rediscovered_when_seeking_back_to_their_start() {
    let input = b"left,right\n";
    let mut engine = Engine::from_config(input, ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
    engine.ensure_headers(input).unwrap();
    assert!(engine.rediscover_headers_from(0));
    assert!(!engine.headers_initialized);
    engine.headers_initialized = true;
    assert!(!engine.rediscover_headers_from(1));
    assert!(engine.headers_initialized);
    let headers = engine.header_record.clone().unwrap();
    engine.set_headers(headers);
    assert!(!engine.rediscover_headers_from(0));
    assert!(engine.headers_initialized);
}

#[test]
fn missing_and_ambiguous_mappings_identify_the_requested_target_not_the_source_column() {
    static MISSING: &[&str] = &["a", "missing"];
    static AMBIGUOUS: &[&str] = &["a", "b"];
    static ALIASES: &[&[&str]] = &[&[], &["old"]];
    for (headers, names, aliases, target, name) in [
        (vec![b"a".as_slice()], MISSING, &[][..], 1, "missing"),
        (vec![b"b".as_slice(), b"a", b"b"], AMBIGUOUS, &[][..], 1, "b"),
        (vec![b"a".as_slice(), b"old", b"b"], AMBIGUOUS, ALIASES, 1, "b"),
    ] {
        let headers: ByteRecord = headers.into_iter().collect();
        let mut lookup = HeaderLookup::default();
        lookup.rebuild(&headers);
        for error in [
            resolve_decode_mapping(&headers, names, aliases).unwrap_err(),
            resolve_decode_mapping_indexed(&headers, &lookup, names, aliases).unwrap_err(),
        ] {
            assert_eq!(error.kind(), ErrorKind::Decode);
            assert_eq!(error.location().field, target);
            assert_eq!(error.field_name(), Some(name));
        }
    }
}
