# What coseva costs

Generated directly from the benchmark suite by `scripts/perf_report.rs`.
Do not edit by hand.

## Read instruction counts

Callgrind instruction counts: instructions retired reading a whole document,
divided by the number of records in it. They are reproducible to the
instruction, which is what makes a 2% difference meaningful rather than noise.

They are not times. Instruction counts do not model cache misses, branch
misprediction or memory bandwidth, and a document large enough to fall out of L2
is not modelled well by any of them. Read them as a strong signal about how much
work is done and a weak one about how long it takes.

Both crates get an 8 KiB buffer and are asked to resolve headers, so no
comparison here is secretly a comparison of buffer sizes or header settings.
Each benchmark family asserts a lightweight generator-derived expectation in
untimed teardown: the original record loops assert aggregate decoded field byte
length, the single-column typed loops assert the aggregate parsed `value` sum,
and the multifield loops assert record count plus a content-sensitive checksum.
The first two aggregate checks catch missing columns and length- or
sum-changing unescape failures, though they can miss same-length textual
substitutions or offsetting numeric errors; `tests/benchmark_parity.rs` runs
those parity checks and record-count assertions without Valgrind.

**Current rerun command and recorded provenance**

- Rerun current suite: `CARGO_TARGET_DIR="$PWD/target" cargo bench -p coseva --features std,benchmarking --bench coseva_dispatch -- --gungraun --no-baseline --output "$PWD/target/perf-report/reports/coseva_dispatch" && CARGO_TARGET_DIR="$PWD/target" cargo bench -p coseva --features std,derive,serde --bench coseva_matrix -- --gungraun --no-baseline --output "$PWD/target/perf-report/reports/coseva_matrix" && CARGO_TARGET_DIR="$PWD/target" cargo bench -p coseva --features std,derive,serde --bench coseva_matrix_byte_record -- --gungraun --no-baseline --output "$PWD/target/perf-report/reports/coseva_matrix_byte_record" && CARGO_TARGET_DIR="$PWD/target" cargo bench -p coseva --features std,derive,serde --bench coseva_matrix_byte_record_io -- --gungraun --no-baseline --output "$PWD/target/perf-report/reports/coseva_matrix_byte_record_io"`
- Recorded host: `mataille-devbox-1`: AMD EPYC 7763 64-Core Processor, 16 logical CPUs, 16 available parallelism, Linux 6.18.64.2-microsoft-standard-WSL2, x86_64, dispatched kernels: avx2+bmi2 (as the Callgrind profiler emulated them, not as this host reports them)
- Recorded Rust toolchain: `1.97.1` (`8bab26f4f68e0e26f0bb7960be334d5b520ea452`); `cargo 1.97.1 (c980f4866 2026-06-30)`
- Recorded source: revision `e651d2a9ef7dc19b2985ac2d799ab83a1976b1a1` plus uncommitted changes (uncommitted changes were not captured in this revision hash)

## The documents

Generated from a fixed seed by `benches/documents.rs`, not scraped from
anywhere, and none of them is a real file. The shapes are drawn from what CSV
producers actually emit; read a row as "a file like this", not as a measurement
of any particular document.

| Document | Bytes | Records | Bytes/record | What it stresses |
|---|---:|---:|---:|---|
| `metrics` | 253,954 | 8,077 | 31 | 5 narrow numeric columns; per-record overhead |
| `wide` | 254,136 | 505 | 503 | 128 columns; per-column cost |
| `quoted` | 254,019 | 4,049 | 62 | embedded delimiters and newlines; the quoted path |
| `prose` | 254,075 | 662 | 383 | a long free-text column; large-field copying |
| `spreadsheet` | 253,953 | 6,196 | 40 | CRLF, a UTF-8 BOM, quoted text; what a spreadsheet emits |

## The matrix

Instructions per record; lower is better. Each document is a different file
shape, so compare down a column and not across a row. A `wide` record has 128
columns and a `metrics` record has five, and no ratio between those two means
anything.

### `Record`: borrowed fields backed by the active input or reusable parser scratch, with no per-record allocation

| Front end | Benchmark | `metrics` | `wide` | `quoted` | `prose` | `spreadsheet` |
|---|---|---:|---:|---:|---:|---:|
| `SliceReader` | `coseva_matrix` | 270 | 2563 | 644 | 722 | 554 |
| `IoReader` | `coseva_matrix` | 340 | 2940 | 713 | 883 | 620 |
| `ByteReader` | `coseva_matrix` | 397 | 3112 | 770 | 946 | 677 |
| `csv` | — | no counterpart | no counterpart | no counterpart | no counterpart | no counterpart |

`csv` cannot express this shape at all, so there is no comparison to draw. The
row is published because the capability is itself a result, not because it won
anything.

### `TextRecord`: an owned record of validated `String` fields

| Front end | Benchmark | `metrics` | `wide` | `quoted` | `prose` | `spreadsheet` |
|---|---|---:|---:|---:|---:|---:|
| `SliceReader` | `coseva_matrix` | 411 | 2705 | 721 | 856 | 597 |
| `IoReader` | `coseva_matrix` | 506 | 3268 | 847 | 1192 | 715 |
| `ByteReader` | `coseva_matrix` | 484 | 3437 | 835 | 1167 | 693 |
| `csv` (`StringRecord`) | `coseva_matrix` | 887 | 13246 | 1229 | 4550 | 1060 |
| **best same-binary coseva vs `csv`, instructions** | `coseva_matrix` | **54% fewer** | **80% fewer** | **41% fewer** | **81% fewer** | **44% fewer** |

### `ByteRecord`: an owned record of raw byte fields

