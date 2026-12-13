// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! `rename` requires a string value.

use coseva::encoding::CsvDecode;

#[derive(CsvDecode)]
struct Row {
    #[csv(rename)]
    value: u32,
}
