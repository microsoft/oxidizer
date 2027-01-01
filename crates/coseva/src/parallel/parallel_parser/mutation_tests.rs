// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::iter;
use std::time::Duration;

use super::*;
use crate::Location;
use crate::format::Csv;

fn nz(n: usize) -> NonZeroUsize {
    NonZeroUsize::new(n).unwrap()
}

#[test]
fn unavailable_parallelism_defaults_to_one_without_changing_reported_counts() {
    assert_eq!(clamp_worker_count(0).get(), 1);
    for count in [1, 2, 7] {
        assert_eq!(clamp_worker_count(count).get(), count);
    }
    assert!(available_worker_count().get() >= 1);
}

#[test]
fn owner_publication_and_ready_reads_do_not_lock_without_a_waiter() {
    let owners = ChunkOwners::new(3, 1);
    owners.assign(1, 7);
    assert_eq!(owners.wait_locks.load(Ordering::Relaxed), 0);
    assert_eq!(owners.wait_owner(1), Some(7));
    assert_eq!(owners.wait_locks.load(Ordering::Relaxed), 0);
    owners.close_all();
    assert_eq!(owners.wait_locks.load(Ordering::Relaxed), 0);
}

#[test]
fn aborting_collection_stops_readers_and_further_summary_work() {
    let input = b"x\n".repeat(256);
    let splits = Splits::new(
        &input,
        FormatOptions::CSV.dialect,
        Boundary {
            byte: 0,
            line: 1,
            record: 0,
        },
        8,
    );
    assert!(splits.chunk(0).is_some());
    let reached = splits.reached();
    assert!(reached.0 < input.len());
    let coordinator = CollectCoordinator::new();
    abort_collect_scan(&coordinator, &splits);
    assert!(!splits.exists(0));
    assert_eq!(splits.chunk(0), None);
    splits.scan();
    assert_eq!(splits.reached(), reached);
    assert!(matches!(coordinator.state.lock().unwrap().phase2, CollectPhase2::Abort));
}

#[test]
fn ordered_parsing_closes_every_worker_and_cancels_further_chunk_requests() {
    let input = b"x\n".repeat(128);
    let parser = ParallelParser::builder_with_options(FormatOptions::CSV, ParseOptions::new().headers(Headers::None))
        .threads(nz(2))
        .parallel_threshold(0)
        .build()
        .unwrap();
    for refusal in [None, Some(1), Some(2)] {
        ORDERED_FINAL_STATE.set(None);
        SPAWNED_THREADS.set(0);
        SPAWNS_BEFORE_REFUSAL.set(refusal);
        let result = parser.for_each_batch(&input, |_| Ok::<(), Error>(()));
        SPAWNS_BEFORE_REFUSAL.set(None);
        if refusal.is_some() {
            assert_eq!(result.unwrap_err().kind(), ErrorKind::Io(io::ErrorKind::WouldBlock));
        } else {
            result.unwrap();
        }
        assert_eq!(ORDERED_FINAL_STATE.get(), Some((0, true, true)));
        assert_eq!(SPAWNED_THREADS.get(), refusal.unwrap_or(3));
        SPAWNED_THREADS.set(0);
        SPAWNS_BEFORE_REFUSAL.set(refusal);
        let result = parser.byte_records(&input);
        SPAWNS_BEFORE_REFUSAL.set(None);
        if refusal.is_some() {
            assert_eq!(result.unwrap_err().kind(), ErrorKind::Io(io::ErrorKind::WouldBlock));
        } else {
            assert_eq!(result.unwrap().len(), 128);
        }
        assert_eq!(SPAWNED_THREADS.get(), refusal.unwrap_or(3));
    }
}

#[test]
fn collection_stops_reading_lengths_at_the_first_unused_chunk() {
    let input = vec![b'x'; 4096];
    let parser = ParallelParser::builder_with_options(FormatOptions::CSV, ParseOptions::new().headers(Headers::None))
        .threads(nz(2))
        .parallel_threshold(0)
        .build()
        .unwrap();
    COLLECT_LENGTH_READS.set(0);
    let records = parser.byte_records(&input).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].get(0), Some(input.as_slice()));
    assert_eq!(COLLECT_LENGTH_READS.get(), 2);
}

#[test]
fn a_disconnected_batch_consumer_stops_worker_claims_immediately() {
    let input = b"x\n".repeat(8);
    let options = ParseOptions::new().headers(Headers::None);
    let parser = ParallelParser::builder_with_options(FormatOptions::CSV, options.clone())
        .batch_records(nz(1))
        .build()
        .unwrap();
    let splits = Splits::from_boundaries(
        &input,
        &[
            Boundary {
                byte: 0,
                line: 1,
                record: 0,
            },
            Boundary {
                byte: 8,
                line: 5,
                record: 4,
            },
        ],
    );
    let cursor = AtomicUsize::new(0);
    let owners = ChunkOwners::new(2, 1);
    let work = OrderedWork {
        cursor: &cursor,
        owners: &owners,
        worker: 0,
    };
    let channel = worker_channel();
    drop(channel.receiver);
    parser.run_worker(&input, options, &splits, &work, &channel.sender, &channel.recycled);
    assert_eq!(cursor.load(Ordering::Relaxed), 1);
    assert_eq!(owners.slots[1].load(Ordering::Relaxed), UNASSIGNED_OWNER);
}