| Front end | Benchmark | `metrics` | `wide` | `quoted` | `prose` | `spreadsheet` |
|---|---|---:|---:|---:|---:|---:|
| `SliceReader` | `coseva_matrix_byte_record` | 374 | 3594 | 701 | 814 | 585 |
| `IoReader` | `coseva_matrix_byte_record_io` | 410 | 4070 | 773 | 1088 | 648 |
| `ByteReader` | `coseva_matrix_byte_record` | 445 | 4283 | 819 | 1116 | 685 |
| `csv` (`ByteRecord`) | `coseva_matrix_byte_record_io` | 777 | 12834 | 1100 | 4249 | 945 |
| **best same-binary coseva vs `csv`, instructions** | `coseva_matrix_byte_record_io` | **47% fewer** | **68% fewer** | **30% fewer** | **74% fewer** | **31% fewer** |

Rows measured outside `coseva_matrix_byte_record_io` are standalone observations and do not enter
the same-binary ratio against `csv`.

### decoded struct: a typed struct via `#[derive(CsvDecode)]`

| Front end | Benchmark | `metrics` | `wide` | `quoted` | `prose` | `spreadsheet` |
|---|---|---:|---:|---:|---:|---:|
| `SliceReader` | `coseva_matrix` | 411 | 1465 | 790 | 880 | 688 |
| `IoReader` | `coseva_matrix` | 466 | 1830 | 854 | 1035 | 751 |
| `ByteReader` | `coseva_matrix` | 527 | 2004 | 910 | 1098 | 806 |
| `csv` | — | no counterpart | no counterpart | no counterpart | no counterpart | no counterpart |

`csv` cannot express this shape at all, so there is no comparison to draw. The
row is published because the capability is itself a result, not because it won
anything.

### deserialized struct: a typed struct via Serde

| Front end | Benchmark | `metrics` | `wide` | `quoted` | `prose` | `spreadsheet` |
|---|---|---:|---:|---:|---:|---:|
| `SliceReader` | `coseva_matrix` | 482 | 3376 | 838 | 912 | 753 |
| `IoReader` | `coseva_matrix` | 543 | 3756 | 904 | 1068 | 818 |
| `ByteReader` | `coseva_matrix` | 604 | 3929 | 960 | 1131 | 873 |
| `csv` (Serde) | `coseva_matrix` | 1273 | 18919 | 1566 | 4846 | 1440 |
| **best same-binary coseva vs `csv`, instructions** | `coseva_matrix` | **62% fewer** | **82% fewer** | **46% fewer** | **81% fewer** | **48% fewer** |

## Paths the `csv` crate cannot express

Two of the five shapes have no counterpart in `csv`: it has no borrowed record
form, and no typed decoding of its own beyond Serde. Those are reasons to reach
for this crate that a head-to-head instruction count cannot show, so what they
cost relative to the shapes that *do* have a counterpart is worth stating
directly.

Instructions per record on `SliceReader`, all five shapes side by side (rows
from different benchmark binaries are standalone observations, not direct
ratios):

| Shape | Benchmark | `metrics` | `wide` | `quoted` | `prose` | `spreadsheet` |
|---|---|---:|---:|---:|---:|---:|
| `Record` (coseva only) | `coseva_matrix` | 270 | 2563 | 644 | 722 | 554 |
| `TextRecord` | `coseva_matrix` | 411 | 2705 | 721 | 856 | 597 |
| `ByteRecord` | `coseva_matrix_byte_record` | 374 | 3594 | 701 | 814 | 585 |
| decoded struct (coseva only) | `coseva_matrix` | 411 | 1465 | 790 | 880 | 688 |
| deserialized struct | `coseva_matrix` | 482 | 3376 | 838 | 912 | 753 |

## Where the differences come from

The spread across documents is wide enough to be worth accounting for. Each
mechanism below was read off a Callgrind profile; every ratio compares rows
measured in the same benchmark binary from the tables above.

**Long fields are where the gap is largest.** On `prose`, whose free-text column
runs to a few hundred bytes, `csv` spends almost all of its instructions inside
`csv_core`'s reader, which advances one byte at a time through a state machine.
Reading a `ByteRecord` there costs `csv` 11.1 instructions per input byte, against
2.8 for the matched same-binary coseva front end (`IoReader`). This crate
locates the closing quote with a vector search and copies the field with one
`memcpy`. The longer the fields, the further those two diverge; a document of
short fields would not show it.

**The gap is narrowest on `quoted`.** There the matched same-binary coseva front end
reads a `ByteRecord` in 30% fewer instructions than `csv`, and a
`TextRecord` in 41% fewer. On `prose` the same figures are 74% and 81%.

**The typed rows diverge for a different reason.** `csv` has no typed decoding of
its own, so its Serde path assembles a record first and deserializes out of it;
this crate decodes from the parsed field spans without materialising the record
in between. That is a structural difference rather than a faster loop. The
deserialized rows save more against `csv` than either record row does on 4 of
the 5 documents: `metrics`, `wide`, `quoted`, `spreadsheet`.

**Borrowing is worth more the wider the record.** `Record` hands back borrowed
fields backed by the active input buffer or reusable parser scratch (for
unescaped quoted fields and records spanning refills), whereas `TextRecord`
validates UTF-8 and copies every field into owned `String` storage. Within
`coseva_matrix` on `SliceReader`, a `wide` `Record` costs 2563
instructions against 2705 for a `TextRecord`; on `metrics` the figures
are 270 and 411. (`ByteRecord` slice counts are
measured in a separate benchmark binary and are reported as standalone
observations rather than directly ratioed against `Record`.) Each `Record` stays
valid while its `Line` is alive across `SliceReader`, `IoReader` (backed by its
refill window), and `ByteReader`.

