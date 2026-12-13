// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Reading a CSV document you already hold in memory.
//!
//! This is the shortest path into the crate. [`SliceReader`] borrows the input
//! you hand it and hands back records whose plain fields borrow straight from
//! that slice (while fields that need unescaping borrow from reusable parser
//! scratch), so an unescaped field costs no allocation and no copy at all.
//!
//! Records can be consumed along a spectrum from borrowing the current line to
//! owning fields or converting them directly:
//!
//!   1. `line.record()` — a lending [`Record`] valid until the current line is dropped.
//!   2. `parser.byte_records()` — an iterator of owned [`ByteRecord`]s.
//!   3. `record.parse::<T>()` — typed conversion straight out of the bytes.
//!
//! Run with: `cargo run --example quickstart`

mod common;

use common::{AppError, ResultExt as _};
use coseva::ByteRecord;
use coseva::config::ParseOptions;
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;

/// A small document with a header row, a quoted field containing a comma, and
/// an escaped quote.
const INPUT: &str = "\
city,country,population,coastal
Boston,US,650706,true
\"Washington, D.C.\",US,689545,false
Sydney,AU,5312163,true
\"L'\"\"Aquila\",IT,69439,false
";

fn main() -> Result<(), AppError> {
    borrowed_records().context("running borrowed records example")?;
    owned_records().context("running owned records example")?;
    header_lookup().context("running header lookup example")?;
    Ok(())
}

/// The borrowed path: plain fields borrow directly from `INPUT`, while fields
/// that need unescaping (such as `L'"Aquila`) borrow from reusable parser
/// scratch. All borrowed slices stay valid until the current `Line` is dropped.
fn borrowed_records() -> Result<(), AppError> {
    println!("== borrowed records ==");
    let mut parser = SliceReader::<Csv>::new(INPUT, ParseOptions::new()).context("creating CSV slice reader")?;

    // The first record is consumed as headers by default.
    let headers = parser
        .headers()
        .context("reading header row")?
        .expect("INPUT has a header row and default ParseOptions enables headers");
    println!("  headers: {:?}", headers.get_str(0).context("reading first header")?);

    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().context("advancing to next CSV line")? {
        let record = line.record().context("parsing CSV record")?;

        // `get_str` validates UTF-8 and borrows; `parse` converts in place.
        let city = record
            .get_str(0)
            .context("decoding city field as UTF-8")?
            .ok_or("missing required city field")
            .context("reading city column")?;
        let population: u64 = record
            .parse(2)
            .context("parsing population field as u64")?
            .ok_or("missing required population field")
            .context("reading population column")?;
        let coastal: bool = record
            .parse(3)
            .context("parsing coastal field as bool")?
            .ok_or("missing required coastal field")
            .context("reading coastal column")?;

        total += population;
        println!("  {:>18}  {:>9}  {}", city, population, if coastal { "coastal" } else { "inland" });
    }
    println!("  total population: {total}\n");
    Ok(())
}

/// The owning path: `ByteRecord` values that outlive the borrow of the input.
///
/// `byte_records` yields a fresh record each step. When you only need one
/// record alive at a time, prefer `read_byte_record_into` with a record you
/// reuse, which keeps the allocation across the whole scan.
fn owned_records() -> Result<(), AppError> {
    println!("== owned records ==");
    let mut parser = SliceReader::<Csv>::new(INPUT, ParseOptions::new()).context("creating CSV slice reader")?;

    // Reuse a single record so the loop allocates once rather than per row.
    let mut record = ByteRecord::new();
    let mut rows = 0;
    while let Some(mut line) = parser.next_line().context("advancing to next CSV line")? {
        line.read_byte_record_into(&mut record)
            .context("decoding line into reusable ByteRecord")?;
        rows += 1;
        if rows == 2 {
            // The quotes are gone: the field is delivered already decoded.
            assert_eq!(record.get(0), Some(&b"Washington, D.C."[..]));
            println!("  row 2 field 0 decoded to {:?}", record.get_str(0).context("decoding row 2 city")?);
        }
    }

    // The iterator form, when you would rather collect than loop.
    let mut parser = SliceReader::<Csv>::new(INPUT, ParseOptions::new()).context("creating CSV slice reader for collection")?;
    let cities: Vec<String> = parser
        .byte_records()
        .map(|record| {
            let record = record.context("reading owned CSV record")?;
            let city = record
                .get_str(0)
                .context("decoding city field as UTF-8")?
                .ok_or("missing required city field")
                .context("reading city column")?;
            Ok(city.to_owned())
        })
        .collect::<Result<_, AppError>>()?;
    println!("  collected {} cities: {cities:?}\n", cities.len());
    Ok(())
}

/// Columns are easier to address by name than by position.
fn header_lookup() -> Result<(), AppError> {
    println!("== header lookup ==");
    let mut parser = SliceReader::<Csv>::new(INPUT, ParseOptions::new()).context("creating CSV slice reader")?;

    // Resolve the column once, before the scan, then index by number.
    let population = parser
        .header_index("population")
        .context("resolving population header index")?
        .expect("INPUT header row includes a population column");
    println!("  'population' is column {population}");

    let mut biggest: Option<(String, u64)> = None;
    while let Some(mut line) = parser.next_line().context("advancing to next CSV line")? {
        let record = line.record().context("parsing CSV record")?;
        let value: u64 = record
            .parse(population)
            .context("parsing population field")?
            .ok_or("missing required population field")
            .context("reading population column")?;
        if biggest.as_ref().is_none_or(|(_, best)| value > *best) {
            let city = record
                .get_str(0)
                .context("decoding city field as UTF-8")?
                .ok_or("missing required city field")
                .context("reading city column")?;
            biggest = Some((city.to_owned(), value));
        }
    }

    let (city, value) = biggest.expect("INPUT contains four data rows");
    println!("  largest: {city} at {value}\n");
    Ok(())
}
