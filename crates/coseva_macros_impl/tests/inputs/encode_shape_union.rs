// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use coseva::encoding::CsvEncode;

#[derive(CsvEncode)]
union Row {
    value: u32,
}
