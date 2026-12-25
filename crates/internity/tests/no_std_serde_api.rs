// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Package-isolated serialization coverage for internity's `no_std` API.

#[cfg(not(feature = "std"))]
#[test]
fn no_std_serde_round_trips_strings_and_handles() {
    use internity::LocalLexicon;
    use internity::se::{SerializeInWith, SerializeReader};

    let mut lexicon = LocalLexicon::new();
    let sym = lexicon.intern("café");
    let reader = lexicon.freeze();
    let encoded = serde_json::to_string(&SerializeInWith::new(&sym, &reader)).unwrap();
    assert_eq!(encoded, r#""café""#);

    let corpus = serde_json::to_string(&SerializeReader(&reader)).unwrap();
    let restored: LocalLexicon = serde_json::from_str(&corpus).unwrap();
    assert_eq!(restored.resolve(sym), "café");
    let mut target = LocalLexicon::new();
    let decoded: internity::Sym = target.deserialize_in(&mut serde_json::Deserializer::from_str(&encoded)).unwrap();
    assert_eq!(target.resolve(decoded), "café");
}
