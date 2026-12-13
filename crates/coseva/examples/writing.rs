// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Writing CSV.
//!
//! Encoding mirrors parsing. One core does the quoting and escaping, and three
//! front ends put the bytes somewhere:
//!
//!   * [`RecordWriter`] — sans-I/O chunked writer emitting pooled `BytesView` chunks.
//!   * [`IoWriter`]     — writes to any [`Write`] sink, retrying cleanly on I/O errors.
//!   * [`BytesWriter`]  — collects the encoded document in memory.
//!
//! Fields are quoted only when they need to be, which is the cheapest correct
//! choice; [`Quoting`] overrides that when a consumer demands otherwise.
//!
//! Requires the `derive` feature for the `#[derive(CsvEncode)]` section.
//! Run with: `cargo run --example writing --features derive`

use std::error::Error;
use std::{env, fs};

use bytesbuf::mem::GlobalPool;
use coseva::config::{EmitOptions, FormatOptions, Quoting};
use coseva::encoding::CsvEncode;
use coseva::format::Csv;
use coseva::stream::RecordWriter;
use coseva::stream::adapters::{BytesWriter, IoWriter};
use coseva::{ByteRecord, encode_to_vec};

fn main() -> Result<(), Box<dyn Error>> {
    let memory = GlobalPool::new();
    field_by_field(&memory)?;
    to_a_sink(&memory)?;
    from_structs(&memory)?;
    quoting_policies(&memory)?;
    one_call_helpers(&memory)?;
    Ok(())
}

/// The most direct form: hand over an iterator of fields per record.
fn field_by_field(memory: &GlobalPool) -> Result<(), coseva::Error> {
    println!("== field by field ==");
    let mut writer = BytesWriter::<Csv>::new(EmitOptions::new(), memory)?;

    writer.push(["city", "country", "population"])?;
    writer.push(["Boston", "US", "650706"])?;

    // Anything needing a quote gets one, and embedded quotes are doubled.
    writer.push(["Washington, D.C.", "US", "689545"])?;
    writer.push(["L'\"Aquila\"", "IT", "69439"])?;

    let bytes = writer.finish_vec()?;
    print!("{}", String::from_utf8_lossy(&bytes));

    // Or build a record incrementally when the field count is not known
    // up front. `write_null` is distinct from writing an empty field for
    // dialects that distinguish the two.
    let mut writer = BytesWriter::<Csv>::new(EmitOptions::new(), memory)?;
    let mut pending = writer.begin_record()?;
    pending.write_field("Reykjavik")?;
    pending.write_field("IS")?;
    pending.write_null()?;
    pending.finish()?;
    let bytes = writer.finish_vec()?;
    print!("  incremental: {}", String::from_utf8_lossy(&bytes));
    println!();
    Ok(())
}

/// Streaming to a sink, with the buffering the sink deserves.
fn to_a_sink(memory: &GlobalPool) -> Result<(), Box<dyn Error>> {
    println!("== to a writer and a file ==");

    // Any `Write` works; output is buffered, so small records do not turn
    // into small writes.
    let mut writer = IoWriter::with_options(Vec::new(), FormatOptions::CSV, EmitOptions::new(), memory)?;
    writer.push(["id", "value"])?;
    for id in 0..3 {
        writer.push([id.to_string(), format!("{}", id * id)])?;
    }
    writer.finish()?;
    let bytes = writer.into_inner().expect("writer finished cleanly");
    print!("{}", String::from_utf8_lossy(&bytes));

    let path = env::temp_dir().join("coseva_example_writing.csv");
    let mut writer = IoWriter::create_path(&path, FormatOptions::CSV, EmitOptions::new(), memory)?;
    writer.push(["written", "to-a-file"])?;
    writer.finish()?;
    drop(writer);
    println!("  wrote {} bytes to {}", fs::metadata(&path)?.len(), path.display());
    fs::remove_file(&path)?;

    // A reusable owned record can be encoded directly, closing the loop with
    // the reader's `read_byte_record_into`.
    let mut record = ByteRecord::new();
    record.push_field("round");
    record.push_field("trip");
    let mut writer = BytesWriter::<Csv>::new(EmitOptions::new(), memory)?;
    writer.push_byte_record(&record)?;
    let bytes = writer.finish_vec()?;
    print!("  from a ByteRecord: {}", String::from_utf8_lossy(&bytes));
    println!();
    Ok(())
}

