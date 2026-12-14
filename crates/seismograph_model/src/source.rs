// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph::snapshot::SourceSnapshot;
use seismograph_rallocator::snapshot::{self, BackendState, Header};
use seismograph_rallocator::{mimalloc, snmalloc, source};

use crate::Error;

pub(crate) struct Metadata {
    pub(crate) runtime: Option<seismograph_runtime::snapshot::Snapshot>,
    pub(crate) snmalloc: Option<(Header, snmalloc::State)>,
    pub(crate) mimalloc: Option<(Header, mimalloc::State)>,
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
            // #[gamma::skip(loop.delete_continue, tag = "equivalent", reason = "Runtime, native allocator, and mimalloc source IDs are distinct constants, so the remaining ID comparisons cannot match this entry.")]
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
        snmalloc: snmalloc_source.map(decode_snmalloc).transpose()?,
        mimalloc: mimalloc_source.map(decode_mimalloc).transpose()?,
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

fn decode_allocator(entry: &SourceSnapshot) -> Result<snapshot::Snapshot, Error> {
    if entry.schema_version != snapshot::SCHEMA_VERSION {
        return Err(Error::invalid_source(format!(
            "unsupported allocator source schema {}",
            entry.schema_version
        )));
    }
    snapshot::decode(&entry.data).map_err(|source| Error::source("invalid allocator source payload", source))
}

fn decode_snmalloc(entry: &SourceSnapshot) -> Result<(Header, snmalloc::State), Error> {
    let payload = decode_allocator(entry)?;
    match payload.backend {
        BackendState::Snmalloc(state) => Ok((payload.header, state)),
        BackendState::Mimalloc(_) => Err(Error::invalid_source(
            "native allocator source contains a mimalloc allocator payload",
        )),
    }
}

fn decode_mimalloc(entry: &SourceSnapshot) -> Result<(Header, mimalloc::State), Error> {
    let payload = decode_allocator(entry)?;
    match payload.backend {
        BackendState::Mimalloc(state) => Ok((payload.header, state)),
        BackendState::Snmalloc(_) => Err(Error::invalid_source("mimalloc source contains a snmalloc allocator payload")),
    }
}
