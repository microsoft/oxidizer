// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Included by index.rs so the shared suite registers both measuring engines.
mod index_scaling {
    use std::hint::black_box;
    use std::io::{Cursor, Write as _};
    use std::num::NonZeroUsize;

    use coseva::index::{CsvIndex, CsvIndexReader, IndexOptions};

    pub(super) const GROUP: &str = "index_scaling";
    pub(super) const SMALL: usize = 262_144;
    pub(super) const LARGE: usize = 1_048_576;
    pub(super) const ONE_BUILD: NonZeroUsize = NonZeroUsize::new(1).expect("nonzero");
    pub(super) const FOUR_BUILDS: NonZeroUsize = NonZeroUsize::new(4).expect("nonzero");
    const SEEKS: usize = 64;

    pub(super) struct Source {
        input: Vec<u8>,
        rows: usize,
        multiline: bool,
    }

    pub(super) fn source(rows: usize, multiline: bool) -> Source {
        let mut input = Vec::with_capacity(rows * 48);
        for id in 0..rows {
            if multiline {
                writeln!(input, "{id},\"line one\nline \"\"two\"\"\",17").expect("writing to Vec cannot fail");
            } else {
                writeln!(input, "{id},line one line two,17").expect("writing to Vec cannot fail");
            }
        }
        Source { input, rows, multiline }
    }

    pub(super) struct State {
        source: Source,
        index: CsvIndex,
        reader: CsvIndexReader<Cursor<Vec<u8>>>,
    }

    /// Build the source, owned index, and unverified wire-index reader outside
    /// timing.
    ///
    /// Each `*_seek_x64` sample times a cold batch of 64 seeks rather than
    /// pure steady-state lookup:
    /// - `bound_seek_x64` calls `CsvIndex::bind` once inside the timed body
    ///   before the 64-seek loop, which hashes the full source buffer.
    /// - `reader_bound_seek_x64` calls `CsvIndexReader::bind_reader` once
    ///   inside the timed body, which inspects the wire index on first use,
    ///   checks source length, and initializes reusable parser/cache state.
    /// - `reader_seek_x64` inspects the wire index on its first
    ///   `parser_at_reader` call inside the timed loop.
    pub(super) fn state(rows: usize, multiline: bool) -> State {
        let mut same_block_hits = 0;
        let mut cross_block_seeks = 0;
        let mut previous = target(0, rows);
        for i in 1..SEEKS {
            let current = target(i, rows);
            assert_ne!(current, previous, "consecutive seeks should target distinct records");
            if current / 64 == previous / 64 {
                same_block_hits += 1;
            } else {
                cross_block_seeks += 1;
            }
            previous = current;
        }
        assert_eq!(same_block_hits, SEEKS / 2);
        assert_eq!(cross_block_seeks, SEEKS / 2 - 1);

        let source = source(rows, multiline);
        let index = CsvIndex::build(&source.input, IndexOptions::default()).expect("valid source");
        assert_eq!(index.len(), rows);
        let mut wire = Cursor::new(Vec::new());
        index.save_to(&mut wire).expect("save index");
        wire.set_position(0);
        let reader = CsvIndexReader::new(wire).expect("load index");
        State { source, index, reader }
    }

    fn target(i: usize, rows: usize) -> usize {
        // Pair each directory-spanning block seek with an immediate follow-up
        // probe inside the same 64-record block so single-block caches hit.
        let blocks = rows / 64;
        let pair = i / 2;
        let block = (pair * 104_729) % blocks;
        let base = block * 64;
        if i.is_multiple_of(2) {
            base + (pair * 7) % 32
        } else {
            base + 32 + (pair * 11) % 32
        }
    }

    fn expected(source: &Source) -> u64 {
        (0..SEEKS).map(|i| target(i, source.rows) as u64).sum::<u64>() + SEEKS as u64 * if source.multiline { 19 } else { 17 }
    }

    fn sum(record: &coseva::Record<'_>) -> u64 {
        record.parse::<u64>(0).expect("integer id").expect("id field") + record.get(1).expect("payload field").len() as u64
    }

    pub(super) fn build(source: Source, repeats: NonZeroUsize) -> (Vec<CsvIndex>, Source) {
        let indexes = (0..repeats.get())
            .map(|_| CsvIndex::build(black_box(&source.input), IndexOptions::default()).expect("valid source"))
            .collect();
        black_box((indexes, source))
    }