#[test]
fn an_empty_chunk_completion_does_not_wait_for_its_sender_to_disconnect() {
    let channel = worker_channel();
    channel.sender.try_send(Message::ChunkDone).unwrap();
    let (finished, completion) = mpsc::channel();
    let consumer = thread::spawn(move || {
        let splits = Splits::from_boundaries(
            b"",
            &[Boundary {
                byte: 0,
                line: 1,
                record: 0,
            }],
        );
        let owners = ChunkOwners::new(1, 1);
        owners.assign(0, 0);
        let mut calls = 0;
        let result = drain(vec![channel.receiver], &[channel.returns], &owners, &splits, &mut |_| {
            calls += 1;
            Ok::<(), Error>(())
        });
        finished.send((result, calls)).unwrap();
    });
    let result = completion.recv_timeout(Duration::from_secs(10));
    drop(channel.sender);
    consumer.join().unwrap();
    let (result, calls) = result.expect("ChunkDone must finish draining before sender shutdown");
    result.unwrap();
    assert_eq!(calls, 0);
}

#[test]
fn each_entry_point_allocates_the_requested_split_storage_only_when_threading() {
    let records = if cfg!(miri) { 64 } else { 2048 };
    let input = b"x\n".repeat(records);
    for (threads, threshold, expected) in [(1, 0, None), (2, input.len() + 1, None), (2, 0, Some(32))] {
        let parser = ParallelParser::builder_with_options(FormatOptions::CSV, ParseOptions::new().headers(Headers::None))
            .threads(nz(threads))
            .parallel_threshold(threshold)
            .build()
            .unwrap();
        for entry in 0..4 {
            SPLIT_STORAGE.set(None);
            COLLECT_STORAGE.set(None);
            match entry {
                0 => parser.for_each_batch(&input, |_| Ok::<(), Error>(())).unwrap(),
                1 => parser.for_each_record(&input, |_| Ok::<(), Error>(())).unwrap(),
                2 => {
                    parser.fold(&input, || (), |(), _| Ok::<(), Error>(())).unwrap();
                }
                _ => {
                    assert_eq!(parser.byte_records(&input).unwrap().len(), records);
                }
            }
            assert_eq!(SPLIT_STORAGE.get(), expected, "entry point {entry}");
            assert_eq!(
                COLLECT_STORAGE.get(),
                if entry == 3 { expected } else { None },
                "entry point {entry}"
            );
        }
    }
}

#[test]
fn returned_partial_batches_reserve_only_the_missing_records() {
    let input = b"a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n";
    let options = ParseOptions::new().headers(Headers::None);
    let parser = ParallelParser::builder_with_options(FormatOptions::CSV, options.clone())
        .batch_records(nz(3))
        .build()
        .unwrap();
    let mut reader = SliceReader::with_options(input, FormatOptions::CSV, options).unwrap();
    let mut calls = 0;
    BATCH_PUSH_REALLOCATIONS.set(0);
    parser
        .parse_chunk(
            &mut reader,
            Boundary {
                byte: 0,
                line: 1,
                record: 0,
            },
            ChunkEnd::Document(input),
            &mut Vec::new(),
            &mut Batch::default(),
            |batch, _| {
                calls += 1;
                if calls == 1 {
                    let mut returned = Vec::with_capacity(2);
                    returned.push(batch.0.into_iter().next().unwrap());
                    Ok(BatchDisposition::Reuse(Batch(returned)))
                } else {
                    assert_eq!(batch.0.capacity(), 4);
                    assert_eq!(BATCH_PUSH_REALLOCATIONS.get(), 0);
                    Ok(BatchDisposition::Stop)
                }
            },
        )
        .unwrap();
    assert_eq!(calls, 2);
}

