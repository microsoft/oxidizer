// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! A struct generic over a type and a const parameter, with a where-clause,
//! derives both directions. The type parameter is reached only through a
//! skipped field, so decoding needs just the `Default` bound the struct
//! already declares and no unnameable row-lifetime bound arises.

use core::marker::PhantomData;

use coseva::encoding::{CsvDecode, CsvEncode};

#[derive(CsvDecode, CsvEncode)]
struct Row<T, const COLS: usize>
where
    T: Default,
{
    id: u64,
    label: String,
    #[csv(skip)]
    _extra: T,
}

#[test]
fn generic_struct() {
    assert_eq!(<Row<u8, 3> as CsvDecode>::field_names(), &["id", "label"]);
    assert_eq!(<Row<u8, 3> as CsvEncode>::field_names(), &["id", "label"]);
    assert_eq!(<Defaulted<'_> as CsvDecode>::field_names(), &["name"]);
}

#[derive(CsvDecode)]
struct Defaulted<'a, T: Default + 'a = (), const N: usize = 2> {
    name: &'a str,
    #[csv(skip)]
    marker: PhantomData<(T, [(); N])>,
}
