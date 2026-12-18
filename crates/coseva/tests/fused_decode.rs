// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The fused and general decode paths must agree on every input.
//!
//! `#[derive(CsvDecode)]` sets `FUSED_ARITY`, so derived targets take the
//! fused path whenever the file's columns already sit in declaration order.
//! A hand-written `CsvDecode` impl leaves `FUSED_ARITY` at its `None` default
//! and therefore always takes the general path. Decoding the same bytes into
//! a derived struct and into a hand-written twin with identical fields
//! compares the two paths directly: any divergence, in values or in error
//! text, means the fused route is not a faithful specialization.

use core::fmt::Write as _;

use coseva::config::{FormatOptions, Headers, ParseOptions};
use coseva::encoding::{CsvDecode, DecodeField, DecodeRecord};
use coseva::stream::adapters::SliceReader;
use coseva::{Error, ErrorKind};

#[derive(Debug, PartialEq)]
struct Row {
    city: String,
    country: String,
    ordinal: u32,
    population: u64,
    active: bool,
}

/// The derived twin. Identical fields, so it must decode identically.
#[derive(Debug, PartialEq, CsvDecode)]
struct Derived {
    city: String,
    country: String,
    ordinal: u32,
    population: u64,
    active: bool,
}

/// The hand-written twin, which never opts into fusion.
impl<'record> CsvDecode<'record> for Row {
    fn csv_decode<R>(record: &R) -> Result<Self, Error>
    where
        R: DecodeRecord<'record> + ?Sized,
    {
        Ok(Self {
            city: String::decode_field_from_record(record, 0, "city")?,
            country: String::decode_field_from_record(record, 1, "country")?,
            ordinal: u32::decode_field_from_record(record, 2, "ordinal")?,
            population: u64::decode_field_from_record(record, 3, "population")?,
            active: bool::decode_field_from_record(record, 4, "active")?,
        })
    }

    fn field_names() -> &'static [&'static str] {
        &["city", "country", "ordinal", "population", "active"]
    }
}

fn decode_all<T>(input: &[u8], headers: Headers) -> Result<Vec<T>, Error>
where
    T: for<'r> CsvDecode<'r>,
{
    let mut parser = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(headers))?;
    let mut out = Vec::new();
    while let Some(mut line) = parser.next_line()? {
        out.push(line.decoded::<T>()?);
    }
    Ok(out)
}

/// The result of decoding a whole input: every row, or where the first
/// failure happened.
#[derive(Debug, PartialEq)]
enum Outcome {
    Rows(Vec<Row>),
    Failed {
        kind: ErrorKind,
        record: u64,
        field: usize,
        name: Option<String>,
    },
}

impl Outcome {
    fn new(result: Result<Vec<Row>, Error>) -> Self {
        match result {
            Ok(rows) => Self::Rows(rows),
            Err(error) => Self::Failed {
                kind: error.kind(),
                record: error.location().record,
                field: error.location().field,
                name: error.field_name().map(str::to_owned),
            },
        }
    }
}

fn row(city: &str, country: &str, ordinal: u32, population: u64, active: bool) -> Row {
    Row {
        city: city.to_owned(),
        country: country.to_owned(),
        ordinal,
        population,
        active,
    }
}

fn failed(kind: ErrorKind, record: u64, field: usize, name: &str) -> Outcome {
    Outcome::Failed {
        kind,
        record,
        field,
        name: Some(name.to_owned()),
    }
}

/// Decode `input` both ways, require the outcomes to match, and return the
/// shared outcome so the caller can pin it.
#[expect(clippy::panic, reason = "a divergence between the paths fails the calling test")]
fn agree(input: &[u8], headers: Headers) -> Outcome {
    let fused = decode_all::<Derived>(input, headers.clone());
    let classic = decode_all::<Row>(input, headers);
    match (fused, classic) {
        (Ok(fused), Ok(classic)) => {
            let fused: Vec<Row> = fused
                .into_iter()
                .map(|r| Row {
                    city: r.city,
                    country: r.country,
                    ordinal: r.ordinal,
                    population: r.population,
                    active: r.active,
                })
                .collect();
            assert_eq!(fused, classic, "value divergence on {input:?}");
            Outcome::Rows(classic)
        }
        (Err(fused), Err(classic)) => {
            assert_eq!(fused.to_string(), classic.to_string(), "error divergence on {input:?}");
            let fused = Outcome::new(Err(fused));
            let classic = Outcome::new(Err(classic));
            assert_eq!(fused, classic, "error divergence on {input:?}");
            classic
        }
        (fused, classic) => panic!(
            "outcome divergence on {input:?}: fused={:?} classic={:?}",
            fused.map(|rows| rows.len()),
            classic.map(|rows| rows.len())
        ),
    }
}

