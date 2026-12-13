// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Two fields renamed to the same CSV name are rejected because they resolve
//! to the same column name and make typed header matching ambiguous.

use coseva::encoding::CsvEncode;

#[derive(CsvEncode)]
struct Row {
    #[csv(rename = "shared")]
    a: String,
    #[csv(rename = "shared")]
    b: String,
}