#[test]
fn a_chunk_boundary_recycles_cached_records_beyond_the_final_row() {
    let input = b"a\nb\noutside\n";
    let options = ParseOptions::new().headers(Headers::None);
    let parser = ParallelParser::builder_with_options(FormatOptions::CSV, options.clone())
        .batch_records(nz(3))
        .build()
        .unwrap();
    let mut reader = SliceReader::with_options(input, FormatOptions::CSV, options).unwrap();
    let old = iter::once(b"cached".as_slice()).collect::<ByteRecord>();
    let mut batch = Batch(vec![old.clone(), old.clone(), old]);
    let mut pool = Vec::new();
    let mut calls = 0;
    assert!(
        parser
            .parse_chunk(
                &mut reader,
                Boundary {
                    byte: 0,
                    line: 1,
                    record: 0
                },
                ChunkEnd::Boundary(4),
                &mut pool,
                &mut batch,
                |batch, last| {
                    calls += 1;
                    assert!(last);
                    assert_eq!(batch.len(), 2);
                    assert_eq!(batch.0[0].get(0), Some(b"a".as_slice()));
                    assert_eq!(batch.0[1].get(0), Some(b"b".as_slice()));
                    Ok(BatchDisposition::Reuse(batch))
                },
            )
            .unwrap()
    );
    assert_eq!(calls, 1);
    assert_eq!(pool.len(), 1);
    assert_eq!(pool[0].get(0), Some(b"cached".as_slice()));
    assert_eq!(reader.location().byte, 4);
}

#[test]
fn collection_workers_do_not_parse_chunks_after_a_known_earlier_failure() {
    let input = b"a,b\nc\nd\ne\nf\ng\n";
    let options = ParseOptions::new().headers(Headers::None).field_count(FieldCount::Exact(1));
    let parser = ParallelParser::builder_with_options(FormatOptions::CSV, options.clone())
        .build()
        .unwrap();
    let splits = Splits::new(
        input,
        FormatOptions::CSV.dialect,
        Boundary {
            byte: 0,
            line: 1,
            record: 0,
        },
        8,
    );
    let cursor = AtomicUsize::new(0);
    let earliest = AtomicUsize::new(usize::MAX);
    let lens: Vec<_> = (0..splits.most_chunks()).map(|_| AtomicUsize::new(usize::MAX)).collect();
    let error = Mutex::new(None);
    let mut reached = None;
    for _ in 0..2 {
        let owned = parser.run_collect_worker(input, options.clone(), &splits, &cursor, &earliest, &lens, &error);
        assert_eq!(owned, []);
        assert_eq!(earliest.load(Ordering::Acquire), 0);
        assert!(lens.iter().all(|len| len.load(Ordering::Relaxed) == usize::MAX));
        if let Some(previous) = reached {
            assert_eq!(splits.reached(), previous, "a known failure must stop further split work");
        }
        reached = Some(splits.reached());
    }
    let error = error.lock().unwrap();
    assert_eq!(
        error.as_ref().unwrap().1.kind(),
        ErrorKind::FieldCountMismatch { expected: 1, actual: 2 }
    );
}

#[test]
fn collector_cancellation_between_claim_and_parse_preserves_completed_chunks_and_scan_work() {
    let input = b"a,b\nc\nd\ne\nf\ng\n";
    let options = ParseOptions::new().headers(Headers::None).field_count(FieldCount::Exact(1));
    let parser = ParallelParser::builder_with_options(FormatOptions::CSV, options.clone())
        .build()
        .unwrap();
    for cancel_at in [1, 2] {
        let splits = Splits::new(
            input,
            FormatOptions::CSV.dialect,
            Boundary {
                byte: 0,
                line: 1,
                record: 0,
            },
            8,
        );
        let cursor = AtomicUsize::new(0);
        let earlier = cursor.fetch_add(1, Ordering::Relaxed);
        let (start, end) = splits.chunk(earlier).unwrap();
        let earliest = AtomicUsize::new(usize::MAX);
        let lens: Vec<_> = (0..splits.most_chunks()).map(|_| AtomicUsize::new(usize::MAX)).collect();
        let error = Mutex::new(None);
        let mut reached = None;
        let owned = parser.run_collect_worker_checked(input, options.clone(), &splits, &cursor, &earliest, &lens, &error, |index| {
            if index == cancel_at {
                let mut earlier_parser = SliceReader::with_options(input, FormatOptions::CSV, options.clone()).unwrap();
                let failure = parse_collect_chunk(
                    &mut earlier_parser,
                    start,
                    end.map_or(ChunkEnd::Document(input), ChunkEnd::Boundary),
                )
                .unwrap_err();
                record_collect_error(earlier, failure, &earliest, &error);
                reached = Some(splits.reached());
            }
        });
        assert_eq!(owned.len(), cancel_at - 1);
        if cancel_at == 2 {
            assert_eq!(owned[0].0, 1);
            assert_eq!(owned[0].1[0].get(0), Some(b"c".as_slice()));
            assert_eq!(lens[1].load(Ordering::Relaxed), 1);
        }
        assert_eq!(cursor.load(Ordering::Relaxed), cancel_at + 1);
        assert_eq!(Some(splits.reached()), reached, "cancellation must prevent further boundary scans");
        for (index, len) in lens.iter().enumerate() {
            if cancel_at != 2 || index != 1 {
                assert_eq!(len.load(Ordering::Relaxed), usize::MAX);
            }
        }
    }
}

