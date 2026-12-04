// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Decode allocator sources without conflating their backend-specific state.

use std::sync::Arc;

use seismograph::snapshot::SourceSnapshot;
use seismograph_rallocator::snapshot::{self, BackendState};
use seismograph_rallocator::source;

use crate::allocator_view::Snapshot;
use crate::snapshot_error::Error;

pub(crate) fn decode(sources: &[SourceSnapshot]) -> Result<Snapshot, Error> {
    let native = native_source(sources)?;
    let mimalloc = find(sources, source::MIMALLOC_ID, Error::DuplicateMimallocSource)?;
    let mut view = Snapshot::event_only();
    // Independent backend fields commute; no diagnostic priority is promised.
    // #[gamma::skip(collection.reverse_array)]
    for entry in [native, mimalloc].into_iter().flatten() {
        if entry.schema_version != snapshot::SCHEMA_VERSION {
            return Err(Error::UnsupportedSchema(entry.schema_version));
        }
        let payload = snapshot::decode(&entry.data).map_err(Error::DecodeAllocator)?;
        let (backend, matches_source) = match &payload.backend {
            BackendState::Snmalloc(_) => ("snmalloc", entry.id == source::ID),
            BackendState::Mimalloc(_) => ("mimalloc", entry.id == source::MIMALLOC_ID),
        };
        if !matches_source {
            return Err(Error::SourceBackendMismatch {
                source: if entry.id == source::ID { "snmalloc" } else { "mimalloc" },
                backend,
            });
        }
        attach(&mut view, payload);
    }
    Ok(view)
}

pub(crate) fn native_source(sources: &[SourceSnapshot]) -> Result<Option<&SourceSnapshot>, Error> {
    find(sources, source::ID, Error::DuplicateAllocatorSource)
}

fn find(sources: &[SourceSnapshot], id: seismograph::snapshot::SourceId, duplicate: Error) -> Result<Option<&SourceSnapshot>, Error> {
    let mut matching = sources.iter().filter(|source| source.id == id);
    let source = matching.next();
    if matching.next().is_some() {
        return Err(duplicate);
    }
    Ok(source)
}

fn attach(view: &mut Snapshot, payload: snapshot::Snapshot) {
    let snapshot::Snapshot { header, backend } = payload;
    match backend {
        BackendState::Snmalloc(state) => view.native = Some(Arc::new((header, state).into())),
        BackendState::Mimalloc(state) => {
            view.mimalloc = Some(Arc::new(snapshot::Snapshot {
                header,
                backend: BackendState::Mimalloc(state),
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use seismograph::snapshot::SourceSnapshot;
    use seismograph_rallocator::{snapshot, source};

    use super::decode;
    use crate::mimalloc_view::fixture;
    use crate::snapshot_error::Error;

    fn decode_container(sources: &[SourceSnapshot]) -> Result<crate::allocator_view::Snapshot, Error> {
        let container = seismograph::snapshot::decode(&fixture::container(sources)).unwrap();
        decode(&container.sources)
    }

    fn native_source() -> SourceSnapshot {
        fixture::source(&snapshot::Snapshot::from(crate::native_view::fixture::snapshot()))
    }

    fn mimalloc_source() -> SourceSnapshot {
        fixture::source(&fixture::snapshot())
    }

    fn edited(mut source: SourceSnapshot, edit: impl FnOnce(&mut SourceSnapshot)) -> SourceSnapshot {
        edit(&mut source);
        source
    }

    #[test]
    fn each_backend_source_decodes_into_its_own_view_without_inventing_evidence() {
        let native = crate::native_view::fixture::snapshot();
        let mimalloc = fixture::snapshot();

        let decoded = decode_container(&[]).unwrap();
        assert_eq!(
            (decoded.native, decoded.mimalloc, decoded.allocator_state_available),
            (None, None, false)
        );

        let decoded = decode_container(&[native_source()]).unwrap();
        assert_eq!((decoded.native.as_deref(), decoded.mimalloc.as_deref()), (Some(&native), None));

        let decoded = decode_container(&[mimalloc_source()]).unwrap();
        assert_eq!((decoded.native.as_deref(), decoded.mimalloc.as_deref()), (None, Some(&mimalloc)));

        // Each payload keeps its own recording session whether or not the sessions match.
        for session_id in [native.session_id, native.session_id + 1] {
            let mut payload = fixture::snapshot();
            payload.header.session_id = session_id;

            let decoded = decode_container(&[native_source(), fixture::source(&payload)]).unwrap();

            assert_eq!(
                (decoded.native.as_deref(), decoded.mimalloc.as_deref()),
                (Some(&native), Some(&payload))
            );
        }
    }

    #[test]
    fn invalid_allocator_sources_are_rejected_without_being_coerced_into_another_backend() {
        // The native codec writes a previous-schema payload that a current outer header must not describe.
        let previous_payload = {
            let native = crate::native_view::fixture::snapshot();
            let mut data = vec![0; seismograph_rallocator::encoded_len(&native).unwrap()];
            seismograph_rallocator::encode(&native, &mut data).unwrap();
            data[8..10].copy_from_slice(&3_u16.to_le_bytes());
            edited(native_source(), |source| source.data = data)
        };
        let cases = [
            (
                "mimalloc payload under the snmalloc id",
                edited(mimalloc_source(), |source| source.id = source::ID),
            ),
            (
                "snmalloc payload under the mimalloc id",
                edited(native_source(), |source| source.id = source::MIMALLOC_ID),
            ),
            (
                "snmalloc source with the previous outer schema",
                edited(native_source(), |source| source.schema_version = 3),
            ),
            (
                "mimalloc source with the previous outer schema",
                edited(mimalloc_source(), |source| source.schema_version = 3),
            ),
            (
                "unknown outer schema without payload bytes",
                edited(mimalloc_source(), |source| {
                    source.schema_version = 99;
                    source.data.clear();
                }),
            ),
            ("previous payload under the current outer schema", previous_payload),
            (
                "truncated mimalloc payload",
                edited(mimalloc_source(), |source| {
                    source.data.pop();
                }),
            ),
            ("unknown backend tag", edited(mimalloc_source(), |source| source.data[10] = u8::MAX)),
        ];

        let transcript = cases
            .iter()
            .map(|(case, source)| format!("{case}: {}", decode_container(std::slice::from_ref(source)).unwrap_err()))
            .collect::<Vec<_>>()
            .join("\n");

        insta::assert_snapshot!("allocator_source_rejections", transcript);
    }

    #[test]
    fn duplicate_backend_ids_are_rejected_at_both_container_and_preparation_boundaries() {
        let mut transcript = Vec::new();
        for (backend, mut sources) in [
            ("mimalloc", [mimalloc_source(), native_source()]),
            ("snmalloc", [native_source(), mimalloc_source()]),
        ] {
            let valid = seismograph::snapshot::decode(&fixture::container(&sources)).unwrap();
            assert_eq!(valid.sources, sources);
            sources[1].id = sources[0].id;

            let container = seismograph::snapshot::decode(&fixture::container(&sources)).unwrap_err();
            let preparation = decode(&sources).unwrap_err();

            transcript.push(format!(
                "duplicate {backend} ids: container: {container}; preparation: {preparation}"
            ));
        }

        insta::assert_snapshot!("allocator_source_duplicates", transcript.join("\n"));
    }
}
