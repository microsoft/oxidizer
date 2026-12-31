// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Adversarial corpus driven through every parse path, for Miri.
//!
//! The parser reaches structural-scan fast paths implemented by
//! `coseva_unsafe`. Their bounds are argued from the invariant that a
//! structural mask only ever contains positions inside the scanned window.
//! Under Miri every low-level read is validated, turning that argument into an
//! observation.
//!
//! Every one of those fast paths is selected at *run time*, by
//! `is_x86_feature_detected!`. Miri does not execute a real `cpuid`, so under
//! the interpreter that macro reports the compile-time target features — and a
//! default `x86_64-unknown-linux-gnu` build sets neither `avx2` nor `bmi2`.
//! Run plainly, therefore, this file interprets the scalar fallback and says
//! nothing whatever about the vectorized kernels it exists to validate. That
//! is not a deduction: a deliberate one-byte over-read introduced into
//! `load_avx2` passes this target run plainly and fails it under
//! `-C target-feature=+avx2,+bmi2`.
//!
//! So it is run twice, once per dispatch arm, and
//! [`the_dispatch_arm_is_the_one_the_job_asked_for`] makes each run state which
//! arm it got rather than assume it. Without that assertion a flag that stopped
//! taking effect would return the vector run to the scalar path silently, which
//! is exactly the failure being fixed.
//!
//! The NEON kernels exist only in an `aarch64` build, so a third run
//! interprets this file for that target; Miri does not need an `aarch64` host
//! for that. NEON is part of the `aarch64` baseline, so that run needs no
//! flags, and [`the_neon_arm_is_compiled_in`] states that it got the NEON
//! arm. The target's dev-dependencies have C build scripts; without an
//! `aarch64` C cross compiler, point `cc` at the host one, since Miri never
//! links the objects it produces.
//!
//! The quote-classification kernel also needs `pclmulqdq` and `popcnt`, so
//! the vectorized run enables those too.
//!
//! Run with:
//! ```sh
//! RUSTFLAGS="-C target-cpu=x86-64" \
//!  cargo +nightly miri test -p coseva --test coseva_miri_unsafe --features std
//!
//! COSEVA_MIRI_EXPECT_AVX2=1 \
//!  RUSTFLAGS="-C target-feature=+avx2,+bmi1,+bmi2,+pclmulqdq,+popcnt" \
//!  cargo +nightly miri test -p coseva --test coseva_miri_unsafe --features std
//!
//! cargo +nightly miri test -p coseva --test coseva_miri_unsafe --features std \
//!  --target aarch64-unknown-linux-gnu
//! ```
//!
//! The baseline scalar x86-64 run overrides the repository `.cargo/config.toml`
//! `x86-64-v3` target CPU with `-C target-cpu=x86-64` so AVX2/BMI2 stay
//! disabled under Miri.

use std::convert::Infallible;
use std::io::Cursor;
use std::ops::ControlFlow;

use coseva::config::{FormatOptions, Headers, Limits, ParseOptions, Recovery, Syntax};
use coseva::stream::ByteReader;
use coseva::stream::adapters::{IoReader, SliceReader};
use coseva::{ByteRecord, TextRecord};
use coseva_unsafe::quote_scan::{self, QUOTE_BLOCK_BYTES, QuoteBlock};
use coseva_unsafe::search::{StructuralBlocks, count1, find1, find1_near, find2, find2_near, find3, find3_near, find4, find4_near};

/// Inputs chosen to land structural bytes at block edges and to drive the
/// quoted-field, escape, and empty-field branches that drive low-level reads.
fn corpus() -> Vec<Vec<u8>> {
    let mut inputs: Vec<Vec<u8>> = vec![
        b"".to_vec(),
        b"\n".to_vec(),
        b",".to_vec(),
        b",,,,,,,,".to_vec(),
        b"a,b\nc,d\n".to_vec(),
        b"\"a\"\"b\",c\n".to_vec(),
        b"\"multi\nline\",x\r\n".to_vec(),
        b"\"unterminated".to_vec(),
        b"\"closed\"trailing\n".to_vec(),
        b"a\"b,c\n".to_vec(),
        b"\xEF\xBB\xBFa,b\n".to_vec(),
        b"\xff\xfe,\x00\n".to_vec(),
    ];

    // Straddle the 32-byte structural block grid: place a quote, a delimiter,
    // and a terminator at every offset around a block boundary.
    for pad in 28..40 {
        for &marker in b"\",\n" {
            let mut input = vec![b'x'; pad];
            input.push(marker);
            input.extend_from_slice(b"tail,end\n");
            inputs.push(input);
        }
    }

    // A quoted field whose closing quote sits just past a block boundary.
    for pad in 28..40 {
        let mut input = vec![b'"'];
        input.extend(core::iter::repeat_n(b'y', pad));
        input.extend_from_slice(b"\",z\n");
        inputs.push(input);
    }

    // Escaped quotes straddling a boundary.
    for pad in 28..40 {
        let mut input = vec![b'"'];
        input.extend(core::iter::repeat_n(b'z', pad));
        input.extend_from_slice(b"\"\"more\",tail\n");
        inputs.push(input);
    }

    inputs
}

