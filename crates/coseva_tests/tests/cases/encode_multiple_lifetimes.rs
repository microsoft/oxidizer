// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use coseva::encoding::{CollectVisitor, CsvEncode};

#[derive(CsvEncode)]
struct Row<'a, 'b> {
    first: &'a str,
    second: &'b [u8],
}

#[test]
fn encode_multiple_lifetimes() {
    let first = String::from("first");
    let second = Vec::from(b"second".as_slice());
    let row = Row {
        first: &first,
        second: &second,
    };
    let mut visitor = CollectVisitor::new();
    row.csv_encode(&mut visitor).unwrap();
    assert_eq!(visitor.fields(), &[b"first".to_vec(), b"second".to_vec()]);
}