#[test]
fn a_collect_worker_returns_completed_chunks_before_its_own_later_parse_error() {
    let input = b"a\nb,c\nd\n";
    let options = ParseOptions::new().headers(Headers::None).field_count(FieldCount::Exact(1));
    let parser = ParallelParser::builder_with_options(FormatOptions::CSV, options.clone())
        .build()
        .unwrap();
    let splits = Splits::from_boundaries(
        input,
        &[
            Boundary {
                byte: 0,
                line: 1,
                record: 0,
            },
            Boundary {
                byte: 2,
                line: 2,
                record: 1,
            },
            Boundary {
                byte: 6,
                line: 3,
                record: 2,
            },
        ],
    );
    let earliest = AtomicUsize::new(usize::MAX);
    let error = Mutex::new(None);
    let lens: Vec<_> = (0..3).map(|_| AtomicUsize::new(usize::MAX)).collect();
    let owned = parser.run_collect_worker(input, options, &splits, &AtomicUsize::new(0), &earliest, &lens, &error);
    assert_eq!(owned.len(), 1);
    assert_eq!(owned[0].0, 0);
    assert_eq!(owned[0].1[0].get(0), Some(b"a".as_slice()));
    assert_eq!(earliest.load(Ordering::Relaxed), 1);
    assert_eq!(lens[0].load(Ordering::Relaxed), 1);
    assert_eq!(lens[1].load(Ordering::Relaxed), usize::MAX);
    assert_eq!(lens[2].load(Ordering::Relaxed), usize::MAX);
    assert_eq!(
        error.lock().unwrap().as_ref().unwrap().1.kind(),
        ErrorKind::FieldCountMismatch { expected: 1, actual: 2 }
    );
}

#[test]
fn small_chunk_batches_reserve_every_byte_sized_record_before_emission() {
    for prefixed in [false, true] {
        let mut source = if prefixed { b"prefix\n".to_vec() } else { Vec::new() };
        let start = Boundary {
            byte: source.len(),
            line: if prefixed { 2 } else { 1 },
            record: u64::from(prefixed),
        };
        source.extend_from_slice(b"\n\n\n\n\n");
        let options = ParseOptions::new().headers(Headers::None);
        let parser = ParallelParser::<Csv>::builder(options.clone()).build().unwrap();
        let mut reader = SliceReader::<Csv>::new(&source, options).unwrap();
        let mut emitted = 0;
        let completed = parser
            .parse_chunk(
                &mut reader,
                start,
                ChunkEnd::Document(&source),
                &mut Vec::new(),
                &mut Batch::default(),
                |batch, last| {
                    assert!(last);
                    assert_eq!(batch.len(), 5);
                    assert!(batch.0.capacity() <= 5, "the five-byte chunk must not trigger buffer doubling");
                    for (index, record) in batch.0.iter().enumerate() {
                        assert_eq!(record.byte_range(), start.byte + index..start.byte + index + 1);
                    }
                    emitted += 1;
                    Ok(BatchDisposition::Reuse(batch))
                },
            )
            .unwrap();
        assert!(completed);
        assert_eq!(emitted, 1);
    }
}

#[test]
fn serial_collection_preallocation_obeys_the_sample_boundary_and_document_budget() {
    for headed in [false, true] {
        let parser = ParallelParser::builder_with_options(
            FormatOptions::CSV,
            ParseOptions::new().headers(if headed { Headers::FirstRecord } else { Headers::None }),
        )
        .threads(nz(1))
        .build()
        .unwrap();
        for (count, expected_reserve) in [
            (0, None),
            (1, None),
            (63, None),
            (64, Some(4)),
            (65, Some(5)),
            (127, Some(70)),
            (128, Some(72)),
            (129, Some(73)),
            (256, Some(208)),
        ] {
            let mut input = if headed { b"head\n".to_vec() } else { Vec::new() };
            input.extend_from_slice(&b"x\n".repeat(count));
            LAST_COLLECTION_RESERVE.set(None);
            let records = parser.byte_records(&input).unwrap();
            assert_eq!(records.len(), count);
            assert_eq!(LAST_COLLECTION_RESERVE.get(), expected_reserve, "count={count}, headed={headed}");
            assert!(records.capacity() >= count);
            if let Some(extra) = expected_reserve {
                assert!(
                    records.capacity() >= 64 + extra,
                    "count={count}, headed={headed}, capacity={}",
                    records.capacity()
                );
            }
            for (i, record) in records.iter().enumerate() {
                assert_eq!(record.get(0), Some(b"x".as_slice()));
                assert_eq!(record.byte_range().start, usize::from(headed) * 5 + i * 2);
            }
        }

        // One-byte records hit the `total_bytes` cap so headroom never over-reserves
        // past one record per byte.
        let mut dense = if headed { b"head\n".to_vec() } else { Vec::new() };
        dense.extend_from_slice(&b"\n".repeat(128));
        LAST_COLLECTION_RESERVE.set(None);
        let records = parser.byte_records(&dense).unwrap();
        assert_eq!(records.len(), 128);
        assert_eq!(LAST_COLLECTION_RESERVE.get(), Some(64), "headed={headed}");
        assert!(records.capacity() >= 128);
    }
}