`IoReader` and `ByteReader` run the same parse; they differ in how input
reaches it. The copy into the `IoReader` read buffer costs about 0.1
instructions per byte, and the rest of the difference is per-record
bookkeeping in `next_line`. On `metrics`, the `IoReader` record case
costs 2,742,964 instructions against 3,210,523 for `ByteReader`, about 58 fewer per
record. On `prose` and `wide`, `IoReader` is the cheaper reader, because
`ByteReader` pays to carry records across its 8 KiB chunks.

## Write instruction counts

Marginal Callgrind instructions per record, computed as
`(rows_1000 - rows_100) / 900`; lower is better. The sinks are in memory, so
this isolates CSV emission rather than filesystem throughput.

**Current rerun command and recorded provenance**

- Rerun current suite: `CARGO_TARGET_DIR="$PWD/target" cargo bench -p coseva --features std,derive,serde --bench coseva_encode -- --gungraun --no-baseline --output "$PWD/target/perf-report/reports/coseva_encode"`
- Recorded host: `mataille-devbox-1`: AMD EPYC 7763 64-Core Processor, 16 logical CPUs, 16 available parallelism, Linux 6.18.64.2-microsoft-standard-WSL2, x86_64, dispatched kernels: avx2+bmi2 (as the Callgrind profiler emulated them, not as this host reports them)
- Recorded Rust toolchain: `1.97.1` (`8bab26f4f68e0e26f0bb7960be334d5b520ea452`); `cargo 1.97.1 (c980f4866 2026-06-30)`
- Recorded source: revision `e651d2a9ef7dc19b2985ac2d799ab83a1976b1a1` plus uncommitted changes (uncommitted changes were not captured in this revision hash)

| Path | Instructions/record |
|---|---:|
| `BytesWriter`, borrowed slices | 568 |
| `RecordWriter`, borrowed slices | 565 |
| `IoWriter`, borrowed slices | 567 |
| `csv::Writer`, borrowed slices | 1191 |
| `CsvEncode` struct | 1322 |
| coseva Serde struct | 1400 |
| `CsvEncode` struct, `Dynamic` dialect | 1324 |
| coseva Serde struct, `Dynamic` dialect | 1409 |
| `csv` Serde struct | 2112 |

For pre-split borrowed fields, `BytesWriter` against `csv::Writer` on this corpus
runs **52% fewer** instructions. Typed rows include field formatting and dispatch as well
as CSV framing.

The `Dynamic` rows write the same structs through `BytesWriter<Dynamic>` built
from `FormatOptions::CSV`, so the dialect is a runtime value instead of a type.
Against the static rows, the `CsvEncode` struct costs 0.2% more per record and the Serde
struct 0.6% more.

## Index build, persistence, and seek

Callgrind instructions. Build and persistence rows use the same marginal
calculation as writing, over an index of the same corpus held in memory;
seek rows are the fixed cost of resolving and reading one record.

**Current rerun command and recorded provenance**

- Rerun current suite: `CARGO_TARGET_DIR="$PWD/target" cargo bench -p coseva --features std,index,derive --bench coseva_index -- --gungraun --no-baseline --output "$PWD/target/perf-report/reports/coseva_index"`
- Recorded host: `mataille-devbox-1`: AMD EPYC 7763 64-Core Processor, 16 logical CPUs, 16 available parallelism, Linux 6.18.64.2-microsoft-standard-WSL2, x86_64, dispatched kernels: avx2+bmi2 (as the Callgrind profiler emulated them, not as this host reports them)
- Recorded Rust toolchain: `1.97.1` (`8bab26f4f68e0e26f0bb7960be334d5b520ea452`); `cargo 1.97.1 (c980f4866 2026-06-30)`
- Recorded source: revision `e651d2a9ef7dc19b2985ac2d799ab83a1976b1a1` plus uncommitted changes (uncommitted changes were not captured in this revision hash)

| Path | Instructions/record |
|---|---:|
| in-memory `CsvIndex::build` | 65 |
| streaming `coseva::index::create` | 134 |
| encode and index with `coseva::index::generate` | 1506 |
| persist with `CsvIndex::save_to` into a `Vec` | 4 |
| load with `CsvIndex::load_from` over a `Cursor` | 7 |

| Seek path | First | Middle | Last |
|---|---:|---:|---:|
| validated in-memory index | 13,859 | 13,893 | 13,948 |
| streamed index reader | 8,012 | 8,100 | 7,619 |

| Source rows | Plain seek | Bound seek |
|---:|---:|---:|
| 1 | 1,284 | 1,167 |
| 10 | 1,485 | 1,201 |
| 100 | 2,638 | 1,201 |
| 1000 | 13,936 | 1,210 |

Binding pays source validation once: plain seek grows with source size, while a
bound seek stays approximately constant.

## Heap allocations

**Current rerun command and recorded provenance**

- Rerun current suite: `CARGO_TARGET_DIR="$PWD/target" cargo bench -p coseva --features std,derive,serde --bench coseva_matrix -- --allocations --no-baseline --output "$PWD/target/perf-report/reports/allocations_coseva_matrix" && CARGO_TARGET_DIR="$PWD/target" cargo bench -p coseva --features std,derive,serde --bench coseva_matrix_byte_record -- --allocations --no-baseline --output "$PWD/target/perf-report/reports/allocations_coseva_matrix_byte_record" && CARGO_TARGET_DIR="$PWD/target" cargo bench -p coseva --features std,derive,serde --bench coseva_matrix_byte_record_io -- --allocations --no-baseline --output "$PWD/target/perf-report/reports/allocations_coseva_matrix_byte_record_io" && CARGO_TARGET_DIR="$PWD/target" cargo bench -p coseva --features std,derive,serde,multibyte --bench coseva_encode -- --allocations --no-baseline --output "$PWD/target/perf-report/reports/allocations_coseva_encode" && CARGO_TARGET_DIR="$PWD/target" cargo bench -p coseva --features std,index,derive,multibyte --bench coseva_index -- --allocations --no-baseline --output "$PWD/target/perf-report/reports/allocations_coseva_index" && CARGO_TARGET_DIR="$PWD/target" cargo bench -p coseva --features std,benchmarking,index,parallel --bench coseva_parallel_phases -- --allocations --no-baseline --output "$PWD/target/perf-report/reports/allocations_coseva_parallel_phases"`
- Recorded host: `mataille-devbox-1`: AMD EPYC 7763 64-Core Processor, 16 logical CPUs, 16 available parallelism, Linux 6.18.64.2-microsoft-standard-WSL2, x86_64
- Recorded Rust toolchain: `1.97.1` (`8bab26f4f68e0e26f0bb7960be334d5b520ea452`); `cargo 1.97.1 (c980f4866 2026-06-30)`
- Recorded source: revision `e651d2a9ef7dc19b2985ac2d799ab83a1976b1a1` plus uncommitted changes (uncommitted changes were not captured in this revision hash)

