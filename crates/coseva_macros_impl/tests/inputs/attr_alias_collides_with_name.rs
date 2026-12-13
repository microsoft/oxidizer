// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! An alias that is another field's CSV name is rejected: the header
//! `CsvEncode` writes for the type would bind that column to both fields.

use coseva::encoding::CsvDecode;

#[derive(CsvDecode)]
struct Row {
    #[csv(alias = "state")]
    city: String,
    state: String,
}