    pub(super) fn check_build((indexes, source): (Vec<CsvIndex>, Source)) {
        assert_ne!(indexes.len(), 0);
        for index in indexes {
            assert_eq!(index.len(), source.rows);
            assert_eq!(
                index.record_line(source.rows - 1),
                Some((source.rows * (1 + usize::from(source.multiline)) - usize::from(source.multiline)) as u64)
            );
        }
    }

    pub(super) fn bound(state: State) -> (u64, State) {
        let mut checksum = 0;
        {
            let bound = state.index.bind(&state.source.input).expect("matching source");
            for i in 0..SEEKS {
                let mut parser = bound.parser_at(target(i, state.source.rows)).expect("valid target");
                let mut line = parser.next_line().expect("valid CSV").expect("target row");
                checksum += sum(&line.record().expect("valid fields"));
            }
        }
        black_box((checksum, state))
    }

    pub(super) fn reader_bound(mut state: State) -> (u64, State) {
        let mut checksum = 0;
        {
            let mut bound = state.reader.bind_reader(Cursor::new(&state.source.input)).expect("matching source");
            for i in 0..SEEKS {
                let parser = bound.parser_at(target(i, state.source.rows)).expect("valid target");
                let mut line = parser.next_line().expect("valid CSV").expect("target row");
                checksum += sum(&line.record().expect("valid fields"));
            }
        }
        black_box((checksum, state))
    }

    pub(super) fn reader(mut state: State) -> (u64, State) {
        let mut checksum = 0;
        for i in 0..SEEKS {
            let mut parser = state
                .reader
                .parser_at_reader(Cursor::new(&state.source.input), target(i, state.source.rows))
                .expect("valid target");
            let mut line = parser.next_line().expect("valid CSV").expect("target row");
            checksum += sum(&line.record().expect("valid fields"));
        }
        black_box((checksum, state))
    }

    pub(super) fn check_seek((checksum, state): (u64, State)) {
        assert_eq!(checksum, expected(&state.source));
    }
}

macro_rules! index_scaling_case {
    ($identity:ident, $name:literal, $function:ident, $setup:ident, $teardown:ident, $state:ty, $output:ty, $body:expr) => {
        #[apply(benchmark_per_iteration!)]
        #[metabench::benchmark($identity, INDEX_SCALING, $name)]
        #[bench::blocks4096_plain(args = (index_scaling::SMALL, false), setup = self::index_scaling::$setup, teardown = self::index_scaling::$teardown)]
        #[bench::blocks4096_multiline(args = (index_scaling::SMALL, true), setup = self::index_scaling::$setup, teardown = self::index_scaling::$teardown)]
        #[bench::blocks16384_plain(args = (index_scaling::LARGE, false), setup = self::index_scaling::$setup, teardown = self::index_scaling::$teardown)]
        #[bench::blocks16384_multiline(args = (index_scaling::LARGE, true), setup = self::index_scaling::$setup, teardown = self::index_scaling::$teardown)]
        fn $function(state: $state) -> $output {
            ($body)(state)
        }
    };
}

const INDEX_SCALING: &str = index_scaling::GROUP;

index_scaling_case!(
    SCALING_BUILD,
    "build",
    scaling_build,
    source,
    check_build,
    index_scaling::Source,
    (Vec<CsvIndex>, index_scaling::Source),
    |source| index_scaling::build(source, index_scaling::ONE_BUILD)
);
index_scaling_case!(
    SCALING_REBUILD,
    "rebuild_x4",
    scaling_rebuild,
    source,
    check_build,
    index_scaling::Source,
    (Vec<CsvIndex>, index_scaling::Source),
    |source| index_scaling::build(source, index_scaling::FOUR_BUILDS)
);
index_scaling_case!(
    SCALING_BOUND,
    "bound_seek_x64",
    scaling_bound,
    state,
    check_seek,
    index_scaling::State,
    (u64, index_scaling::State),
    index_scaling::bound
);
index_scaling_case!(
    SCALING_READER_BOUND,
    "reader_bound_seek_x64",
    scaling_reader_bound,
    state,
    check_seek,
    index_scaling::State,
    (u64, index_scaling::State),
    index_scaling::reader_bound
);
index_scaling_case!(
    SCALING_READER,
    "reader_seek_x64",
    scaling_reader,
    state,
    check_seek,
    index_scaling::State,
    (u64, index_scaling::State),
    index_scaling::reader
);