Counts cover one complete benchmark invocation, not one record. Setup and teardown run outside the measured region. Reallocations count as allocations. Write cases emit 1,000 records. Parallel rows measure serial phases, because worker allocation counts vary with scheduling. Each input and operation appears in the case name.

### Reading

| Case | Allocations | Allocated bytes |
|---|---:|---:|
| `matrix/decoded_io/metrics` | 8 | 1860 |
| `matrix/decoded_io/prose` | 6 | 1627 |
| `matrix/decoded_io/quoted` | 8 | 1751 |
| `matrix/decoded_io/spreadsheet` | 6 | 1651 |
| `matrix/decoded_io/wide` | 12 | 7847 |
| `matrix/decoded_push/metrics` | 12 | 2984 |
| `matrix/decoded_push/prose` | 10 | 3618 |
| `matrix/decoded_push/quoted` | 12 | 3215 |
| `matrix/decoded_push/spreadsheet` | 11 | 2987 |
| `matrix/decoded_push/wide` | 17 | 12528 |
| `matrix/decoded_slice/metrics` | 6 | 1696 |
| `matrix/decoded_slice/prose` | 6 | 1680 |
| `matrix/decoded_slice/quoted` | 7 | 1274 |
| `matrix/decoded_slice/spreadsheet` | 5 | 1160 |
| `matrix/decoded_slice/wide` | 6 | 4334 |
| `matrix/deserialized_csv/metrics` | 18 | 848 |
| `matrix/deserialized_csv/prose` | 21 | 2640 |
| `matrix/deserialized_csv/quoted` | 18 | 848 |
| `matrix/deserialized_csv/spreadsheet` | 19 | 912 |
| `matrix/deserialized_csv/wide` | 34 | 9488 |
| `matrix/deserialized_io/metrics` | 9 | 2043 |
| `matrix/deserialized_io/prose` | 7 | 1803 |
| `matrix/deserialized_io/quoted` | 9 | 1928 |
| `matrix/deserialized_io/spreadsheet` | 7 | 1832 |
| `matrix/deserialized_io/wide` | 13 | 9374 |
| `matrix/deserialized_push/metrics` | 13 | 3167 |
| `matrix/deserialized_push/prose` | 11 | 3794 |
| `matrix/deserialized_push/quoted` | 13 | 3392 |
| `matrix/deserialized_push/spreadsheet` | 12 | 3168 |
| `matrix/deserialized_push/wide` | 18 | 14055 |
| `matrix/deserialized_slice/metrics` | 7 | 1879 |
| `matrix/deserialized_slice/prose` | 7 | 1856 |
| `matrix/deserialized_slice/quoted` | 8 | 1451 |
| `matrix/deserialized_slice/spreadsheet` | 6 | 1341 |
| `matrix/deserialized_slice/wide` | 7 | 5861 |
| `matrix/multifield_decoded_owned/narrow_100` | 373 | 4487 |
| `matrix/multifield_decoded_owned/narrow_1000` | 3673 | 28787 |
| `matrix/multifield_decoded_owned/wide_100` | 376 | 14311 |
| `matrix/multifield_decoded_owned/wide_1000` | 3676 | 38611 |
| `matrix/multifield_decoded_records/narrow_100` | 373 | 4487 |
| `matrix/multifield_decoded_records/narrow_1000` | 3673 | 28787 |
| `matrix/multifield_decoded_records/wide_100` | 376 | 14311 |
| `matrix/multifield_decoded_records/wide_1000` | 3676 | 38611 |
| `matrix/multifield_decoded_ref/narrow_100` | 6 | 1774 |
| `matrix/multifield_decoded_ref/narrow_1000` | 6 | 1774 |
| `matrix/multifield_decoded_ref/wide_100` | 9 | 11598 |
| `matrix/multifield_decoded_ref/wide_1000` | 9 | 11598 |
| `matrix/multifield_deserialized_records/narrow_100` | 275 | 4017 |
| `matrix/multifield_deserialized_records/narrow_1000` | 2675 | 22617 |
| `matrix/multifield_deserialized_records/wide_100` | 276 | 11705 |
| `matrix/multifield_deserialized_records/wide_1000` | 2676 | 30305 |
| `matrix/multifield_maps/narrow_100` | 1675 | 64887 |
| `matrix/multifield_maps/narrow_1000` | 16675 | 631287 |
| `matrix/multifield_maps/wide_100` | 28077 | 1685047 |
| `matrix/multifield_maps/wide_1000` | 280677 | 16854847 |
| `matrix/multifield_serde_owned/narrow_100` | 275 | 4017 |
| `matrix/multifield_serde_owned/narrow_1000` | 2675 | 22617 |
| `matrix/multifield_serde_owned/wide_100` | 276 | 11705 |
| `matrix/multifield_serde_owned/wide_1000` | 2676 | 30305 |
| `matrix/multifield_serde_ref/narrow_100` | 8 | 1938 |
| `matrix/multifield_serde_ref/narrow_1000` | 8 | 1938 |
| `matrix/multifield_serde_ref/wide_100` | 9 | 9626 |
| `matrix/multifield_serde_ref/wide_1000` | 9 | 9626 |
| `matrix/record_io/metrics` | 6 | 1828 |
| `matrix/record_io/prose` | 4 | 1595 |
| `matrix/record_io/quoted` | 6 | 1719 |
| `matrix/record_io/spreadsheet` | 4 | 1619 |
| `matrix/record_io/wide` | 10 | 7815 |
| `matrix/record_push/metrics` | 10 | 2952 |
| `matrix/record_push/prose` | 8 | 3586 |
| `matrix/record_push/quoted` | 10 | 3183 |
| `matrix/record_push/spreadsheet` | 9 | 2955 |
| `matrix/record_push/wide` | 15 | 12496 |
| `matrix/record_slice/metrics` | 4 | 1664 |
| `matrix/record_slice/prose` | 4 | 1648 |
| `matrix/record_slice/quoted` | 5 | 1242 |
| `matrix/record_slice/spreadsheet` | 3 | 1128 |
| `matrix/record_slice/wide` | 4 | 4302 |
| `matrix/text_record_csv/metrics` | 12 | 608 |
| `matrix/text_record_csv/prose` | 16 | 2464 |
| `matrix/text_record_csv/quoted` | 13 | 672 |
| `matrix/text_record_csv/spreadsheet` | 13 | 672 |
| `matrix/text_record_csv/wide` | 20 | 6368 |
| `matrix/text_record_io/metrics` | 6 | 749 |
| `matrix/text_record_io/prose` | 8 | 2128 |
| `matrix/text_record_io/quoted` | 6 | 940 |
| `matrix/text_record_io/spreadsheet` | 5 | 731 |
| `matrix/text_record_io/wide` | 13 | 8751 |
| `matrix/text_record_push/metrics` | 10 | 1873 |
| `matrix/text_record_push/prose` | 12 | 4119 |
| `matrix/text_record_push/quoted` | 10 | 2404 |
| `matrix/text_record_push/spreadsheet` | 10 | 2067 |
| `matrix/text_record_push/wide` | 17 | 11384 |
| `matrix/text_record_slice/metrics` | 5 | 257 |
| `matrix/text_record_slice/prose` | 7 | 1661 |
| `matrix/text_record_slice/quoted` | 5 | 463 |
| `matrix/text_record_slice/spreadsheet` | 4 | 240 |
| `matrix/text_record_slice/wide` | 10 | 4526 |
| `matrix_byte_record/byte_record_push/metrics` | 10 | 1873 |
| `matrix_byte_record/byte_record_push/prose` | 12 | 4119 |
| `matrix_byte_record/byte_record_push/quoted` | 10 | 2404 |
| `matrix_byte_record/byte_record_push/spreadsheet` | 10 | 2067 |
| `matrix_byte_record/byte_record_push/utf8` | 10 | 1843 |
| `matrix_byte_record/byte_record_push/wide` | 17 | 11384 |
| `matrix_byte_record/byte_record_slice/metrics` | 5 | 257 |
| `matrix_byte_record/byte_record_slice/prose` | 7 | 1661 |
| `matrix_byte_record/byte_record_slice/quoted` | 5 | 463 |
| `matrix_byte_record/byte_record_slice/spreadsheet` | 4 | 240 |
| `matrix_byte_record/byte_record_slice/utf8` | 5 | 245 |
| `matrix_byte_record/byte_record_slice/wide` | 10 | 4526 |
| `matrix_byte_record_io/byte_record_csv/metrics` | 12 | 608 |
| `matrix_byte_record_io/byte_record_csv/prose` | 16 | 2464 |
| `matrix_byte_record_io/byte_record_csv/quoted` | 13 | 672 |
| `matrix_byte_record_io/byte_record_csv/spreadsheet` | 13 | 672 |
| `matrix_byte_record_io/byte_record_csv/wide` | 20 | 6368 |
| `matrix_byte_record_io/byte_record_io/metrics` | 6 | 749 |
| `matrix_byte_record_io/byte_record_io/prose` | 8 | 2128 |
| `matrix_byte_record_io/byte_record_io/quoted` | 6 | 940 |
| `matrix_byte_record_io/byte_record_io/spreadsheet` | 5 | 731 |
| `matrix_byte_record_io/byte_record_io/wide` | 13 | 8751 |