fn formats() -> Vec<FormatOptions> {
    vec![
        FormatOptions::CSV,
        FormatOptions::CSV.syntax(Syntax::Compatible(Recovery::PERMISSIVE)),
        FormatOptions::TSV,
    ]
}

fn assert_mixed_iteration<I>(mut fields: I, expected: [I::Item; 4])
where
    I: DoubleEndedIterator,
    I::Item: core::fmt::Debug + PartialEq,
{
    let [first, middle, last, remaining] = expected;
    assert_eq!(fields.next(), Some(first));
    assert_eq!(fields.next_back(), Some(last));
    assert_eq!(fields.nth(1), Some(middle));
    assert_eq!(fields.next_back(), Some(remaining));
    assert_eq!(fields.next(), None);
    assert_eq!(fields.next_back(), None);
}

#[test]
fn borrowed_plain_and_owned_fields_support_mixed_iteration() {
    let head = "a".repeat(80);
    let input = format!("{head},b,c,d,e\n");
    let options = ParseOptions::new().headers(Headers::None);
    let mut parser = SliceReader::with_options(&input, FormatOptions::CSV, options).unwrap();
    let mut line = parser.next_line().unwrap().unwrap();
    let record = line.record().unwrap();
    assert_mixed_iteration((&record).into_iter(), [head.as_bytes(), b"c", b"e", b"d"]);
    let bytes = ByteRecord::from(&record);
    assert_mixed_iteration((&bytes).into_iter(), [head.as_bytes(), b"c", b"e", b"d"]);
    let text = TextRecord::try_from(bytes).unwrap();
    assert_mixed_iteration((&text).into_iter(), [head.as_str(), "c", "e", "d"]);
}

#[test]
fn slice_parsing_the_corpus_is_free_of_undefined_behavior() {
    for input in corpus() {
        for format in formats() {
            for headers in [Headers::None, Headers::FirstRecord] {
                let options = ParseOptions::new().headers(headers);
                let Ok(mut parser) = SliceReader::with_options(&input, format, options) else {
                    continue;
                };
                let mut owned = ByteRecord::new();
                while let Ok(Some(mut line)) = parser.next_line() {
                    if let Ok(record) = line.record() {
                        for index in 0..record.len() {
                            let _ = record.get(index);
                        }
                    }
                    let _ = line.read_byte_record_into(&mut owned);
                }
            }
        }
    }
}

