// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Borrowed and owned record parity across x86 CPU-feature combinations.

#![cfg(any(target_arch = "x86", target_arch = "x86_64"))]

use coseva::ByteRecord;
use coseva::config::{FormatOptions, Headers, ParseOptions};
use coseva::stream::adapters::SliceReader;
use coseva_unsafe::search::{X86_FEAT_BMI1, X86_FEAT_BMI2, X86_FEAT_PCLMULQDQ, X86_FEAT_POPCNT};
use coseva_unsafe::test_support::without_x86_features;

#[test]
fn borrowed_and_owned_records_match_across_cpu_feature_combinations() {
    let mut rows = Vec::new();
    for width in [0, 7, 15, 16, 31, 32, 33, 63, 64, 65, 127, 128, 129] {
        rows.push(vec![vec![b'p'; width], b"second".to_vec(), Vec::new()]);
        let mut quoted = vec![b'q'; width];
        quoted.extend_from_slice(b",\"inside\"\r\n\xe2\x82\xac");
        rows.push(vec![quoted, b"x\0y\xff".to_vec(), b"tail".to_vec()]);
    }
    let mut writer = csv::Writer::from_writer(Vec::new());
    for row in &rows {
        writer.write_record(row).unwrap();
    }
    let input = writer.into_inner().unwrap();
    let options = ParseOptions::new().headers(Headers::None);
    for disabled in [0, X86_FEAT_BMI1, X86_FEAT_BMI2, X86_FEAT_POPCNT, X86_FEAT_PCLMULQDQ, u8::MAX] {
        without_x86_features(disabled, || {
            for owned in [false, true] {
                let mut reader = SliceReader::with_options(&input, FormatOptions::CSV, options.clone()).unwrap();
                let mut record = ByteRecord::new();
                for row in &rows {
                    let mut line = reader.next_line().unwrap().unwrap();
                    let expected = row.iter().map(Vec::as_slice).collect::<Vec<_>>();
                    if owned {
                        line.read_byte_record_into(&mut record).unwrap();
                        assert_eq!(record.iter().collect::<Vec<_>>(), expected, "disabled={disabled}");
                    } else {
                        assert_eq!(line.record().unwrap().iter().collect::<Vec<_>>(), expected, "disabled={disabled}");
                    }
                }
                assert!(reader.next_line().unwrap().is_none());
            }
        });
    }
}