const HEADER: &str = "city,country,ordinal,population,active\n";

#[test]
fn agrees_on_well_formed_records() {
    let mut input = String::from(HEADER);
    let mut expected = Vec::new();
    for index in 0..64_u32 {
        let population = u64::from(index) * 1_000_003_u64;
        let active = index % 2 == 0;
        let _ = writeln!(input, "city{index},c{index},{index},{population},{active}");
        expected.push(row(&format!("city{index}"), &format!("c{index}"), index, population, active));
    }
    assert_eq!(agree(input.as_bytes(), Headers::FirstRecord), Outcome::Rows(expected));
}

#[test]
fn agrees_on_quoted_and_escaped_records() {
    let input = format!("{HEADER}\"a,b\",\"say \"\"hi\"\"\",7,900,true\n\"multi\nline\",x,8,901,false\n\"\",\"\",0,0,1\n");
    assert_eq!(
        agree(input.as_bytes(), Headers::FirstRecord),
        Outcome::Rows(vec![
            row("a,b", "say \"hi\"", 7, 900, true),
            row("multi\nline", "x", 8, 901, false),
            row("", "", 0, 0, true),
        ])
    );
}

#[test]
fn agrees_on_headerless_input() {
    // With no header record the mapping is identity by construction, so this
    // exercises the fused path's other admission route.
    assert_eq!(
        agree(b"paris,fr,1,2,true\nlima,pe,2,3,false\n", Headers::None),
        Outcome::Rows(vec![row("paris", "fr", 1, 2, true), row("lima", "pe", 2, 3, false),])
    );
}

#[test]
fn agrees_on_permuted_headers() {
    // Declaration order no longer matches the file, so the derived target
    // falls back to the general mapped path. Both sides must still agree.
    let input = "population,active,city,ordinal,country\n900,true,paris,1,fr\n";
    assert_eq!(
        agree(input.as_bytes(), Headers::FirstRecord),
        Outcome::Rows(vec![row("paris", "fr", 1, 900, true)])
    );
}

#[test]
fn decoded_iterator_matches_general_decoding() {
    fn iter_rows<T: for<'r> CsvDecode<'r>>(input: &[u8]) -> Result<Vec<T>, Error> {
        let mut parser = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(Headers::FirstRecord))?;
        parser.decoded_records::<T>().collect()
    }

    for (input, ordinal) in [
        ("city,country,ordinal,population,active\n\"paris, tx\",us,7,900,true\n", 7),
        ("population,active,city,ordinal,country\n900,true,\"paris, tx\",8,us\n", 8),
    ] {
        let derived = iter_rows::<Derived>(input.as_bytes()).unwrap();
        assert_eq!(derived.len(), 1);
        assert_eq!(derived[0].city, "paris, tx");
        assert_eq!(derived[0].ordinal, ordinal);
    }

    let input = b"city,country,ordinal,population,active\nparis,fr,invalid,900,true\n";
    let derived = iter_rows::<Derived>(input).unwrap_err();
    let general = iter_rows::<Row>(input).unwrap_err();
    assert_eq!(derived.kind(), general.kind());
    assert_eq!(derived.location(), general.location());
    assert_eq!(derived.field_name(), general.field_name());
}

#[test]
fn agrees_on_invalid_integers() {
    assert_eq!(
        agree(format!("{HEADER}paris,fr,notanumber,900,true\n").as_bytes(), Headers::FirstRecord,),
        failed(ErrorKind::InvalidDigit, 1, 2, "ordinal")
    );
}