/// `#[derive(CsvEncode)]` writes the header row and the values from one type.
#[derive(CsvEncode)]
struct Reading {
    #[csv(rename = "sensor_id")]
    id: u32,
    celsius: f64,
    #[csv(format_with = "format_status")]
    status: Status,
    #[csv(skip)]
    _internal: (),
}

#[derive(Clone, Copy)]
enum Status {
    Ok,
    Drifting,
}

/// `format_with` callbacks take a reference and return the raw field bytes.
/// The signature is fixed by the attribute, hence the reference to a `Copy` type.
#[expect(clippy::trivially_copy_pass_by_ref, reason = "the `format_with` attribute fixes this signature")]
fn format_status(status: &Status) -> Vec<u8> {
    match status {
        Status::Ok => b"ok".to_vec(),
        Status::Drifting => b"drifting".to_vec(),
    }
}

fn from_structs(memory: &GlobalPool) -> Result<(), coseva::Error> {
    println!("== from structs ==");
    let readings = [
        Reading {
            id: 1,
            celsius: 21.5,
            status: Status::Ok,
            _internal: (),
        },
        Reading {
            id: 2,
            celsius: 22.0,
            status: Status::Drifting,
            _internal: (),
        },
    ];

    let mut writer = BytesWriter::<Csv>::new(EmitOptions::new(), memory)?;
    // The header row comes from the field names, so it cannot drift out of
    // sync with the values written after it.
    writer.push_header::<Reading>()?;
    writer.push_encoded_many(readings)?;

    let bytes = writer.finish_vec()?;
    print!("{}", String::from_utf8_lossy(&bytes));
    println!();
    Ok(())
}

/// When a downstream consumer insists on a particular quoting shape.
fn quoting_policies(memory: &GlobalPool) -> Result<(), coseva::Error> {
    println!("== quoting policies ==");
    for (label, quoting) in [
        ("necessary (default)", Quoting::Necessary),
        ("always", Quoting::Always),
        ("non-numeric", Quoting::NonNumeric),
    ] {
        let format = FormatOptions::CSV.quoting(quoting);
        let mut writer = BytesWriter::with_options(format, EmitOptions::new(), memory)?;
        writer.push(["Boston", "650706", "has, comma"])?;
        let bytes = writer.finish_vec()?;
        print!("  {label:>19}: {}", String::from_utf8_lossy(&bytes));
    }
    println!();
    Ok(())
}

/// One-call helpers, for when the whole document is already in hand.
fn one_call_helpers(memory: &GlobalPool) -> Result<(), Box<dyn Error>> {
    println!("== one-call helpers ==");
    let readings = [
        Reading {
            id: 7,
            celsius: 19.75,
            status: Status::Ok,
            _internal: (),
        },
        Reading {
            id: 8,
            celsius: 24.25,
            status: Status::Ok,
            _internal: (),
        },
    ];

    // `encode_to_vec` writes the header row and every value in a single call.
    let bytes = encode_to_vec(readings, FormatOptions::CSV, EmitOptions::new())?;
    print!("{}", String::from_utf8_lossy(&bytes));

    // A `RecordWriter` when you own the delivery: encode records and route
    // the emitted `BytesView` chunks wherever you want.
    let mut writer = RecordWriter::<Csv>::new(EmitOptions::new(), memory)?;
    let mut chunk = Vec::new();
    for view in writer.push(["chunk", "one"])? {
        let mut view = view?;
        while !view.is_empty() {
            let slice = view.first_slice();
            chunk.extend_from_slice(slice);
            view.advance(slice.len());
        }
    }
    if let Some(mut tail) = writer.finish()? {
        while !tail.is_empty() {
            let slice = tail.first_slice();
            chunk.extend_from_slice(slice);
            tail.advance(slice.len());
        }
    }
    print!("  push chunk: {}", String::from_utf8_lossy(&chunk));
    println!();
    Ok(())
}