### Writing

| Case | Allocations | Allocated bytes |
|---|---:|---:|
| `activated/activated_native/rows_1000` | 14 | 85752 |
| `activated/activated_raw/rows_1000` | 12 | 85760 |
| `activated/activated_serde/rows_1000` | 14 | 85752 |
| `activated/escape_backslash/rows_1000` | 12 | 86726 |
| `activated/escape_double_quote/rows_1000` | 13 | 79722 |
| `activated/escape_mysql/rows_1000` | 13 | 89744 |
| `activated/escape_unquoted/rows_1000` | 13 | 83729 |
| `activated/policy_multibyte/io` | 13 | 66695 |
| `activated/policy_multibyte/push` | 13 | 66695 |
| `activated/policy_multibyte/vec` | 14 | 89695 |
| `activated/policy_nulls/io_mysql` | 12 | 66720 |
| `activated/policy_nulls/io_postgres` | 12 | 66720 |
| `activated/policy_nulls/push_mysql` | 12 | 66720 |
| `activated/policy_nulls/push_postgres` | 12 | 66720 |
| `activated/policy_nulls/vec_mysql` | 13 | 81720 |
| `activated/policy_nulls/vec_postgres` | 13 | 79720 |
| `activated/quoting_always/rows_1000` | 13 | 79720 |
| `activated/quoting_long/rows_1000` | 35 | 2094398 |
| `activated/quoting_necessary/rows_1000` | 12 | 104760 |
| `activated/quoting_never/rows_1000` | 13 | 75720 |
| `activated/quoting_non_numeric/rows_1000` | 13 | 77720 |
| `activated/quoting_raw/rows_1000` | 12 | 74704 |
| `encode/csv_serialize/rows_1000` | 0 | 0 |
| `encode/csv_writer/rows_1000` | 0 | 0 |
| `encode/encode_segments/rows_1000` | 11 | 16376 |
| `encode/encode_to_vec/rows_1000` | 14 | 163828 |
| `encode/io/rows_1000` | 11 | 66776 |
| `encode/push/rows_1000` | 11 | 66747 |
| `encode/push_record/rows_1000` | 11 | 66776 |
| `encode/serialize_to_vec/rows_1000` | 14 | 163828 |
| `encode/vec/rows_1000` | 12 | 117747 |
| `encode/vec_encode/rows_1000` | 15 | 117844 |
| `encode/vec_encode_dynamic/rows_1000` | 15 | 117844 |
| `encode/vec_serialize/rows_1000` | 15 | 117844 |
| `encode/vec_serialize_dynamic/rows_1000` | 15 | 117844 |
| `encode/vec_slices/rows_1000` | 12 | 117747 |
| `encode/wide_text_writer/rows_1000` | 2 | 24576 |
| `staging/narrow_builder/rows_1000` | 14 | 87764 |
| `staging/narrow_direct/rows_1000` | 12 | 87717 |
| `staging/narrow_encode/rows_1000` | 14 | 87764 |
| `staging/narrow_serialize/rows_1000` | 14 | 87764 |
| `staging/wide_builder/rows_1000` | 19 | 248644 |
| `staging/wide_direct/rows_1000` | 15 | 248451 |
| `staging/wide_encode/rows_1000` | 19 | 248644 |
| `staging/wide_serialize/rows_1000` | 19 | 248644 |

