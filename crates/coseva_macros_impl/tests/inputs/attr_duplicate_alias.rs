// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! `alias` is repeatable, but the same spelling twice is a mistake and is
//! rejected; distinct aliases (see `crates/coseva_tests/tests/cases/decode_alias.rs`)
//! still work.

use coseva::encoding::CsvDecode;

#[derive(CsvDecode)]
struct Row {
    #[csv(alias = "town", alias = "town")]
    city: String,
}