#[test]
fn chunk_collection_preallocation_uses_only_the_chunk_and_excludes_the_final_row_from_sampling() {
    for prefixed in [false, true] {
        for bounded in [false, true] {
            for (count, expected_reserve) in [
                (1, None),
                (15, None),
                (16, None),
                (17, Some(2)),
                (31, Some(16)),
                (32, Some(18)),
                (33, Some(19)),
                (64, Some(52)),
                (128, Some(120)),
            ] {
                let mut input = if prefixed { b"head\n".to_vec() } else { Vec::new() };
                let start = Boundary {
                    byte: input.len(),
                    line: if prefixed { 2 } else { 1 },
                    record: u64::from(prefixed),
                };
                input.extend_from_slice(&b"x\n".repeat(count));
                let end = input.len();
                if bounded {
                    input.extend_from_slice(b"outside,the,chunk\n");
                }
                let mut reader =
                    SliceReader::with_options(input.as_slice(), FormatOptions::CSV, ParseOptions::new().headers(Headers::None)).unwrap();
                LAST_COLLECTION_RESERVE.set(None);
                let records = parse_collect_chunk(
                    &mut reader,
                    start,
                    if bounded {
                        ChunkEnd::Boundary(end)
                    } else {
                        ChunkEnd::Document(&input)
                    },
                )
                .unwrap();
                assert_eq!(records.len(), count);
                assert_eq!(
                    LAST_COLLECTION_RESERVE.get(),
                    expected_reserve,
                    "count={count}, prefixed={prefixed}, bounded={bounded}"
                );
                assert!(records.capacity() >= count);
                if let Some(extra) = expected_reserve {
                    assert!(
                        records.capacity() >= 16 + extra,
                        "count={count}, prefixed={prefixed}, bounded={bounded}, capacity={}",
                        records.capacity()
                    );
                }
                assert_eq!(reader.location().byte, end);
                for (i, record) in records.iter().enumerate() {
                    assert_eq!(record.get(0), Some(b"x".as_slice()));
                    assert_eq!(record.byte_range().start, start.byte + i * 2);
                }
            }
        }
    }
}

#[test]
fn chunk_collection_at_document_end_does_not_fabricate_an_empty_record() {
    for input in [b"".as_slice(), b"head\n"] {
        let mut reader = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(Headers::None)).unwrap();
        let records = parse_collect_chunk(
            &mut reader,
            Boundary {
                byte: input.len(),
                line: if input.is_empty() { 1 } else { 2 },
                record: u64::from(!input.is_empty()),
            },
            ChunkEnd::Document(input),
        )
        .unwrap();
        assert_eq!(records, [] as [ByteRecord; 0]);
        assert_eq!(records.capacity(), 0);
        assert_eq!(reader.location().byte, input.len());
    }
}

#[test]
fn eof_after_ignored_tail_emits_partial_batches_and_recycles_every_unused_record() {
    let format = FormatOptions::CSV.comment(Some(b'#'));
    let parallel = ParallelParser::builder_with_options(FormatOptions::CSV, ParseOptions::new().headers(Headers::None))
        .batch_records(nz(3))
        .build()
        .expect("valid parser");
    for (input, rows) in [(b"".as_slice(), 0), (b"a\n#ignored\n", 1), (b"a\nb\n#ignored\n", 2)] {
        for cached in [0, 3] {
            let mut reader = SliceReader::with_options(input, format, ParseOptions::new().headers(Headers::None)).unwrap();
            let old = iter::once(b"old".as_slice()).collect::<ByteRecord>();
            let mut batch = Batch(vec![old; cached]);
            let mut pool = Vec::new();
            let mut emitted = Vec::new();
            let finished = parallel
                .parse_chunk(
                    &mut reader,
                    Boundary {
                        byte: 0,
                        line: 1,
                        record: 0,
                    },
                    ChunkEnd::Document(input),
                    &mut pool,
                    &mut batch,
                    |batch, done| {
                        assert!(done);
                        emitted.extend(batch.0.iter().map(|record| record.get(0).unwrap().to_vec()));
                        Ok(BatchDisposition::Reuse(batch))
                    },
                )
                .unwrap();
            assert_eq!(finished, rows > 0);
            assert_eq!(emitted, [b"a".to_vec(), b"b".to_vec()][..rows]);
            assert_eq!(batch.len(), rows);
            assert_eq!(pool.len(), if cached == 0 { 1 } else { cached - rows });
        }
    }
}