### Indexing and parallel parsing

| Case | Allocations | Allocated bytes |
|---|---:|---:|
| `bound_seeking/bound_seek/rows_1` | 1 | 520 |
| `bound_seeking/bound_seek/rows_10` | 1 | 520 |
| `bound_seeking/bound_seek/rows_100` | 1 | 520 |
| `bound_seeking/bound_seek/rows_1000` | 1 | 520 |
| `bound_seeking/seek_by_size/rows_1` | 1 | 520 |
| `bound_seeking/seek_by_size/rows_10` | 1 | 520 |
| `bound_seeking/seek_by_size/rows_100` | 1 | 520 |
| `bound_seeking/seek_by_size/rows_1000` | 1 | 520 |
| `building/build/rows_1` | 2 | 160 |
| `building/build/rows_10` | 3 | 178 |
| `building/build/rows_100` | 5 | 766 |
| `building/build/rows_1000` | 9 | 6770 |
| `building/build_large/rows_1500000` | 2 | 3703140 |
| `building/build_parallel/mib_16` | 3 | 1459807 |
| `building/create/rows_1` | 1 | 160 |
| `building/create/rows_10` | 0 | 0 |
| `building/create/rows_100` | 0 | 0 |
| `building/create/rows_1000` | 0 | 0 |
| `building/create_spill/rows_524352` | 19 | 146936 |
| `building/generate/rows_1` | 5 | 308 |
| `building/generate/rows_10` | 7 | 1268 |
| `building/generate/rows_100` | 10 | 10228 |
| `building/generate/rows_1000` | 11 | 20468 |
| `generate_shapes/generate_long/rows_1` | 4 | 1197 |
| `generate_shapes/generate_long/rows_10` | 6 | 10641 |
| `generate_shapes/generate_long/rows_100` | 7 | 21617 |
| `generate_shapes/generate_long/rows_1000` | 7 | 21617 |
| `generate_shapes/generate_narrow/rows_1` | 2 | 168 |
| `generate_shapes/generate_narrow/rows_10` | 3 | 56 |
| `generate_shapes/generate_narrow/rows_100` | 7 | 1016 |
| `generate_shapes/generate_narrow/rows_1000` | 10 | 8184 |
| `generate_shapes/generate_quoted/rows_1` | 5 | 280 |
| `generate_shapes/generate_quoted/rows_10` | 9 | 3188 |
| `generate_shapes/generate_quoted/rows_100` | 12 | 26704 |
| `generate_shapes/generate_quoted/rows_1000` | 13 | 134888 |
| `generate_shapes/generate_raw/rows_1` | 5 | 308 |
| `generate_shapes/generate_raw/rows_10` | 7 | 1268 |
| `generate_shapes/generate_raw/rows_100` | 10 | 10228 |
| `generate_shapes/generate_raw/rows_1000` | 11 | 20468 |
| `generate_shapes/generate_wide/rows_1` | 8 | 1176 |
| `generate_shapes/generate_wide/rows_10` | 10 | 8184 |
| `generate_shapes/generate_wide/rows_100` | 12 | 32760 |
| `generate_shapes/generate_wide/rows_1000` | 12 | 32760 |
| `index_scaling/bound_seek_x64/blocks16384_multiline` | 192 | 101184 |
| `index_scaling/bound_seek_x64/blocks16384_plain` | 64 | 33280 |
| `index_scaling/bound_seek_x64/blocks4096_multiline` | 192 | 101184 |
| `index_scaling/bound_seek_x64/blocks4096_plain` | 64 | 33280 |
| `index_scaling/build/blocks16384_multiline` | 8 | 8799925 |
| `index_scaling/build/blocks16384_plain` | 3 | 2588808 |
| `index_scaling/build/blocks4096_multiline` | 8 | 2201269 |
| `index_scaling/build/blocks4096_plain` | 3 | 647304 |
| `index_scaling/reader_bound_seek_x64/blocks16384_multiline` | 4 | 5677 |
| `index_scaling/reader_bound_seek_x64/blocks16384_plain` | 2 | 4616 |
| `index_scaling/reader_bound_seek_x64/blocks4096_multiline` | 5 | 38445 |
| `index_scaling/reader_bound_seek_x64/blocks4096_plain` | 3 | 37384 |
| `index_scaling/reader_seek_x64/blocks16384_multiline` | 256 | 363328 |
| `index_scaling/reader_seek_x64/blocks16384_plain` | 128 | 295424 |
| `index_scaling/reader_seek_x64/blocks4096_multiline` | 257 | 396096 |
| `index_scaling/reader_seek_x64/blocks4096_plain` | 129 | 328192 |
| `index_scaling/rebuild_x4/blocks16384_multiline` | 29 | 35199700 |
| `index_scaling/rebuild_x4/blocks16384_plain` | 9 | 10355232 |
| `index_scaling/rebuild_x4/blocks4096_multiline` | 29 | 8805076 |
| `index_scaling/rebuild_x4/blocks4096_plain` | 9 | 2589216 |
| `parallel_phases/boundaries/plain` | 1 | 32768 |
| `parallel_phases/boundaries/quoted` | 1 | 32768 |
| `parallel_phases/index_hash/plain` | 0 | 0 |
| `parallel_phases/index_hash/quoted` | 0 | 0 |
| `parallel_phases/index_stitch/plain` | 4 | 1810092 |
| `parallel_phases/index_stitch/quoted` | 5 | 2932089 |
| `paths/build_path/rows_1000` | 19 | 9531 |
| `paths/create_path/rows_1000` | 13 | 1105 |
| `paths/load/rows_1000` | 2 | 2480 |
| `paths/reader_open/rows_1000` | 0 | 0 |
| `paths/save/rows_1000` | 5 | 348 |
| `persisting/load_from/rows_100` | 2 | 260 |
| `persisting/load_from/rows_1000` | 2 | 2480 |
| `persisting/save_to/rows_100` | 0 | 0 |
| `persisting/save_to/rows_1000` | 0 | 0 |
| `seeking/reader_seek/at_first` | 2 | 4616 |
| `seeking/reader_seek/at_last` | 2 | 4616 |
| `seeking/reader_seek/at_middle` | 2 | 4616 |
| `seeking/reader_seek_nearby/cached` | 2 | 4616 |
| `seeking/reader_seek_nearby/uncached` | 256 | 590848 |
| `seeking/seek/at_first` | 1 | 520 |
| `seeking/seek/at_last` | 1 | 520 |
| `seeking/seek/at_middle` | 1 | 520 |

