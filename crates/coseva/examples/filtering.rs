// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Filtering records with a [`Predicate`].
//!
//! Most scans want a small slice of a large file. A [`Predicate`] compares one
//! column's parsed field bytes (after CSV quoting and escaping, without UTF-8
//! decoding) against a byte literal, and only matching records are yielded or
//! converted into the requested output. When the reader path, dialect, and
//! predicate allow it, the parser can also skip non-matching records directly
//! in the serialized input without splitting or unescaping them.
//!
//! Run with: `cargo run --example filtering`

mod common;

use common::{AppError, ResultExt as _};
use coseva::config::ParseOptions;
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;
use coseva::{Column, Predicate};

const DATA: &[u8] = b"\
city,country,population,region
Boston,US,650706,New England
Bristol,GB,467099,South West
Bordeaux,FR,259809,Nouvelle-Aquitaine
Bologna,IT,392564,Emilia-Romagna
Baltimore,US,585708,Mid-Atlantic
Brisbane,AU,1272000,Queensland
";

fn main() -> Result<(), AppError> {
    by_name().context("filtering records by column name")?;
    the_four_kinds().context("running the four predicate match kinds")?;
    by_index().context("filtering records by column index")?;
    iterators().context("running matching iterator examples")?;
    Ok(())
}

/// Naming the column is the usual case for a document with headers.
fn by_name() -> Result<(), AppError> {
    println!("== equals, by column name ==");
    let predicate = Predicate::equals("country", "US");

    let mut parser = SliceReader::<Csv>::new(DATA, ParseOptions::new()).context("creating CSV reader")?;
    // `next_matching_line` advances to the next matching record, skipping
    // non-matches directly in the input when the dialect and predicate allow it.
    while let Some(mut line) = parser.next_matching_line(&predicate).context("advancing to matching line")? {
        let record = line.record().context("parsing matched record")?;
        let city = record
            .get_str(0)
            .context("decoding city field")?
            .ok_or("missing required city field")
            .context("reading city column")?;
        let population: u64 = record
            .parse(2)
            .context("parsing population field")?
            .ok_or("missing required population field")
            .context("reading population column")?;
        println!("  {city} ({population})");
    }
    println!();
    Ok(())
}

/// The four match kinds, comparing parsed field bytes without UTF-8 decoding.
fn the_four_kinds() -> Result<(), AppError> {
    println!("== match kinds ==");
    let cases = [
        ("equals \"FR\"", Predicate::equals("country", "FR")),
        ("contains \"land\"", Predicate::contains("region", "land")),
        ("starts_with \"Bo\"", Predicate::starts_with("city", "Bo")),
        ("ends_with \"West\"", Predicate::ends_with("region", "West")),
    ];

    for (label, predicate) in cases {
        let mut parser = SliceReader::<Csv>::new(DATA, ParseOptions::new()).context("creating CSV reader")?;
        let mut hits = Vec::new();
        while let Some(mut line) = parser
            .next_matching_line(&predicate)
            .context(format!("evaluating predicate {label}"))?
        {
            let city = line
                .record()
                .context("parsing matched record")?
                .get_str(0)
                .context("decoding city field")?
                .ok_or("missing required city field")
                .context("reading city column")?
                .to_owned();
            hits.push(city);
        }
        println!("  {label:>18}: {hits:?}");
    }
    println!();
    Ok(())
}

/// A positional column, for documents with no header row or unstable names.
fn by_index() -> Result<(), AppError> {
    println!("== by column index ==");
    // `Column` is built from a `usize` or a `&str`, so either spelling works
    // and the explicit form is available when inference needs help.
    let predicate = Predicate::equals(Column::index(1), "GB");

    let mut parser = SliceReader::<Csv>::new(DATA, ParseOptions::new()).context("creating CSV reader")?;
    let mut line = parser
        .next_matching_line(&predicate)
        .context("matching by column index")?
        .expect("DATA has one GB city row");
    let city = line
        .record()
        .context("parsing matched record")?
        .get_str(0)
        .context("decoding city field")?
        .ok_or("missing required city field")
        .context("reading city column")?;
    println!("  {city}");
    println!();
    Ok(())
}

/// The same filters, as iterators and framed-line counts.
fn iterators() -> Result<(), AppError> {
    println!("== matching iterators ==");
    let predicate = Predicate::equals("country", "US");

    // Owned records, filtered.
    let mut parser = SliceReader::<Csv>::new(DATA, ParseOptions::new()).context("creating CSV reader")?;
    let cities: Vec<String> = parser
        .matching_byte_records(&predicate)
        .map(|record| {
            let record = record.context("reading matching ByteRecord")?;
            let city = record.get(0).ok_or("missing required city field").context("reading city column")?;
            Ok(String::from_utf8_lossy(city).into_owned())
        })
        .collect::<Result<_, AppError>>()?;
    println!("  matching_byte_records: {cities:?}");

    // Counting framed lines avoids owning `ByteRecord` values and propagates
    // framing errors (without validating every field of non-matching rows).
    let mut parser = SliceReader::<Csv>::new(DATA, ParseOptions::new()).context("creating CSV reader for match count")?;
    let mut matches = 0usize;
    while parser.next_matching_line(&predicate).context("counting matching lines")?.is_some() {
        matches += 1;
    }

    let mut total_parser = SliceReader::<Csv>::new(DATA, ParseOptions::new()).context("creating CSV reader for total count")?;
    let mut total = 0usize;
    while total_parser.next_line().context("counting total lines")?.is_some() {
        total += 1;
    }
    println!("  {matches} US cities out of {total} total");
    println!();
    Ok(())
}
