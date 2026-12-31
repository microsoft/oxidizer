// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use coseva::encoding::CsvEncode;

#[derive(CsvEncode)]
enum Row {
    Value(u32),
}