#[test]
fn agrees_on_invalid_booleans() {
    assert_eq!(
        agree(format!("{HEADER}paris,fr,1,900,perhaps\n").as_bytes(), Headers::FirstRecord,),
        failed(ErrorKind::InvalidValue, 1, 4, "active")
    );
}

#[test]
fn agrees_on_invalid_utf8() {
    let mut input = HEADER.as_bytes().to_vec();
    input.extend_from_slice(b"pa\xffris,fr,1,900,true\n");
    let outcome = agree(&input, Headers::FirstRecord);
    let Outcome::Failed {
        kind: ErrorKind::InvalidUtf8(error),
        record: 1,
        field: 0,
        name: Some(name),
    } = outcome
    else {
        panic!("expected invalid UTF-8 in field 0 of record 1, got {outcome:?}");
    };
    assert_eq!(error.valid_up_to(), 2);
    assert_eq!(name, "city");
}

#[test]
fn agrees_on_short_records() {
    // A record with fewer fields than the struct declares: every conversion
    // past the end sees `None`, on both paths.
    assert_eq!(
        agree(b"paris,fr,1\nlima,pe,2,3,false\n", Headers::None),
        failed(ErrorKind::EmptyField, 0, 3, "population")
    );
}

#[test]
fn agrees_on_empty_input() {
    assert_eq!(agree(b"", Headers::None), Outcome::Rows(Vec::new()));
    assert_eq!(agree(HEADER.as_bytes(), Headers::FirstRecord), Outcome::Rows(Vec::new()));
}

#[test]
fn agrees_on_generated_corpus() {
    // A cheap xorshift walk over field shapes that hit the quoted parser,
    // empty fields, and stray whitespace.
    let mut state = 0x2545_F491_4F6C_DD1D_u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut input = String::from(HEADER);
    let mut expected = Vec::new();
    for index in 0..2_000_u32 {
        let pick = next() % 5;
        let (city, decoded) = match pick {
            0 => ("plain", "plain"),
            1 => ("\"quoted,comma\"", "quoted,comma"),
            2 => ("\"embedded \"\"quote\"\"\"", "embedded \"quote\""),
            3 => ("", ""),
            _ => ("  padded  ", "  padded  "),
        };
        let _ = writeln!(input, "{city},c,{index},{index},true");
        expected.push(row(decoded, "c", index, u64::from(index), true));
    }
    assert_eq!(agree(input.as_bytes(), Headers::FirstRecord), Outcome::Rows(expected));
}

/// Attribute handling must survive the trip through the fused body, which
/// reuses the generated expressions verbatim against a concrete record type.
#[derive(Debug, PartialEq, CsvDecode)]
struct Attrs {
    #[csv(rename = "CityName")]
    city: String,
    #[csv(default)]
    ordinal: u32,
    #[csv(parse_with = "parse_flag")]
    flag: bool,
    #[csv(skip)]
    computed: u8,
}

fn parse_flag(bytes: &[u8]) -> Result<bool, core::num::ParseIntError> {
    let text = core::str::from_utf8(bytes).unwrap_or("0");
    Ok(text.parse::<u8>()? != 0)
}

#[test]
fn fused_body_honors_field_attributes() {
    let input = "CityName,ordinal,flag\nparis,,1\nlima,7,0\n";
    let rows = decode_all::<Attrs>(input.as_bytes(), Headers::FirstRecord).expect("decodes");
    assert_eq!(
        rows,
        vec![
            Attrs {
                city: String::from("paris"),
                ordinal: 0,
                flag: true,
                computed: 0,
            },
            Attrs {
                city: String::from("lima"),
                ordinal: 7,
                flag: false,
                computed: 0,
            },
        ]
    );
}

#[test]
fn fused_arity_counts_only_decoded_fields() {
    // `skip` fields consume no column, so the arity must exclude them.
    assert_eq!(<Attrs as CsvDecode<'_>>::FUSED_ARITY, Some(3));
    assert_eq!(<Derived as CsvDecode<'_>>::FUSED_ARITY, Some(5));
    // A hand-written impl opts out and keeps the general path.
    assert_eq!(<Row as CsvDecode<'_>>::FUSED_ARITY, None);
}