#[test]
fn pending_parse_errors_flush_only_valid_records_and_honor_consumer_stop_or_failure() {
    let input = b"a\n\"bad\"x\n";
    let parallel = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
        .batch_records(nz(3))
        .build()
        .unwrap();
    for cached in [0, 3] {
        for action in 0..3 {
            let mut reader = SliceReader::<Csv>::new(input, ParseOptions::new().headers(Headers::None)).unwrap();
            let old = iter::once(b"old".as_slice()).collect::<ByteRecord>();
            let mut batch = Batch(vec![old; cached]);
            let mut pool = Vec::new();
            let mut calls = 0;
            let result = parallel.parse_chunk(
                &mut reader,
                Boundary {
                    byte: 0,
                    line: 1,
                    record: 0,
                },
                ChunkEnd::Document(input),
                &mut pool,
                &mut batch,
                |batch, done| {
                    calls += 1;
                    assert!(!done);
                    assert_eq!(batch.len(), 1);
                    assert_eq!(batch.0[0].get(0), Some(b"a".as_slice()));
                    match action {
                        0 => Ok(BatchDisposition::Stop),
                        1 => Ok(BatchDisposition::Reuse(batch)),
                        _ => Err(Error::new(ErrorKind::Encode, Location::UNKNOWN)),
                    }
                },
            );
            assert_eq!(calls, 1);
            assert_eq!(pool.len(), if cached == 0 { 0 } else { cached - 1 });
            if action == 0 {
                assert!(!result.expect("stop hides the pending parse error"));
            } else {
                assert_eq!(
                    result.unwrap_err().kind(),
                    if action == 1 {
                        ErrorKind::UnexpectedByteAfterQuote(b'x')
                    } else {
                        ErrorKind::Encode
                    }
                );
            }
        }
    }
}

#[test]
fn owner_assignment_and_close_wake_a_registered_waiter_without_hanging_the_test() {
    for close in [false, true] {
        let owners = Arc::new(ChunkOwners::new(2, 1));
        let (observer, registration) = mpsc::channel();
        owners.wait_observer.set(observer).unwrap();
        let (send, receive) = mpsc::channel();
        let child = {
            let owners = Arc::clone(&owners);
            thread::spawn(move || {
                let result = owners.wait_owner(1);
                send.send(result).unwrap();
            })
        };
        assert_eq!(registration.recv_timeout(Duration::from_secs(30)).unwrap(), 1);
        {
            // The child releases this lock when it enters the condition wait.
            let _guard = owners.wait_lock.lock().unwrap();
            assert_eq!(owners.waiting_chunk.load(Ordering::Relaxed), 1);
        }
        let publisher = {
            let owners = Arc::clone(&owners);
            thread::spawn(move || {
                if close {
                    owners.close_all();
                } else {
                    owners.assign(1, 7);
                }
            })
        };
        let result = receive.recv_timeout(Duration::from_secs(30));
        // Release the child even when a mutated notification or registration was lost.
        owners.slots[1].store(7, Ordering::Release);
        owners.closed.store(true, Ordering::Release);
        {
            let _guard = owners.wait_lock.lock().unwrap();
            owners.wait_cv.notify_all();
        }
        child.join().unwrap();
        publisher.join().unwrap();
        assert_eq!(result.unwrap(), if close { None } else { Some(7) });
        assert_eq!(owners.waiting_chunk.load(Ordering::Relaxed), usize::MAX);
    }
}

#[test]
fn owner_tables_close_only_when_the_last_worker_finishes() {
    let owners = ChunkOwners::new(3, 1);
    assert_eq!(owners.slots.len(), 3);
    assert_eq!(owners.waiting_chunk.load(Ordering::Relaxed), usize::MAX);
    owners.add_worker();
    assert_eq!(owners.active_workers.load(Ordering::Relaxed), 2);
    {
        let _worker = WorkerFinishGuard(&owners);
    }
    assert_eq!(owners.active_workers.load(Ordering::Relaxed), 1);
    assert!(!owners.closed.load(Ordering::Relaxed));
    owners.assign(1, 7);
    assert_eq!(owners.wait_owner(1), Some(7));
    owners.worker_finished();
    assert_eq!(owners.active_workers.load(Ordering::Relaxed), 0);
    assert!(owners.closed.load(Ordering::Relaxed));
    assert_eq!(owners.wait_owner(0), None);
    assert_eq!(owners.waiting_chunk.load(Ordering::Relaxed), usize::MAX);
    assert_eq!(owners.wait_owner_slow(1), Some(7));
    assert_eq!(owners.waiting_chunk.load(Ordering::Relaxed), usize::MAX);
    let empty = ChunkOwners::new(0, 0);
    assert!(empty.slots.is_empty());
    assert!(empty.closed.load(Ordering::Relaxed));
}