## Large-input and parallel benchmarks

The `scaling` target reads and writes 64 KiB, 4 MiB, and 32 MiB documents.
These sizes do not exceed the last-level cache on every host.
The index cases use 4,096 and 16,384 blocks.
They cover plain and multiline records, fresh builds, and repeated seeks.

Run these commands from the repository root on an idle measurement host.
Set the target directory explicitly so metabench can resolve relocated Cargo executables.
`--criterion` measures elapsed time.
`--allocations` measures heap allocation events and requested bytes.
Allocation filtering is not available, so each allocation command runs its whole target.

```sh
export CARGO_TARGET_DIR="$PWD/target"
cargo bench -p coseva --features std,derive,serde --bench coseva_scaling -- --criterion --no-baseline --output "$PWD/target/scaling-time"
cargo bench -p coseva --features std,derive,serde --bench coseva_scaling -- --allocations --no-baseline --output "$PWD/target/scaling-allocations"
cargo bench -p coseva --features std,index,derive --bench coseva_index -- --criterion --no-baseline --criterion-arg index_scaling/ --output "$PWD/target/index-scaling-time"
cargo bench -p coseva --features std,index,derive --bench coseva_index -- --allocations --no-baseline --output "$PWD/target/index-allocations"
```

The parallel matrix sweeps 1, 2, 4, 8, and 16 workers on 8 and 64 MiB inputs.
Its metrics, prose, and wide corpora each have uniform and skewed record sizes.
The four operations are `fold`, `for_each_record`, `for_each_batch`, and `byte_records`.
The `byte_records` cases retain all output and use more memory than the source.
Worker allocation counts can vary with scheduling.
The fixed tables above include only deterministic serial phases.

```sh
cargo bench -p coseva --features std,benchmarking,index,parallel --bench coseva_parallel_phases -- --criterion --no-baseline --criterion-arg parallel_scaling/ --output "$PWD/target/parallel-scaling-time"
cargo bench -p coseva --features std,benchmarking,index,parallel --bench coseva_parallel_phases -- --allocations --no-baseline --output "$PWD/target/parallel-allocations"
```

The full Criterion sweep measures every case.
For a shorter run, replace the `--criterion-arg` value with one case's identity.
Do not treat a short run on a shared host as a general thread-scaling result.

## Threshold sweeps and native ARM measurements

The `tuning` target compares alternative values for eight thresholds in seven workload groups.
Overrides apply only when the `benchmarking` feature is enabled.
Other builds retain the production defaults.
Each alternative below changes one threshold and checks the expected records, positions, and payloads.
On `x86_64` targets with SSE2 enabled, the near-search path uses a fixed 16-byte vector probe instead of `COSEVA_TUNE_NEAR_PROBE_BYTES`, so that override only affects builds using the tunable scalar/SWAR prefix branch (such as `aarch64` or non-SSE2 targets).

Run the sweep from the repository root with a matching `gungraun-runner` on `PATH`.
Keep one source revision, Cargo.lock, toolchain, feature set, and profile throughout the sweep.
All runs use the workspace `bench` profile, with fat LTO and one codegen unit.

