// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Deserializes borrowed local collections and reuses their arena between batches.

use multitude::de::LocalDeserializeIn;
use multitude::strings::LocalString;
use multitude::vec::LocalVec;
use multitude::{LocalArena, LocalBox};

/// A batch whose growable fields borrow the arena used for deserialization.
#[derive(LocalDeserializeIn)]
struct Record<'a> {
    name: LocalString<'a>,
    values: LocalVec<'a, u64>,
    label: LocalBox<str>,
}

fn main() -> serde_json::Result<()> {
    let mut arena = LocalArena::new();

    {
        let first: Record<'_> = arena.deserialize_json(r#"{"name":"first","values":[1,2],"label":"owned"}"#)?;
        assert_eq!(first.name.as_str(), "first");
        assert_eq!(first.values.as_slice(), &[1, 2]);
        assert_eq!(&*first.label, "owned");
    }

    // Reset rewinds eligible chunks only after the arena-borrowed LocalString
    // and LocalVec from the previous batch have dropped.
    arena.reset();

    let second: Record<'_> = arena.deserialize_json(r#"{"name":"second","values":[3,5,8],"label":"next"}"#)?;
    assert_eq!(second.name.as_str(), "second");
    assert_eq!(second.values.as_slice(), &[3, 5, 8]);
    assert_eq!(&*second.label, "next");
    Ok(())
}