#[test]
fn collection_errors_keep_the_earliest_chunk_and_its_error() {
    let earliest = AtomicUsize::new(usize::MAX);
    let first = Mutex::new(None);
    for (chunk, kind, expected) in [
        (7, ErrorKind::InvalidDigit, 7),
        (7, ErrorKind::OutOfRange, 7),
        (9, ErrorKind::OutOfRange, 7),
        (3, ErrorKind::InvalidValue, 3),
    ] {
        record_collect_error(chunk, Error::new(kind, Location::START), &earliest, &first);
        assert_eq!(earliest.load(Ordering::Acquire), expected);
        let guard = first.lock().expect("test lock");
        let (index, error) = guard.as_ref().expect("error recorded");
        assert_eq!(*index, expected);
        assert_eq!(
            error.kind(),
            if expected == 7 {
                ErrorKind::InvalidDigit
            } else {
                ErrorKind::InvalidValue
            }
        );
    }
}

#[test]
fn collection_guards_report_panics_but_completed_guards_do_not_arrive_twice() {
    let coordinator = CollectCoordinator::new();
    {
        let guard = coordinator.state.lock().expect("test lock");
        assert_eq!(guard.expected, 0);
        assert_eq!(guard.arrived, 0);
    }
    assert!(!coordinator.wait_phase1(0));
    coordinator.abort();
    assert_eq!(coordinator.notifications.load(Ordering::Relaxed), 1);
    {
        let mut completed = CollectPhaseGuard::new(&coordinator);
        assert!(matches!(completed.finish_phase1(), CollectPhase2::Abort));
        assert!(completed.completed);
    }
    assert_eq!(coordinator.notifications.load(Ordering::Relaxed), 1);
    {
        let state = coordinator.state.lock().expect("test lock");
        assert_eq!(state.arrived, 1);
        assert!(!state.panicked);
    }
    {
        let _unfinished = CollectPhaseGuard::new(&coordinator);
    }
    let state = coordinator.state.lock().expect("test lock");
    assert_eq!(state.arrived, 2);
    assert!(state.panicked);
    assert_eq!(coordinator.notifications.load(Ordering::Relaxed), 2);
}

#[test]
fn a_panicked_collector_does_not_wait_for_workers_still_in_phase_one() {
    let coordinator = CollectCoordinator::new();
    let pending = CollectPhaseGuard::new(&coordinator);
    {
        let _failed = CollectPhaseGuard::new(&coordinator);
    }
    assert!(coordinator.wait_phase1(2));
    drop(pending);
}

#[test]
fn reused_batches_keep_at_most_one_batch_of_spares() {
    for capacity in [0, 1, 2, 3, 4] {
        let mut batch = Batch::new();
        let mut pool = Vec::new();
        for iteration in 1..=32 {
            let records = (0..3).map(|i| iter::once(i.to_string()).collect::<ByteRecord>()).collect();
            assert!(take_back(BatchDisposition::Reuse(Batch(records)), &mut batch, &mut pool, capacity).is_continue());
            assert_eq!(batch.len(), capacity.min(3));
            assert_eq!(pool.len(), (iteration * (3 - capacity.min(3))).min(capacity));
            let all: Vec<_> = batch.0.iter().chain(&pool).take(3).map(|record| record.get(0)).collect();
            assert_eq!(
                all,
                [Some(b"0".as_slice()), Some(b"1".as_slice()), Some(b"2".as_slice())][..(2 * capacity).min(3)]
            );
        }
        assert!(take_back(BatchDisposition::Stop, &mut batch, &mut pool, capacity).is_break());
    }
}