```sh
(
set -eu
unset COSEVA_TUNE_DEFAULT_BORROWED_PROBE COSEVA_TUNE_BORROWED_QUOTE_RUN \
  COSEVA_TUNE_NEAR_PROBE_BYTES COSEVA_TUNE_TWO_WAY_MIN_NEEDLE_BYTES \
  COSEVA_TUNE_MAX_BATCHED_RECORD COSEVA_TUNE_WIDE_RECORD_FIELDS \
  COSEVA_TUNE_RECLAIM_FLOOR COSEVA_TUNE_RECLAIM_EXCESS_FACTOR
export CARGO_BUILD_JOBS=2
export CARGO_TARGET_DIR="$PWD/target"
mkdir -p "$CARGO_TARGET_DIR/threshold-sweep"
gungraun-runner --version
cargo bench -p coseva --features benchmarking,multibyte \
  --bench coseva_tuning -- --gungraun --no-baseline \
  --output "$CARGO_TARGET_DIR/threshold-sweep/default"
while read -r name lower higher filter; do
  for value in "$lower" "$higher"; do
    env "COSEVA_TUNE_${name}=$value" cargo bench -p coseva \
      --features benchmarking,multibyte --bench coseva_tuning -- --gungraun \
      --no-baseline --output "$CARGO_TARGET_DIR/threshold-sweep/${name}-${value}" \
      "--gungraun-arg=*__metabench_benchmark_*_${filter}::*"
  done
done <<'SWEEPS'
DEFAULT_BORROWED_PROBE 32 128 borrowed_probe
BORROWED_QUOTE_RUN 8 32 quote_run
NEAR_PROBE_BYTES 8 32 near_search
TWO_WAY_MIN_NEEDLE_BYTES 4 16 two_way
MAX_BATCHED_RECORD 2048 8192 batched_record
WIDE_RECORD_FIELDS 8 32 wide_owned
RECLAIM_FLOOR 4096 16384 reclaim
RECLAIM_EXCESS_FACTOR 2 8 reclaim
SWEEPS
)
```

Match JSON entries by their complete identity, not their position.
Compare `results["gungraun.callgrind"].metrics.Ir.value` with the default report.
Keep the original reports and host/compiler metadata.
For reclaim, also measure allocations and record the retained capacity.
Less reclaim work can mean more retained memory.
These fixtures do not establish globally optimal defaults.

Native ARM timing requires a real little-endian AArch64 host.
QEMU and Valgrind cannot supply native ARM throughput.
Use an idle host and a clean source revision.
Record its CPU model, affinity, frequency policy, temperatures, toolchain, and Cargo.lock hash.

```sh
git rev-parse HEAD
sha256sum Cargo.lock
rustc -Vv
cargo -V
lscpu
lscpu -e=CPU,CORE,SOCKET,ONLINE
rustc --print cfg -C target-cpu=native
```

Make sure that the compiler configuration reports `target_arch="aarch64"`, `target_endian="little"`, and `target_feature="neon"`.
Set `CORE` to an idle physical core's CPU number from the `lscpu` output.
If you change frequency controls on a host you manage, record and restore their previous values.
Do not change those controls on a shared host without approval.

```sh
(
set -eu
test "$(uname -m)" = aarch64
test -z "$(git status --porcelain)"
: "${CORE:?Set CORE to an idle physical core first}"
export CARGO_BUILD_JOBS=2
export CARGO_TARGET_DIR="$PWD/target"
RUSTFLAGS="-C target-cpu=native" cargo test --locked -p coseva \
  --features benchmarking --test coseva_benchmark_api
RUSTFLAGS="-C target-cpu=native" cargo bench --locked -p coseva \
  --features benchmarking --bench coseva_dispatch --no-run
for trial in 1 2 3; do
  rm -f target/perf-report/dispatch-arm.txt
  RUSTFLAGS="-C target-cpu=native" taskset -c "$CORE" \
    cargo bench --locked -p coseva --features benchmarking --bench coseva_dispatch -- \
    --criterion --no-baseline \
    --output "$CARGO_TARGET_DIR/arm-native-$trial" -- \
    --sample-size 50 --warm-up-time 3 --measurement-time 10
  test "$(cat target/perf-report/dispatch-arm.txt)" = neon || exit 1
  cp target/perf-report/dispatch-arm.txt "$CARGO_TARGET_DIR/arm-native-$trial-dispatch-arm.txt"
done
)
```

Keep the raw Criterion samples and all three reports.
Report medians, confidence intervals, variability, and bytes per second for the 65,536-byte dispatch input.
Record the detected `neon` arm with the results.
The scalar case is portable Rust that LLVM can vectorize, not a forced scalar machine-code control.
The local x86 measurements do not establish native ARM throughput.

## How to read the measurements

- Instruction tables report Callgrind counts, not elapsed time.
- Allocation tables report allocation events and requested heap bytes.
- Every corpus is synthetic. Measure your own data when its shape differs.
- Instruction counts from different benchmark binaries are not comparable to each
  other; the optimizer's inlining decisions inside a measured loop depend on the
  rest of the binary. Every ratio quoted anywhere in this crate is between rows
  measured in one binary.
- Source comments justifying an `#[inline]` with a percentage record what removing
  it measured at the time. They are observations, not enforced properties: a
  measurement can only see the code as written, never the counterfactual.

Each section records the current rerun command alongside the host, toolchain,
base revision, and tree state captured when the report was generated. Generation
refuses a dirty tree unless `--allow-dirty` is passed; when a dirty tree is
allowed, every section notes that uncommitted changes were not captured in the
revision hash. Generation clears prior benchmark output first, so a missing
benchmark fails rather than reusing stale data or printing a placeholder.
