// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Included by index.rs so the shared suite registers both measuring engines.
mod index_scaling {
    use std::hint::black_box;
    use std::io::Cursor;

    use coseva::index::{CsvIndex, CsvIndexReader, IndexOptions};

    pub(super) const GROUP: &str = "index_scaling";
    pub(super) const SMALL: usize = 262_144;
    pub(super) const LARGE: usize = 1_048_576;
    const SEEKS: usize = 64;

    pub(super) struct Source {
        input: Vec<u8>,
        rows: usize,
        multiline: bool,
    }

    pub(super) fn source(rows: usize, multiline: bool) -> Source {
        let mut input = Vec::with_capacity(rows * 48);
        for id in 0..rows {
            let row = if multiline {
                format!("{id},\"line one\nline \"\"two\"\"\",17\n")
            } else {
                format!("{id},line one line two,17\n")
            };
            input.extend_from_slice(row.as_bytes());
        }
        Source {
            input,
            rows,
            multiline,
        }
    }

    pub(super) struct State {
        source: Source,
        index: CsvIndex,
        reader: CsvIndexReader<Cursor<Vec<u8>>>,
    }

    pub(super) fn state(rows: usize, multiline: bool) -> State {
        let source = source(rows, multiline);
        let index = CsvIndex::build(&source.input, IndexOptions::default()).expect("valid source");
        assert_eq!(index.len(), rows);
        let mut wire = Cursor::new(Vec::new());
        index.save_to(&mut wire).expect("save index");
        wire.set_position(0);
        let reader = CsvIndexReader::new(wire).expect("load index");
        State {
            source,
            index,
            reader,
        }
    }

    fn target(i: usize, rows: usize) -> usize {
        // Alternate same-block locality with directory-spanning seeks.
        if i.is_multiple_of(2) {
            rows / 2 + i % 32
        } else {
            (i * 104_729) % rows
        }
    }

    fn expected(source: &Source) -> u64 {
        (0..SEEKS)
            .map(|i| target(i, source.rows) as u64)
            .sum::<u64>()
            + SEEKS as u64 * if source.multiline { 19 } else { 17 }
    }

    fn sum(record: &coseva::Record<'_>) -> u64 {
        record
            .parse::<u64>(0)
            .expect("integer id")
            .expect("id field")
            + record.get(1).expect("payload field").len() as u64
    }

    pub(super) fn build(source: Source, repeats: usize) -> (Vec<CsvIndex>, Source) {
        let indexes = (0..repeats)
            .map(|_| {
                CsvIndex::build(black_box(&source.input), IndexOptions::default())
                    .expect("valid source")
            })
            .collect();
        black_box((indexes, source))
    }

    pub(super) fn check_build((indexes, source): (Vec<CsvIndex>, Source)) {
        assert_ne!(indexes.len(), 0);
        for index in indexes {
            assert_eq!(index.len(), source.rows);
            assert_eq!(
                index.record_line(source.rows - 1),
                Some(
                    (source.rows * (1 + usize::from(source.multiline))
                        - usize::from(source.multiline)) as u64
                )
            );
        }
    }

    pub(super) fn bound(state: State) -> (u64, State) {
        let mut checksum = 0;
        {
            let bound = state
                .index
                .bind(&state.source.input)
                .expect("matching source");
            for i in 0..SEEKS {
                let mut parser = bound
                    .parser_at(target(i, state.source.rows))
                    .expect("valid target");
                let mut line = parser.next_line().expect("valid CSV").expect("target row");
                checksum += sum(&line.record().expect("valid fields"));
            }
        }
        black_box((checksum, state))
    }

    pub(super) fn reader_bound(mut state: State) -> (u64, State) {
        let mut checksum = 0;
        {
            let mut bound = state
                .reader
                .bind_reader(Cursor::new(&state.source.input))
                .expect("matching source");
            for i in 0..SEEKS {
                let parser = bound
                    .parser_at(target(i, state.source.rows))
                    .expect("valid target");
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
                .parser_at_reader(
                    Cursor::new(&state.source.input),
                    target(i, state.source.rows),
                )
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
    |source| index_scaling::build(source, 1)
);
index_scaling_case!(
    SCALING_REBUILD,
    "rebuild_x4",
    scaling_rebuild,
    source,
    check_build,
    index_scaling::Source,
    (Vec<CsvIndex>, index_scaling::Source),
    |source| index_scaling::build(source, 4)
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
