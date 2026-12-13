// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Two fields sharing an alias are rejected: a column with that name would
//! bind to both fields.

use coseva::encoding::CsvDecode;

#[derive(CsvDecode)]
struct Row {
    #[csv(alias = "place")]
    city: String,
    #[csv(alias = "place")]
    state: String,
}
