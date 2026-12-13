// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compiled behavior and hygiene of the exported macros.

#![expect(dead_code, reason = "derived input fields exercise generated code without every field being read")]

extern crate renamed_coseva as coseva;

#[path = "cases/attributes.rs"]
mod attributes;
#[path = "cases/borrowed_struct.rs"]
mod borrowed_struct;
#[path = "cases/csv_format_cfg.rs"]
mod csv_format_cfg;
#[path = "cases/csv_format_in_fn.rs"]
mod csv_format_in_fn;
#[path = "cases/csv_format_no_implicit_prelude.rs"]
mod csv_format_no_implicit_prelude;
#[path = "cases/csv_format_valid.rs"]
mod csv_format_valid;
#[path = "cases/decode_alias.rs"]
mod decode_alias;
#[path = "cases/encode_multiple_lifetimes.rs"]
mod encode_multiple_lifetimes;
#[path = "cases/generic_struct.rs"]
mod generic_struct;
#[path = "cases/hygiene.rs"]
mod hygiene;
#[path = "cases/manual_seal_leaks_today.rs"]
mod manual_seal_leaks_today;
#[path = "cases/named_struct.rs"]
mod named_struct;
#[path = "cases/tuple_struct.rs"]
mod tuple_struct;