#[test]
fn dense_prefix_followed_by_wide_rows_caps_speculative_collection_reservation() {
    let wide = vec![b'w'; 100_000];

    // Serial collection samples after 64 rows; without a cap the 2-byte prefix
    // followed by 200 KiB of wide rows would reserve >100k slots upfront.
    let mut serial_input = b"x\n".repeat(64);
    for _ in 0..2 {
        serial_input.extend_from_slice(&wide);
        serial_input.push(b'\n');
    }
    let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
        .threads(nz(1))
        .build()
        .unwrap();
    LAST_COLLECTION_RESERVE.set(None);
    let records = parser.byte_records(&serial_input).unwrap();
    assert_eq!(records.len(), 66);
    assert_eq!(LAST_COLLECTION_RESERVE.get(), Some(MAX_SPECULATIVE_RECORD_RESERVE));
    assert!(
        records.capacity() <= 64 + MAX_SPECULATIVE_RECORD_RESERVE,
        "serial capacity {} exceeded cap {}",
        records.capacity(),
        64 + MAX_SPECULATIVE_RECORD_RESERVE
    );
    for (index, record) in records[..64].iter().enumerate() {
        assert_eq!(record.get(0), Some(b"x".as_slice()));
        assert_eq!(record.byte_range(), index * 2..index * 2 + 2);
    }
    assert_eq!(records[64].get(0), Some(wide.as_slice()));
    assert_eq!(records[64].byte_range(), 128..128 + wide.len() + 1);
    assert_eq!(records[65].get(0), Some(wide.as_slice()));
    assert_eq!(records[65].byte_range(), 128 + wide.len() + 1..serial_input.len());

    // Per-chunk collection samples after 16 rows and must apply the same cap.
    let mut chunk_input = b"x\n".repeat(16);
    for _ in 0..2 {
        chunk_input.extend_from_slice(&wide[..50_000]);
        chunk_input.push(b'\n');
    }
    let mut reader = SliceReader::<Csv>::new(&chunk_input, ParseOptions::new().headers(Headers::None)).unwrap();
    LAST_COLLECTION_RESERVE.set(None);
    let chunk_records = parse_collect_chunk(
        &mut reader,
        Boundary {
            byte: 0,
            line: 1,
            record: 0,
        },
        ChunkEnd::Document(&chunk_input),
    )
    .unwrap();
    assert_eq!(chunk_records.len(), 18);
    assert_eq!(LAST_COLLECTION_RESERVE.get(), Some(MAX_SPECULATIVE_RECORD_RESERVE));
    assert!(
        chunk_records.capacity() <= 16 + MAX_SPECULATIVE_RECORD_RESERVE,
        "chunk capacity {} exceeded cap {}",
        chunk_records.capacity(),
        16 + MAX_SPECULATIVE_RECORD_RESERVE
    );
    assert_eq!(chunk_records[16].get(0), Some(&wide[..50_000]));
    assert_eq!(chunk_records[17].get(0), Some(&wide[..50_000]));

    // Parse errors after the dense prefix keep their exact error kind and byte offset.
    let mut malformed = b"x\n".repeat(64);
    malformed.push(b'"');
    malformed.extend_from_slice(&wide);
    LAST_COLLECTION_RESERVE.set(None);
    let error = parser.byte_records(&malformed).unwrap_err();
    assert_eq!(LAST_COLLECTION_RESERVE.get(), Some(MAX_SPECULATIVE_RECORD_RESERVE));
    assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
    assert_eq!(error.location().byte, malformed.len());
}

#[test]
fn large_batch_records_caps_initial_reservation_but_preserves_flush_limit() {
    let wide = vec![b'a'; 32_768];
    let mut sparse = Vec::with_capacity((wide.len() + 1) * 2);
    for _ in 0..2 {
        sparse.extend_from_slice(&wide);
        sparse.push(b'\n');
    }

    for batch_records in [1_000_000, usize::MAX] {
        for threads in [1, 2] {
            let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
                .threads(nz(threads))
                .parallel_threshold(0)
                .batch_records(nz(batch_records))
                .build()
                .unwrap();
            let mut collected = Vec::new();
            parser
                .for_each_batch::<_, Error>(&sparse, |batch| {
                    assert!(
                        batch.capacity() <= MAX_INITIAL_BATCH_RESERVE,
                        "batch capacity {} exceeded cap {} (batch_records={batch_records}, threads={threads})",
                        batch.capacity(),
                        MAX_INITIAL_BATCH_RESERVE
                    );
                    collected.append(batch);
                    Ok(())
                })
                .unwrap();
            assert_eq!(collected.len(), 2);
            assert_eq!(collected[0].get(0), Some(wide.as_slice()));
            assert_eq!(collected[1].get(0), Some(wide.as_slice()));
        }
    }

    // Early consumer stop on a sparse input with a huge batch limit never over-reserves.
    let mut early_input = Vec::with_capacity((wide.len() + 1) * 4);
    for _ in 0..4 {
        early_input.extend_from_slice(&wide);
        early_input.push(b'\n');
    }
    let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
        .threads(nz(1))
        .batch_records(nz(usize::MAX))
        .build()
        .unwrap();
    let error = parser
        .for_each_batch::<_, Error>(&early_input, |batch| {
            assert!(batch.capacity() <= MAX_INITIAL_BATCH_RESERVE);
            Err(Error::detailed(ErrorKind::Configuration, "stop early"))
        })
        .unwrap_err();
    assert_eq!(error.to_string(), "stop early");

    // A configured `batch_records` larger than MAX_INITIAL_BATCH_RESERVE still
    // governs batch flushing by letting the Vec grow naturally as records arrive.
    let flush_limit = MAX_INITIAL_BATCH_RESERVE + 17;
    let dense = b"x\n".repeat(flush_limit + 1);
    let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
        .threads(nz(1))
        .batch_records(nz(flush_limit))
        .build()
        .unwrap();
    let mut batch_sizes = Vec::new();
    parser
        .for_each_batch::<_, Error>(&dense, |batch| {
            batch_sizes.push(batch.len());
            Ok(())
        })
        .unwrap();
    assert_eq!(batch_sizes, [flush_limit, 1]);
}
