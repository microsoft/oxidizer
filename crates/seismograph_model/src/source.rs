// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph::snapshot::SourceSnapshot;
use seismograph_rallocator::snapshot::{self, BackendState};
use seismograph_rallocator::source;

use crate::Error;

pub(crate) struct Metadata {
    pub(crate) runtime: Option<seismograph_runtime::snapshot::Snapshot>,
    pub(crate) snmalloc: Option<snapshot::Snapshot>,
    pub(crate) mimalloc: Option<snapshot::Snapshot>,
}

pub(crate) fn decode(sources: &[SourceSnapshot]) -> Result<Metadata, Error> {
    let mut runtime_source = None;
    let mut snmalloc_source = None;
    let mut mimalloc_source = None;

    for entry in sources {
        if entry.id == seismograph_runtime::snapshot::source::ID {
            if runtime_source.replace(entry).is_some() {
                return Err(Error::invalid_source("multiple runtime sources make the capture ambiguous"));
            }
            continue;
        }
        if entry.id == source::ID {
            if snmalloc_source.replace(entry).is_some() {
                return Err(Error::invalid_source(
                    "multiple native allocator sources make the inventory ambiguous",
                ));
            }
        } else if entry.id == source::MIMALLOC_ID && mimalloc_source.replace(entry).is_some() {
            return Err(Error::invalid_source("multiple mimalloc sources make the inventory ambiguous"));
        }
    }

    Ok(Metadata {
        runtime: runtime_source.map(decode_runtime).transpose()?,
        snmalloc: snmalloc_source.map(|entry| decode_allocator(entry, false)).transpose()?,
        mimalloc: mimalloc_source.map(|entry| decode_allocator(entry, true)).transpose()?,
    })
}

fn decode_runtime(entry: &SourceSnapshot) -> Result<seismograph_runtime::snapshot::Snapshot, Error> {
    if !seismograph_runtime::snapshot::source::supports_schema_version(entry.schema_version) {
        return Err(Error::invalid_source(format!(
            "unsupported runtime source schema {}",
            entry.schema_version
        )));
    }
    seismograph_runtime::snapshot::decode(&entry.data).map_err(|source| Error::source("invalid runtime source payload", source))
}

fn decode_allocator(entry: &SourceSnapshot, expect_mimalloc: bool) -> Result<snapshot::Snapshot, Error> {
    if entry.schema_version != snapshot::SCHEMA_VERSION {
        return Err(Error::invalid_source(format!(
            "unsupported allocator source schema {}",
            entry.schema_version
        )));
    }
    let payload = snapshot::decode(&entry.data).map_err(|source| Error::source("invalid allocator source payload", source))?;
    match (&payload.backend, expect_mimalloc) {
        (BackendState::Snmalloc(_), false) | (BackendState::Mimalloc(_), true) => Ok(payload),
        (BackendState::Snmalloc(_), true) => Err(Error::invalid_source("mimalloc source contains a snmalloc allocator payload")),
        (BackendState::Mimalloc(_), false) => Err(Error::invalid_source(
            "native allocator source contains a mimalloc allocator payload",
        )),
    }
}