#[test]
fn push_parsing_the_corpus_in_small_chunks_is_free_of_undefined_behavior() {
    for input in corpus() {
        for format in formats() {
            for size in [1_usize, 3, 32] {
                let options = ParseOptions::new().headers(Headers::None);
                let Ok(mut parser) = ByteReader::with_options(format, options) else {
                    continue;
                };
                let mut record = ByteRecord::new();
                let mut failed = false;
                for bytes in input.chunks(size) {
                    let Ok(mut items) = parser.push(bytes) else {
                        failed = true;
                        break;
                    };
                    loop {
                        match items.next_line() {
                            Ok(Some(mut line)) => {
                                if line.read_byte_record_into(&mut record).is_err() {
                                    failed = true;
                                    break;
                                }
                            }
                            Ok(None) => break,
                            Err(_) => {
                                failed = true;
                                break;
                            }
                        }
                    }
                    if failed {
                        break;
                    }
                }
                if !failed && let Ok(mut items) = parser.finish() {
                    while let Ok(Some(mut line)) = items.next_line() {
                        if line.read_byte_record_into(&mut record).is_err() {
                            break;
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn constrained_limits_do_not_read_out_of_bounds() {
    // Tight limits cut the scan window short, which is exactly where an
    // unsafe read could outrun the bytes it was proven against.
    for input in corpus() {
        for limits in [Limits::new(8, 8, 8), Limits::new(4, 4, 4), Limits::new(1, 1, 1)] {
            let options = ParseOptions::new().headers(Headers::None).limits(limits);
            let Ok(mut parser) = SliceReader::with_options(&input, FormatOptions::CSV, options) else {
                continue;
            };
            while let Ok(Some(mut line)) = parser.next_line() {
                if line.record().is_err() {
                    break;
                }
            }
        }
    }
}

/// The corpus in each of its formats, and documents shaped to reach the text
/// kernels.
///
/// A text read has kernels of its own, the `_ascii` ones, which certify while
/// they copy that a record is ASCII so that its fields skip UTF-8 validation.
/// The packed plain kernel takes a record with no quote, in whole 32-byte
/// blocks, so the input must run a full block past the start of the block
/// that ends it; a CR at the end of one block and its LF at the start of the
/// next is its one cross-block ending. The structural kernel takes a record
/// that does not open with a quote, that follows one with an interior quote,
/// which predicts that the next few hold one too, and that ends within the
/// 64 bytes from its start. Both shapes are written with a two-byte character
/// and with a byte that is not UTF-8, at the start of a record, across its
/// first block edge, and in its second block, because the certificate must
/// cover exactly the blocks the kernel checked.
fn text_cases() -> Vec<(Vec<u8>, FormatOptions)> {
    let mut cases = Vec::new();
    for input in corpus() {
        for format in formats() {
            cases.push((input.clone(), format));
        }
    }
    let dialects = [
        (FormatOptions::CSV, ","),
        (FormatOptions::TSV, "\t"),
        (FormatOptions::SEMICOLON, ";"),
        (FormatOptions::PIPE, "|"),
    ];
    for (format, d) in dialects {
        for special in [&b"\xC3\xA9"[..], b"\xFF"] {
            for offset in [0, 31, 40] {
                let mut marked = b"x".repeat(offset);
                marked.extend_from_slice(special);
                marked.extend_from_slice(format!("{d}yy{d}{d}z\n").as_bytes());

                let mut plain = format!("alpha{d}beta{d}gamma{d}delta{d}epsilon{d}zeta\n{}\r\n", "x".repeat(31)).into_bytes();
                plain.extend_from_slice(&marked);
                plain.extend_from_slice(format!("omega{d}psi{d}{}\n", "w".repeat(32)).as_bytes());
                cases.push((plain, format));

                let mut quoted = format!("a{d}\"q\"{d}c\n").into_bytes();
                quoted.extend_from_slice(&marked);
                quoted.extend_from_slice(format!("b{d}\"r\"\"s\"{d}t\n{}{d}w\n\"q\"{d}{}\n", "y".repeat(36), "z".repeat(30)).as_bytes());
                cases.push((quoted, format));
            }
        }
    }
    cases
}

/// Every field of a text record is UTF-8.
///
/// Miri cannot see a `str` that is not, because that breaks a library
/// invariant rather than a language rule, so a certificate the kernels issued
/// for bytes they did not check has to be caught by validating again.
fn assert_text_is_utf8(text: &TextRecord) {
    for field in text {
        assert!(
            std::str::from_utf8(field.as_bytes()).is_ok(),
            "a text field holds invalid UTF-8: {:?}",
            field.as_bytes(),
        );
    }
}

/// Text reads through each front end.
///
/// The kernels take a record only when the window holds a full block or two
/// past its start, so the reader's buffer and one push chunk are sized to
/// allow that, and a second push run in short chunks covers records that are
/// split across chunks and staged.
#[test]
fn text_reading_the_corpus_is_free_of_undefined_behavior() {
    let mut text = TextRecord::new();
    for (input, format) in text_cases() {
        let options = ParseOptions::new().headers(Headers::None);
        if let Ok(mut parser) = SliceReader::with_options(&input, format, options.clone()) {
            while let Ok(Some(mut line)) = parser.next_line() {
                if line.read_text_record_into(&mut text).is_ok() {
                    assert_text_is_utf8(&text);
                }
            }
        }

        if let Ok(mut parser) = IoReader::with_options(Cursor::new(&input), format, options.clone().buffer_capacity(128)) {
            while parser.read_text_record_into(&mut text) == Ok(true) {
                assert_text_is_utf8(&text);
            }
        }

        for chunk_size in [48, input.len().max(1)] {
            let Ok(mut parser) = ByteReader::with_options(format, options.clone()) else {
                continue;
            };
            let mut failed = false;
            for bytes in input.chunks(chunk_size) {
                let Ok(mut items) = parser.push(bytes) else {
                    failed = true;
                    break;
                };
                loop {
                    match items.read_text_record_into(&mut text) {
                        Ok(true) => assert_text_is_utf8(&text),
                        Ok(false) => break,
                        Err(_) => {
                            failed = true;
                            break;
                        }
                    }
                }
                if failed {
                    break;
                }
            }
            if !failed && let Ok(mut items) = parser.finish() {
                while items.read_text_record_into(&mut text) == Ok(true) {
                    assert_text_is_utf8(&text);
                }
            }
        }
    }
}

/// The first offset of a byte in `needles`, one byte at a time.
fn bytewise_find(needles: &[u8], input: &[u8]) -> Option<usize> {
    input.iter().position(|byte| needles.contains(byte))
}

/// Where to put a match in an input of `len` bytes: everywhere natively, and
/// under Miri on either side of each 16-byte edge and at the end, which is
/// where the vector kernels change how they load.
fn match_offsets(len: usize) -> impl Iterator<Item = usize> {
    (0..=len).filter(move |&at| !cfg!(miri) || at % 16 <= 1 || at % 16 == 15 || at + 1 >= len)
}

/// Each search kernel against a byte-at-a-time scan, with each needle at
/// each offset of inputs that end on either side of each block edge, and a
/// second needle in the last byte, which the kernels reach with an
/// overlapping or partial load. Under Miri, which interprets each vector
/// intrinsic slowly, each offset takes one needle, in turn.
///
/// The parser reaches these kernels only where its input happens to be long
/// enough, so they are driven directly too. Under Miri for `aarch64` they are
/// the NEON kernels, and in the vectorized run the AVX2 ones.
#[test]
fn search_kernels_agree_with_a_bytewise_scan() {
    const NEEDLES: [u8; 4] = *b",\"\n\r";
    let [first, second, third, fourth] = NEEDLES;
    let mut turn = 0;
    for len in [0, 1, 16, 17, 31, 32, 33, 47, 48, 49, 63, 64, 65, 96, 97] {
        for at in match_offsets(len) {
            turn += 1;
            for (index, needle) in NEEDLES.into_iter().enumerate() {
                if cfg!(miri) && index != turn % NEEDLES.len() {
                    continue;
                }
                let mut input = vec![b'x'; len];
                if let Some(last) = input.last_mut() {
                    *last = NEEDLES[(index + 1) % NEEDLES.len()];
                }
                if let Some(byte) = input.get_mut(at) {
                    *byte = needle;
                }

                assert_eq!(find1(first, &input), bytewise_find(&NEEDLES[..1], &input), "{input:?}");
                assert_eq!(find2(first, second, &input), bytewise_find(&NEEDLES[..2], &input), "{input:?}");
                assert_eq!(
                    find3(first, second, third, &input),
                    bytewise_find(&NEEDLES[..3], &input),
                    "{input:?}",
                );
                assert_eq!(
                    find4(first, second, third, fourth, &input),
                    bytewise_find(&NEEDLES, &input),
                    "{input:?}",
                );
                assert_eq!(find1_near(first, &input), bytewise_find(&NEEDLES[..1], &input), "{input:?}");
                assert_eq!(find2_near(first, second, &input), bytewise_find(&NEEDLES[..2], &input), "{input:?}");
                assert_eq!(
                    find3_near(first, second, third, &input),
                    bytewise_find(&NEEDLES[..3], &input),
                    "{input:?}",
                );
                assert_eq!(
                    find4_near(first, second, third, fourth, &input),
                    bytewise_find(&NEEDLES, &input),
                    "{input:?}",
                );
                #[expect(
                    clippy::naive_bytecount,
                    reason = "counting naively is the independent reference the kernel must match"
                )]
                let expected = input.iter().filter(|&&byte| byte == needle).count();
                assert_eq!(count1(needle, &input), expected, "{input:?}");

                for position in [0, at] {
                    let mut found = Vec::new();
                    let blocks = StructuralBlocks::resume(&input, first, second, third, position);
                    for mut block in blocks {
                        while let Some(hit) = block.next_match() {
                            found.push(hit);
                        }
                    }
                    let expected: Vec<(usize, u8)> = input
                        .iter()
                        .copied()
                        .enumerate()
                        .skip(position)
                        .filter(|(_, byte)| NEEDLES[..3].contains(byte))
                        .collect();
                    assert_eq!(found, expected, "resumed at {position}: {input:?}");
                }
            }
        }
    }
}

/// The blocks a quote scan should produce, worked out one byte at a time.
fn bytewise_quote_blocks(input: &[u8], quote: u8, ending: u8, mut in_quotes: bool) -> (Vec<QuoteBlock>, bool) {
    let mut blocks = Vec::new();
    for (index, chunk) in input.chunks(QUOTE_BLOCK_BYTES).enumerate() {
        let mut block = QuoteBlock {
            start: index * QUOTE_BLOCK_BYTES,
            len: chunk.len(),
            ..QuoteBlock::default()
        };
        for (bit, &byte) in chunk.iter().enumerate() {
            if byte == quote {
                in_quotes = !in_quotes;
                block.quotes |= 1 << bit;
            }
            block.endings |= u64::from(byte == ending) << bit;
            block.line_feeds |= u64::from(byte == b'\n') << bit;
            block.inside |= u64::from(in_quotes) << bit;
        }
        blocks.push(block);
    }
    (blocks, in_quotes)
}

/// The quote-classification kernel against a byte-at-a-time classification,
/// over inputs that end on either side of each 64-byte block edge.
///
/// Only the parallel splitter uses this kernel, so nothing else here reaches
/// it. Under Miri for `aarch64` it is the NEON kernel, and in the vectorized
/// run the AVX2 one.
///
/// A zero quote or ending matches the zero padding of the last block, which
/// the scan must mask off.
#[test]
fn quote_scan_agrees_with_a_bytewise_classification() {
    for (quote, ending) in [(b'"', b'\n'), (b'\'', b'|'), (0, b'\n'), (b'"', 0)] {
        let alphabet = [quote, ending, b'\n', b'\r', b'a', 0, 0x80, 0xFF];
        for len in [0, 1, 63, 64, 65, 127, 128, 129] {
            let input: Vec<u8> = (0..len).map(|index| alphabet[(index * 5 + index / 7) % alphabet.len()]).collect();
            for in_quotes in [false, true] {
                let ControlFlow::Continue(scanned) = quote_scan::scan(&input, quote, ending, in_quotes, Vec::new(), |mut blocks, block| {
                    blocks.push(*block);
                    ControlFlow::<Infallible, _>::Continue(blocks)
                });
                assert_eq!(
                    scanned,
                    bytewise_quote_blocks(&input, quote, ending, in_quotes),
                    "quote {quote}, ending {ending}, in quotes {in_quotes}: {input:?}",
                );
            }
        }
    }
}

/// The `aarch64` run interprets the NEON kernels rather than the scalar
/// fallback.
///
/// The search kernels take their NEON arm only when `neon` is a compile-time
/// target feature. It is in the `aarch64` baseline, so this fails only for a
/// run whose flags removed it, which would otherwise interpret the scalar
/// fallback while appearing to cover the NEON kernels.
#[cfg(all(miri, target_arch = "aarch64"))]
#[test]
fn the_neon_arm_is_compiled_in() {
    assert!(
        cfg!(target_feature = "neon"),
        "this aarch64 run was built without the `neon` target feature, so it \
         interprets the scalar search kernels instead of the NEON ones",
    );
}

/// Miri dispatch must match the features selected when the test compiles.
///
/// The workspace selects `x86-64-v3`, which enables some vector features.
/// A scalar run can override that selection with `target-cpu=x86-64`.
/// An explicit `COSEVA_MIRI_EXPECT_AVX2` run must enable all five kernel features.
/// Native feature detection describes the host, so this check runs only under Miri.
#[cfg(all(miri, target_arch = "x86_64"))]
#[test]
fn the_dispatch_arm_is_the_one_the_job_asked_for() {
    assert_eq!(coseva_unsafe::search::bmi1_available(), cfg!(target_feature = "bmi1"));
    assert_eq!(
        coseva_unsafe::record::default_plain_packed_available(),
        cfg!(all(target_feature = "avx2", target_feature = "bmi2")),
    );
    if option_env!("COSEVA_MIRI_EXPECT_AVX2").is_some() {
        assert!(
            cfg!(all(
                target_feature = "avx2",
                target_feature = "bmi1",
                target_feature = "bmi2",
                target_feature = "pclmulqdq",
                target_feature = "popcnt"
            )),
            "the explicit vector run must enable AVX2, BMI1, BMI2, PCLMULQDQ, and POPCNT",
        );
    } else {
        assert!(
            !cfg!(target_feature = "avx2"),
            "the baseline scalar Miri run must not compile with AVX2 enabled; pass RUSTFLAGS=\"-C target-cpu=x86-64\" to override .cargo/config.toml",
        );
    }
}
