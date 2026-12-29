// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Package-isolated regression tests for internity's `no_std` public API.

#[cfg(not(feature = "std"))]
#[test]
fn no_std_local_freeze_and_checked_resolution() {
    use internity::{LocalLexicon, Reader, Sym};

    let mut lexicon = LocalLexicon::new();
    let first = lexicon.intern("café");
    let second = lexicon.intern_bytes(b"second").unwrap();
    assert_eq!(lexicon.intern("café"), first);
    _ = lexicon.intern_bytes(&[0xff]).unwrap_err();
    let live: &dyn Reader = &lexicon;
    assert_eq!(live.try_resolve(first), Some("café"));
    let reader = lexicon.freeze();
    assert_eq!(reader.len(), 2);
    assert_eq!(reader.resolve(first), "café");
    assert_eq!(reader.try_resolve(second), Some("second"));
    assert_eq!(reader.try_resolve(Sym::from_u32(u32::MAX).unwrap()), None);
    assert_eq!(reader.iter().collect::<Vec<_>>(), [(first, "café"), (second, "second")]);
}
