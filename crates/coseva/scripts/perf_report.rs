#!/usr/bin/env -S cargo +nightly-2026-05-30 -Zscript
---
# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

[package]
edition = "2024"

[dependencies]
many_cpus = { version = "2.1", default-features = false }
ohno = { path = "../../ohno", features = ["app-err"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
---
//! Measure instructions and allocations and rebuild `crates/coseva/docs/PERF.md`.
//!
//! # Why this exists in the shape it does
//!
//! The script runs every Callgrind benchmark the report quotes, reads its
//! machine-readable output, and renders the report directly. Every number in
//! the report comes from an instruction or allocation measurement. Missing measurements are hard errors,
//! so a renamed or removed benchmark cannot silently leave a plausible-looking
//! row.
//!
//! # Requirements
//!
//! Valgrind, and a `gungraun-runner` on `PATH` whose version matches the
//! `gungraun` library in `Cargo.lock`.
//!
//! The script itself runs on the nightly toolchain in its first line, but the
//! benchmarks build with the repository's own toolchain, the one a plain
//! `cargo bench` uses. So the report and the hard limits in the benchmark
//! files measure the same compiler.
//!
//! # Usage
//!
//! From anywhere in the repository:
//!
//! ```text
//! crates/coseva/scripts/perf_report.rs
//! crates/coseva/scripts/perf_report.rs --output PATH
//! crates/coseva/scripts/perf_report.rs --allow-dirty
//! ```

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::io::ErrorKind;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::thread::available_parallelism;
use std::{env, fs};

use many_cpus::SystemHardware;
use ohno::{AppError, IntoAppError, bail};
use serde::Deserialize;
use serde_json::{Value, from_str};

#[path = "../benches/documents.rs"]
mod documents;

/// Where [`run_bench`] has metabench write each target's report.
const REPORTS: &str = "target/perf-report/reports";

#[derive(Clone)]
struct Evidence {
    command: String,
    host: Host,
    toolchain: Toolchain,
    source: Source,
}

#[derive(Clone)]
struct Host {
    hostname: String,
    platform: String,
    machine: String,
    cpu_model: String,
    logical_cpus: usize,
    available_parallelism: Option<usize>,
    /// The runtime-selected kernel arm the profiled process reached.
    ///
    /// Rendered only for Callgrind sections when the dispatch benchmark
    /// recorded one. It is not `cpu_model`: the Callgrind benchmarks run under
    /// Valgrind, which emulates the CPU that answers `CPUID`.
    dispatch_arm: Option<String>,
}

#[derive(Clone)]
struct Toolchain {
    version: String,
    rustc: String,
    cargo: String,
    release: String,
    commit_hash: String,
}

#[derive(Clone)]
struct Source {
    revision: String,
    tree_clean: bool,
}

struct Artifact {
    read: ReadSection,
    write: InstructionSection,
    index: InstructionSection,
    allocations: AllocationSection,
}

struct AllocationSection {
    evidence: Evidence,
    counts: Vec<AllocationCount>,
}

struct AllocationCount {
    bench: String,
    identity: String,
    allocations: u64,
    bytes: u64,
}

struct ReadSection {
    evidence: Evidence,
    documents: Vec<Document>,
    counts: Vec<ReadCount>,
}

struct ReadCount {
    bench: String,
    function: String,
    document: String,
    instructions: u64,
}

struct InstructionSection {
    evidence: Evidence,
    counts: Vec<InstructionCount>,
}

struct InstructionCount {
    case: String,
    variant: String,
    instructions: u64,
}

/// A record shape, its prose, and what `csv` calls the same thing.
struct Shape {
    key: &'static str,
    title: &'static str,
    blurb: &'static str,
    /// What `csv` calls the same thing, or `None` when it has no counterpart.
    csv_equivalent: Option<&'static str>,
}

/// Row order in the published tables, and the labels each shape carries.
///
/// Presentation only. No number comes from here. Report generation fails when a
/// listed shape has no matching benchmark measurements.
const SHAPES: &[Shape] = &[
    Shape {
        key: "record",
        title: "`Record`",
        blurb: "borrowed fields backed by the active input or reusable parser scratch, with no per-record allocation",
        csv_equivalent: None,
    },
    Shape {
        key: "text_record",
        title: "`TextRecord`",
        blurb: "an owned record of validated `String` fields",
        csv_equivalent: Some("`StringRecord`"),
    },
    Shape {
        key: "byte_record",
        title: "`ByteRecord`",
        blurb: "an owned record of raw byte fields",
        csv_equivalent: Some("`ByteRecord`"),
    },
    Shape {
        key: "decoded",
        title: "decoded struct",
        blurb: "a typed struct via `#[derive(CsvDecode)]`",
        csv_equivalent: None,
    },
    Shape {
        key: "deserialized",
        title: "deserialized struct",
        blurb: "a typed struct via Serde",
        csv_equivalent: Some("Serde"),
    },
];

/// The readers, in the order they are published.
const FRONT_ENDS: &[(&str, &str)] = &[("slice", "`SliceReader`"), ("io", "`IoReader`"), ("push", "`ByteReader`")];

/// A document's validated nonzero dimensions, read from `benches/documents.rs`.
struct Document {
    name: String,
    bytes: NonZeroU64,
    records: NonZeroU64,
}

fn main() -> ExitCode {
    match run() {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("perf_report: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<String, AppError> {
    let mut destination = None;
    let mut allow_dirty = false;
    let mut arguments = env::args_os().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.to_str() {
            Some("--output") => {
                destination = Some(PathBuf::from(arguments.next().into_app_err("--output needs a path")?));
            }
            Some("--allow-dirty") => allow_dirty = true,
            Some("--help" | "-h") => return Ok(usage()),
            _ => bail!("unrecognised argument `{}`; try --help", argument.to_string_lossy()),
        }
    }

    let crate_root = crate_root()?;
    let workspace_root = crate_root
        .parent()
        .and_then(Path::parent)
        .into_app_err("cannot find the workspace root")?
        .to_path_buf();

    let artifact = collect(&workspace_root, allow_dirty)?;
    let report = render(&artifact)?;

    let destination = destination
        .map(|path| if path.is_absolute() { path } else { workspace_root.join(path) })
        .unwrap_or_else(|| crate_root.join("docs").join("PERF.md"));
    fs::write(&destination, &report).into_app_err_with(|| format!("cannot write {}", destination.display()))?;
    Ok(format!(
        "wrote {} from {} read-matrix cases and the focused benchmarks",
        destination.display(),
        artifact.read.counts.len()
    ))
}

fn usage() -> String {
    "usage: perf_report.rs [--output PATH] [--allow-dirty]\n\
     \n\
     \x20 (no flags)     measure every section from a clean tree, then write PERF.md\n\
     \x20 --output PATH  write the report to a different path\n\
     \x20 --allow-dirty  measure uncommitted changes; the report says so"
        .to_string()
}

fn crate_root() -> Result<PathBuf, AppError> {
    // Derived from the script's own path rather than the working directory, so
    // it can be run from anywhere: the script lives in `<crate>/scripts`.
    let script = PathBuf::from(env::args_os().next().into_app_err("no argv[0]")?);
    let script = script
        .canonicalize()
        .into_app_err_with(|| format!("cannot resolve {}", script.display()))?;
    script
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .into_app_err_with(|| format!("cannot find the crate root from {}", script.display()))
}

/// The Callgrind benchmarks the report reads, with the features each needs.
const BENCHES: &[(&str, &str)] = &[
    ("coseva_dispatch", "std,benchmarking"),
    ("coseva_matrix", "std,derive,serde"),
    ("coseva_matrix_byte_record", "std,derive,serde"),
    ("coseva_matrix_byte_record_io", "std,derive,serde"),
    ("coseva_encode", "std,derive,serde"),
    ("coseva_index", "std,index,derive"),
];

const ALLOCATION_BENCHES: &[(&str, &str)] = &[
    ("coseva_matrix", "std,derive,serde"),
    ("coseva_matrix_byte_record", "std,derive,serde"),
    ("coseva_matrix_byte_record_io", "std,derive,serde"),
    ("coseva_encode", "std,derive,serde,multibyte"),
    ("coseva_index", "std,index,derive,multibyte"),
    ("coseva_parallel_phases", "std,benchmarking,index,parallel"),
];

fn collect(workspace_root: &Path, allow_dirty: bool) -> Result<Artifact, AppError> {
    let dirty = command_output(workspace_root, "git", ["status", "--porcelain=v1", "--untracked-files=all"])?;
    if !dirty.is_empty() && !allow_dirty {
        bail!(
            "refusing to publish a performance report from a dirty tree; \
             commit every change first, or pass --allow-dirty"
        );
    }
    let tree_clean = dirty.is_empty();

    println!("measuring all report sections; this takes several minutes");
    clear_previous_results(workspace_root)?;

    for (bench, features) in BENCHES {
        run_bench(workspace_root, features, bench, "gungraun")?;
    }
    for (bench, features) in ALLOCATION_BENCHES {
        run_bench(workspace_root, features, bench, "allocations")?;
    }

    let gungraun_command = |bench: &str| -> Result<String, AppError> {
        let (_, features) = BENCHES
            .iter()
            .find(|(name, _)| *name == bench)
            .into_app_err_with(|| format!("unknown Callgrind benchmark `{bench}`"))?;
        Ok(format_bench_command(features, bench, "gungraun"))
    };
    let read_command = [
        "coseva_dispatch",
        "coseva_matrix",
        "coseva_matrix_byte_record",
        "coseva_matrix_byte_record_io",
    ]
    .into_iter()
    .map(gungraun_command)
    .collect::<Result<Vec<_>, _>>()?
    .join(" && ");
    let shared = evidence(workspace_root, &read_command, tree_clean)?;

    let alloc_command = ALLOCATION_BENCHES
        .iter()
        .map(|(bench, features)| format_bench_command(features, bench, "allocations"))
        .collect::<Vec<_>>()
        .join(" && ");

    Ok(Artifact {
        read: ReadSection {
            evidence: shared.clone(),
            documents: collect_documents()?,
            counts: collect_matrix(workspace_root)?,
        },
        write: InstructionSection {
            evidence: evidence_with_command(&shared, &gungraun_command("coseva_encode")?),
            counts: collect_callgrind(workspace_root, "coseva_encode", &["encode"])?,
        },
        index: InstructionSection {
            evidence: evidence_with_command(&shared, &gungraun_command("coseva_index")?),
            counts: collect_callgrind(
                workspace_root,
                "coseva_index",
                &["building", "persisting", "seeking", "bound_seeking"],
            )?,
        },
        allocations: AllocationSection {
            evidence: evidence_without_dispatch(&shared, &alloc_command),
            counts: collect_allocations(workspace_root)?,
        },
    })
}

fn run_command<I, S>(root: &Path, program: impl AsRef<OsStr>, arguments: I) -> Result<(), AppError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let program = program.as_ref();
    let status = repository_toolchain(Command::new(program).current_dir(root))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .args(arguments)
        .status()
        .into_app_err_with(|| format!("cannot run {}", program.to_string_lossy()))?;
    if status.success() {
        Ok(())
    } else {
        bail!("{} failed with {status}", program.to_string_lossy())
    }
}

/// Clear the toolchain override that `cargo +nightly` hands its children.
///
/// rustup passes it in `RUSTUP_TOOLCHAIN`, and some wrappers around rustup in a
/// variable of their own that ends the same way. Without it, `cargo` and
/// `rustc` resolve the repository's toolchain rather than the script's.
fn repository_toolchain(command: &mut Command) -> &mut Command {
    for (name, _) in env::vars_os() {
        if name.to_string_lossy().ends_with("RUSTUP_TOOLCHAIN") {
            command.env_remove(name);
        }
    }
    command
}

fn report_name(bench: &str, engine: &str) -> String {
    if engine == "allocations" {
        format!("allocations_{bench}")
    } else {
        bench.to_owned()
    }
}

fn bench_arguments(features: &str, bench: &str, engine: &str, output: OsString) -> Vec<OsString> {
    vec![
        OsString::from("bench"),
        OsString::from("-p"),
        OsString::from("coseva"),
        OsString::from("--features"),
        OsString::from(features),
        OsString::from("--bench"),
        OsString::from(bench),
        OsString::from("--"),
        OsString::from(format!("--{engine}")),
        OsString::from("--no-baseline"),
        OsString::from("--output"),
        output,
    ]
}

fn format_bench_command(features: &str, bench: &str, engine: &str) -> String {
    let output = format!("$PWD/{REPORTS}/{}", report_name(bench, engine));
    let rendered = bench_arguments(features, bench, engine, OsString::from(output))
        .into_iter()
        .map(|arg| {
            let text = arg.to_string_lossy();
            if text.contains('$') {
                format!("\"{text}\"")
            } else {
                text.into_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!("CARGO_TARGET_DIR=\"$PWD/target\" cargo {rendered}")
}

/// Run one benchmark target under the selected metabench engine.
///
/// The report lands in [`REPORTS`] under [`report_name`].
fn run_bench(workspace_root: &Path, features: &str, bench: &str, engine: &str) -> Result<(), AppError> {
    let output = workspace_root.join(REPORTS).join(report_name(bench, engine));
    let arguments = bench_arguments(features, bench, engine, output.into_os_string());
    run_command(workspace_root, "cargo", arguments)
}

fn clear_previous_results(workspace_root: &Path) -> Result<(), AppError> {
    let paths = [REPORTS, "target/perf-report/dispatch-arm.txt"];
    for relative in paths {
        let path = workspace_root.join(relative);
        let result = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match result {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(error).into_app_err_with(|| format!("cannot remove {}", path.display()));
            }
            _ => {}
        }
    }
    Ok(())
}

fn command_output<I, S>(root: &Path, program: impl AsRef<OsStr>, arguments: I) -> Result<String, AppError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let program = program.as_ref();
    let output = repository_toolchain(Command::new(program).current_dir(root))
        .args(arguments)
        .output()
        .into_app_err_with(|| format!("cannot run {}", program.to_string_lossy()))?;
    if !output.status.success() {
        bail!(
            "{} failed: {}",
            program.to_string_lossy(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, AppError> {
    let text = fs::read_to_string(path).into_app_err_with(|| format!("cannot read {}", path.display()))?;
    from_str(&text).into_app_err_with(|| format!("cannot parse {}", path.display()))
}

fn evidence(workspace_root: &Path, command: &str, tree_clean: bool) -> Result<Evidence, AppError> {
    let rustc = command_output(workspace_root, "rustc", ["-Vv"])?;
    let mut values = BTreeMap::new();
    for line in rustc.lines().skip(1) {
        if let Some((key, value)) = line.split_once(": ") {
            values.insert(key.to_string(), value.to_string());
        }
    }
    let hostname = command_output(workspace_root, "uname", ["-n"])?;
    let machine = command_output(workspace_root, "uname", ["-m"])?;
    let platform = command_output(workspace_root, "uname", ["-sr"])?;
    let dispatch_path = workspace_root.join("target/perf-report/dispatch-arm.txt");
    let dispatch_arm = fs::read_to_string(dispatch_path)
        .ok()
        .map(|arm| arm.trim().to_string())
        .filter(|arm| !arm.is_empty());

    Ok(Evidence {
        command: command.to_string(),
        host: Host {
            hostname,
            platform,
            machine,
            cpu_model: cpu_model(),
            logical_cpus: SystemHardware::current().all_processors().len(),
            available_parallelism: available_parallelism().ok().map(usize::from),
            dispatch_arm,
        },
        toolchain: Toolchain {
            version: rustc.lines().next().unwrap_or("unknown").to_string(),
            rustc,
            cargo: command_output(workspace_root, "cargo", ["-V"])?,
            release: values.get("release").cloned().unwrap_or_default(),
            commit_hash: values.get("commit-hash").cloned().unwrap_or_default(),
        },
        source: Source {
            revision: command_output(workspace_root, "git", ["rev-parse", "HEAD"])?,
            tree_clean,
        },
    })
}

fn evidence_with_command(evidence: &Evidence, command: &str) -> Evidence {
    let mut evidence = evidence.clone();
    evidence.command = command.to_string();
    evidence
}

fn evidence_without_dispatch(evidence: &Evidence, command: &str) -> Evidence {
    let mut evidence = evidence_with_command(evidence, command);
    evidence.host.dispatch_arm = None;
    evidence
}

fn cpu_model() -> String {
    fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|text| {
            text.lines()
                .find(|line| line.to_ascii_lowercase().starts_with("model name"))
                .and_then(|line| line.split_once(':'))
                .map(|(_, model)| model.trim().to_string())
        })
        .unwrap_or_else(|| "unknown".to_string())
}

#[derive(Deserialize)]
struct Report {
    entries: Vec<ReportEntry>,
}

#[derive(Deserialize)]
struct ReportEntry {
    identity: String,
    results: BTreeMap<String, EngineResult>,
}

#[derive(Deserialize)]
struct EngineResult {
    #[serde(default)]
    metrics: BTreeMap<String, Metric>,
}

#[derive(Deserialize)]
struct Metric {
    value: Value,
}

fn allocation_counts(report: Report, bench: &str) -> Result<Vec<AllocationCount>, AppError> {
    let mut counts = Vec::new();
    for entry in report.entries {
        let metrics = &entry
            .results
            .get("alloc_tracker")
            .into_app_err_with(|| format!("`{}` has no allocation measurement", entry.identity))?
            .metrics;
        let count = |name| {
            metrics
                .get(name)
                .and_then(|metric| metric.value.as_u64())
                .into_app_err_with(|| format!("`{}` has no valid `{name}` measurement", entry.identity))
        };
        counts.push(AllocationCount {
            bench: bench.to_owned(),
            allocations: count("Allocations")?,
            bytes: count("Allocated bytes")?,
            identity: entry.identity,
        });
    }
    if counts.is_empty() {
        bail!("no allocation benchmark results found");
    }
    Ok(counts)
}

fn include_allocation(bench: &str, identity: &str) -> bool {
    match bench {
        "coseva_encode" => {
            identity.ends_with("/rows_1000")
                || ["activated/policy_nulls/", "activated/policy_multibyte/"]
                    .iter()
                    .any(|prefix| identity.starts_with(prefix))
        }
        "coseva_parallel_phases" => ["boundaries", "index_hash", "index_stitch"]
            .iter()
            .any(|phase| identity.starts_with(&format!("parallel_phases/{phase}/"))),
        _ => true,
    }
}

fn collect_allocations(workspace_root: &Path) -> Result<Vec<AllocationCount>, AppError> {
    let mut counts = Vec::new();
    for (bench, _) in ALLOCATION_BENCHES {
        let path = workspace_root.join(REPORTS).join(format!("allocations_{bench}.json"));
        let measured = allocation_counts(read_json(&path)?, bench)?;
        counts.extend(measured.into_iter().filter(|count| include_allocation(bench, &count.identity)));
    }
    counts.sort_by(|left, right| left.identity.cmp(&right.identity));
    Ok(counts)
}

/// Every Callgrind instruction count in the named report, by identity.
fn identity_counts(workspace_root: &Path, report: &str) -> Result<BTreeMap<String, u64>, AppError> {
    let path = workspace_root.join(REPORTS).join(format!("{report}.json"));
    let report: Report = read_json(&path)?;
    let mut results = BTreeMap::new();
    for entry in report.entries {
        let Some(callgrind) = entry.results.get("gungraun.callgrind") else {
            continue;
        };
        let instructions = callgrind
            .metrics
            .get("Ir")
            .and_then(|metric| metric.value.as_u64())
            .into_app_err_with(|| format!("`{}` in {} has no Ir count", entry.identity, path.display()))?;
        results.insert(entry.identity, instructions);
    }
    Ok(results)
}

/// Every Callgrind instruction count in `bench`'s report, split by identity.
///
/// Identities are `group/name/case`; a benchmark without a `#[bench::...]`
/// case has no third segment and cannot appear in these tables.
fn instruction_counts(workspace_root: &Path, bench: &str) -> Result<Vec<(String, String, String, u64)>, AppError> {
    let mut results = Vec::new();
    for (identity, instructions) in identity_counts(workspace_root, bench)? {
        let mut segments = identity.splitn(3, '/');
        let (Some(group), Some(name), Some(case)) = (segments.next(), segments.next(), segments.next()) else {
            bail!("invalid benchmark identity `{identity}`");
        };
        results.push((group.to_string(), name.to_string(), case.to_string(), instructions));
    }
    results.sort();
    Ok(results)
}

fn collect_callgrind(workspace_root: &Path, bench: &str, groups: &[&str]) -> Result<Vec<InstructionCount>, AppError> {
    Ok(instruction_counts(workspace_root, bench)?
        .into_iter()
        .filter(|(group, ..)| groups.contains(&group.as_str()))
        .map(|(_, case, variant, instructions)| InstructionCount {
            case,
            variant,
            instructions,
        })
        .collect())
}

fn collect_matrix(workspace_root: &Path) -> Result<Vec<ReadCount>, AppError> {
    let benches = [
        ("coseva_matrix", "matrix", 0_u8),
        ("coseva_matrix_byte_record", "matrix_byte_record", 1),
        ("coseva_matrix_byte_record_io", "matrix_byte_record_io", 2),
    ];
    let mut results = Vec::new();
    for (bench, expected_group, filter) in benches {
        for (group, function, document, instructions) in instruction_counts(workspace_root, bench)? {
            let include = group == expected_group
                && match filter {
                    0 => !function.starts_with("byte_record_"),
                    1 => matches!(function.as_str(), "byte_record_slice" | "byte_record_push"),
                    _ => matches!(function.as_str(), "byte_record_io" | "byte_record_csv"),
                };
            if include {
                results.push(ReadCount {
                    bench: bench.to_string(),
                    function,
                    document,
                    instructions,
                });
            }
        }
    }
    if results.is_empty() {
        bail!("no read-matrix benchmark results found");
    }
    Ok(results)
}

fn collect_documents() -> Result<Vec<Document>, AppError> {
    let documents = documents::DOCUMENTS
        .iter()
        .map(|document| document_dimensions(document.name, document.bytes.len() as u64, document.records as u64))
        .collect::<Result<Vec<_>, AppError>>()?;
    if documents.is_empty() {
        bail!("benches/documents.rs produced no documents");
    }
    Ok(documents)
}

fn document_dimensions(name: &str, bytes: u64, records: u64) -> Result<Document, AppError> {
    let (Some(bytes), Some(records)) = (NonZeroU64::new(bytes), NonZeroU64::new(records)) else {
        bail!("document `{name}` must have positive byte and record counts");
    };
    Ok(Document {
        name: name.to_string(),
        bytes,
        records,
    })
}

/// Instructions per record.
fn per_record(instructions: u64, records: NonZeroU64) -> f64 {
    instructions as f64 / records.get() as f64
}

type ReadIndex<'a> = BTreeMap<(&'a str, &'a str), (&'a str, u64)>;

/// Look a case up with its source benchmark binary, failing rather than printing a placeholder.
fn measurement<'a>(counts: &ReadIndex<'a>, function: &str, document: &Document) -> Result<(&'a str, f64), AppError> {
    counts
        .get(&(function, document.name.as_str()))
        .map(|(bench, instructions)| (*bench, per_record(*instructions, document.records)))
        .into_app_err_with(|| {
            format!(
                "no measurement for `{function}` on `{}`; the report is incomplete, \
                 so none was written",
                document.name
            )
        })
}

/// Look a case up, failing rather than printing a placeholder.
fn count(counts: &ReadIndex<'_>, function: &str, document: &Document) -> Result<f64, AppError> {
    Ok(measurement(counts, function, document)?.1)
}

/// Best coseva front end for `shape` measured in the same benchmark binary as `target_bench`.
fn best_same_binary(counts: &ReadIndex<'_>, shape: &str, target_bench: &str, document: &Document) -> Result<(&'static str, f64), AppError> {
    let mut best: Option<(&'static str, f64)> = None;
    for (front_end, label) in FRONT_ENDS {
        let function = format!("{shape}_{front_end}");
        let (bench, value) = measurement(counts, &function, document)?;
        if bench == target_bench && best.is_none_or(|(_, least)| value < least) {
            best = Some((*label, value));
        }
    }
    best.into_app_err_with(|| {
        format!(
            "no same-binary coseva measurement for `{shape}` in `{target_bench}` on `{}`",
            document.name
        )
    })
}

fn render(artifact: &Artifact) -> Result<String, AppError> {
    let mut out = String::new();
    let documents = &artifact.read.documents;
    let counts: ReadIndex<'_> = artifact
        .read
        .counts
        .iter()
        .map(|count| {
            (
                (count.function.as_str(), count.document.as_str()),
                (count.bench.as_str(), count.instructions),
            )
        })
        .collect();

    writeln!(out, "# What coseva costs\n").unwrap();
    writeln!(
        out,
        "Generated directly from the benchmark suite by `scripts/perf_report.rs`.\n\
         Do not edit by hand.\n"
    )
    .unwrap();

    render_preamble(&mut out);
    render_evidence(&mut out, &artifact.read.evidence);
    render_documents(&mut out, documents);

    writeln!(out, "## The matrix\n").unwrap();
    writeln!(
        out,
        "Instructions per record; lower is better. Each document is a different file\n\
         shape, so compare down a column and not across a row. A `wide` record has 128\n\
         columns and a `metrics` record has five, and no ratio between those two means\n\
         anything.\n"
    )
    .unwrap();

    for shape in SHAPES {
        render_shape(&mut out, shape, documents, &counts)?;
    }

    render_capability(&mut out, documents, &counts)?;
    render_mechanisms(&mut out, documents, &counts)?;
    render_write(&mut out, &artifact.write)?;
    render_index(&mut out, &artifact.index)?;
    render_allocations(&mut out, &artifact.allocations);
    render_scaling_procedures(&mut out);
    render_tuning_procedure(&mut out);
    render_caveats(&mut out);
    Ok(out)
}

fn render_allocations(out: &mut String, section: &AllocationSection) {
    writeln!(out, "## Heap allocations\n").unwrap();
    render_evidence(out, &section.evidence);
    writeln!(
        out,
        "Counts cover one complete benchmark invocation, not one record. \
         Setup and teardown run outside the measured region. Reallocations count as allocations. \
         Write cases emit 1,000 records. Parallel rows measure serial phases, \
         because worker allocation counts vary with scheduling. \
         Each input and operation appears in the case name.\n"
    )
    .unwrap();
    for (title, benches) in [
        (
            "Reading",
            &["coseva_matrix", "coseva_matrix_byte_record", "coseva_matrix_byte_record_io"][..],
        ),
        ("Writing", &["coseva_encode"][..]),
        ("Indexing and parallel parsing", &["coseva_index", "coseva_parallel_phases"][..]),
    ] {
        writeln!(out, "### {title}\n\n| Case | Allocations | Allocated bytes |\n|---|---:|---:|").unwrap();
        for count in &section.counts {
            if benches.contains(&count.bench.as_str()) {
                writeln!(out, "| `{}` | {} | {} |", count.identity, count.allocations, count.bytes).unwrap();
            }
        }
        writeln!(out).unwrap();
    }
}

fn render_preamble(out: &mut String) {
    writeln!(out, "## Read instruction counts\n").unwrap();
    writeln!(
        out,
        "Callgrind instruction counts: instructions retired reading a whole document,\n\
         divided by the number of records in it. They are reproducible to the\n\
         instruction, which is what makes a 2% difference meaningful rather than noise.\n"
    )
    .unwrap();
    writeln!(
        out,
        "They are not times. Instruction counts do not model cache misses, branch\n\
         misprediction or memory bandwidth, and a document large enough to fall out of L2\n\
         is not modelled well by any of them. Read them as a strong signal about how much\n\
         work is done and a weak one about how long it takes.\n"
    )
    .unwrap();
    writeln!(
        out,
        "Both crates get an 8 KiB buffer and are asked to resolve headers, so no\n\
         comparison here is secretly a comparison of buffer sizes or header settings.\n\
         Each benchmark family asserts a lightweight generator-derived expectation in\n\
         untimed teardown: the original record loops assert aggregate decoded field byte\n\
         length, the single-column typed loops assert the aggregate parsed `value` sum,\n\
         and the multifield loops assert record count plus a content-sensitive checksum.\n\
         The first two aggregate checks catch missing columns and length- or\n\
         sum-changing unescape failures, though they can miss same-length textual\n\
         substitutions or offsetting numeric errors; `tests/benchmark_parity.rs` runs\n\
         those parity checks and record-count assertions without Valgrind.\n"
    )
    .unwrap();
}

fn render_evidence(out: &mut String, evidence: &Evidence) {
    let rustc = if evidence.toolchain.version.is_empty() {
        evidence.toolchain.rustc.lines().next().unwrap_or("unknown")
    } else {
        &evidence.toolchain.version
    };
    let release = if evidence.toolchain.release.is_empty() {
        rustc
    } else {
        &evidence.toolchain.release
    };
    let commit = if evidence.toolchain.commit_hash.is_empty() {
        ""
    } else {
        &evidence.toolchain.commit_hash
    };
    let host_detail = [evidence.host.platform.as_str(), evidence.host.machine.as_str()]
        .into_iter()
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(out, "**Current rerun command and recorded provenance**\n").unwrap();
    writeln!(out, "- Rerun current suite: `{}`", evidence.command).unwrap();
    writeln!(
        out,
        "- Recorded host: `{}`: {}, {} logical CPUs{}{}{}",
        evidence.host.hostname,
        evidence.host.cpu_model,
        evidence.host.logical_cpus,
        evidence
            .host
            .available_parallelism
            .map_or_else(String::new, |cpus| format!(", {cpus} available parallelism")),
        if host_detail.is_empty() {
            String::new()
        } else {
            format!(", {host_detail}")
        },
        evidence
            .host
            .dispatch_arm
            .as_deref()
            .filter(|arm| *arm != "unrecorded")
            .map_or_else(String::new, |arm| format!(
                ", dispatched kernels: {arm} (as the Callgrind profiler emulated them, not as this host reports them)"
            ))
    )
    .unwrap();
    writeln!(
        out,
        "- Recorded Rust toolchain: `{release}`{}; `{}`",
        if commit.is_empty() {
            String::new()
        } else {
            format!(" (`{commit}`)")
        },
        evidence.toolchain.cargo
    )
    .unwrap();
    if evidence.source.tree_clean {
        writeln!(out, "- Recorded source: clean tree at revision `{}`\n", evidence.source.revision).unwrap();
    } else {
        writeln!(
            out,
            "- Recorded source: revision `{}` plus uncommitted changes (uncommitted changes were not captured in this revision hash)\n",
            evidence.source.revision
        )
        .unwrap();
    }
}

fn render_documents(out: &mut String, documents: &[Document]) {
    writeln!(out, "## The documents\n").unwrap();
    writeln!(
        out,
        "Generated from a fixed seed by `benches/documents.rs`, not scraped from\n\
         anywhere, and none of them is a real file. The shapes are drawn from what CSV\n\
         producers actually emit; read a row as \"a file like this\", not as a measurement\n\
         of any particular document.\n"
    )
    .unwrap();
    writeln!(out, "| Document | Bytes | Records | Bytes/record | What it stresses |").unwrap();
    writeln!(out, "|---|---:|---:|---:|---|").unwrap();
    for document in documents {
        let stresses = match document.name.as_str() {
            "metrics" => "5 narrow numeric columns; per-record overhead",
            "wide" => "128 columns; per-column cost",
            "quoted" => "embedded delimiters and newlines; the quoted path",
            "prose" => "a long free-text column; large-field copying",
            "spreadsheet" => "CRLF, a UTF-8 BOM, quoted text; what a spreadsheet emits",
            _ => "see `benches/documents.rs`",
        };
        writeln!(
            out,
            "| `{}` | {} | {} | {} | {stresses} |",
            document.name,
            thousands(document.bytes.get()),
            thousands(document.records.get()),
            document.bytes.get() / document.records.get()
        )
        .unwrap();
    }
    writeln!(out).unwrap();
}

fn header_row(out: &mut String, first: &str, documents: &[Document]) {
    write!(out, "| {first} | Benchmark |").unwrap();
    for document in documents {
        write!(out, " `{}` |", document.name).unwrap();
    }
    writeln!(out).unwrap();
    write!(out, "|---|---|").unwrap();
    for _ in documents {
        write!(out, "---:|").unwrap();
    }
    writeln!(out).unwrap();
}

fn row_bench<'a>(counts: &ReadIndex<'a>, function: &str, documents: &[Document]) -> Result<&'a str, AppError> {
    let mut expected: Option<&'a str> = None;
    for document in documents {
        let (bench, _) = measurement(counts, function, document)?;
        if let Some(previous) = expected {
            if previous != bench {
                bail!(
                    "benchmark provenance mismatch for `{function}` on `{}`: `{bench}` vs `{previous}`",
                    document.name
                );
            }
        } else {
            expected = Some(bench);
        }
    }
    expected.into_app_err_with(|| format!("no documents available for `{function}`"))
}

fn render_shape(out: &mut String, shape: &Shape, documents: &[Document], counts: &ReadIndex<'_>) -> Result<(), AppError> {
    writeln!(out, "### {}: {}\n", shape.title, shape.blurb).unwrap();
    header_row(out, "Front end", documents);

    let mut row_benches = Vec::with_capacity(FRONT_ENDS.len());
    for (front_end, label) in FRONT_ENDS {
        let function = format!("{}_{front_end}", shape.key);
        let bench = row_bench(counts, &function, documents)?;
        row_benches.push(bench);
        write!(out, "| {label} | `{bench}` |").unwrap();
        for document in documents {
            write!(out, " {:.0} |", count(counts, &function, document)?).unwrap();
        }
        writeln!(out).unwrap();
    }

    let Some(equivalent) = shape.csv_equivalent else {
        write!(out, "| `csv` | — |").unwrap();
        for _ in documents {
            write!(out, " no counterpart |").unwrap();
        }
        writeln!(out, "\n").unwrap();
        writeln!(
            out,
            "`csv` cannot express this shape at all, so there is no comparison to draw. The\n\
             row is published because the capability is itself a result, not because it won\n\
             anything.\n"
        )
        .unwrap();
        return Ok(());
    };

    let csv_function = format!("{}_csv", shape.key);
    let csv_bench = row_bench(counts, &csv_function, documents)?;
    write!(out, "| `csv` ({equivalent}) | `{csv_bench}` |").unwrap();
    let mut csv_values = Vec::with_capacity(documents.len());
    for document in documents {
        let value = count(counts, &csv_function, document)?;
        csv_values.push(value);
        write!(out, " {value:.0} |").unwrap();
    }
    writeln!(out).unwrap();

    // Compare only coseva rows measured in the same binary as `csv`.
    write!(out, "| **best same-binary coseva vs `csv`, instructions** | `{csv_bench}` |").unwrap();
    for (index, document) in documents.iter().enumerate() {
        let (_, best) = best_same_binary(counts, shape.key, csv_bench, document)?;
        write!(out, " {} |", ratio(best, csv_values[index])?).unwrap();
    }
    writeln!(out, "\n").unwrap();

    if row_benches.iter().any(|bench| *bench != csv_bench) {
        writeln!(
            out,
            "Rows measured outside `{csv_bench}` are standalone observations and do not enter\n\
             the same-binary ratio against `csv`.\n"
        )
        .unwrap();
    }
    Ok(())
}

/// A difference in instruction count, phrased so the direction cannot be
/// misread.
fn percent_change(value: f64, baseline: f64) -> Result<f64, AppError> {
    let percent = (value - baseline) / baseline * 100.0;
    if baseline <= 0.0 || !baseline.is_finite() || !percent.is_finite() {
        bail!("invalid percentage comparison: {value} against {baseline}");
    }
    Ok(percent)
}

fn ratio(coseva: f64, csv: f64) -> Result<String, AppError> {
    let percent = percent_change(coseva, csv)?;
    Ok(if percent <= -0.5 {
        format!("**{:.0}% fewer**", -percent)
    } else if percent >= 0.5 {
        format!("{percent:.0}% more")
    } else {
        "even".to_string()
    })
}

fn render_capability(out: &mut String, documents: &[Document], counts: &ReadIndex<'_>) -> Result<(), AppError> {
    writeln!(out, "## Paths the `csv` crate cannot express\n").unwrap();
    writeln!(
        out,
        "Two of the five shapes have no counterpart in `csv`: it has no borrowed record\n\
         form, and no typed decoding of its own beyond Serde. Those are reasons to reach\n\
         for this crate that a head-to-head instruction count cannot show, so what they\n\
         cost relative to the shapes that *do* have a counterpart is worth stating\n\
         directly.\n"
    )
    .unwrap();
    writeln!(
        out,
        "Instructions per record on `SliceReader`, all five shapes side by side (rows\n\
         from different benchmark binaries are standalone observations, not direct\n\
         ratios):\n"
    )
    .unwrap();

    header_row(out, "Shape", documents);
    for shape in SHAPES {
        let function = format!("{}_slice", shape.key);
        let bench = row_bench(counts, &function, documents)?;
        let marker = if shape.csv_equivalent.is_none() { " (coseva only)" } else { "" };
        write!(out, "| {}{marker} | `{bench}` |", shape.title).unwrap();
        for document in documents {
            write!(out, " {:.0} |", count(counts, &function, document)?).unwrap();
        }
        writeln!(out).unwrap();
    }
    writeln!(out).unwrap();
    Ok(())
}

/// Explain where the differences come from.
///
/// A ratio nobody can account for reads as a broken benchmark, and on this
/// corpus one of them is nearly fivefold. Each mechanism below was read off a
/// profile, and every figure that supports it is computed from same-binary rows
/// in the tables above, so the prose cannot drift from the numbers it explains.
fn render_mechanisms(out: &mut String, documents: &[Document], counts: &ReadIndex<'_>) -> Result<(), AppError> {
    let document = |name: &str| {
        documents
            .iter()
            .find(|document| document.name == name)
            .into_app_err_with(|| format!("no `{name}` document"))
    };
    let same_binary_pair = |shape: &str, document: &Document| -> Result<(&'static str, f64, f64), AppError> {
        let (csv_bench, csv) = measurement(counts, &format!("{shape}_csv"), document)?;
        let (label, best) = best_same_binary(counts, shape, csv_bench, document)?;
        Ok((label, best, csv))
    };
    let saving = |shape: &str, document: &Document| -> Result<f64, AppError> {
        let (_, best, csv) = same_binary_pair(shape, document)?;
        Ok(-percent_change(best, csv)?)
    };

    writeln!(out, "## Where the differences come from\n").unwrap();
    writeln!(
        out,
        "The spread across documents is wide enough to be worth accounting for. Each\n\
         mechanism below was read off a Callgrind profile; every ratio compares rows\n\
         measured in the same benchmark binary from the tables above.\n"
    )
    .unwrap();

    let prose = document("prose")?;
    let per_byte = |instructions: f64| instructions * prose.records.get() as f64 / prose.bytes.get() as f64;
    let (prose_byte_label, prose_byte_best, prose_byte_csv) = same_binary_pair("byte_record", prose)?;
    writeln!(
        out,
        "**Long fields are where the gap is largest.** On `prose`, whose free-text column\n\
         runs to a few hundred bytes, `csv` spends almost all of its instructions inside\n\
         `csv_core`'s reader, which advances one byte at a time through a state machine.\n\
         Reading a `ByteRecord` there costs `csv` {:.1} instructions per input byte, against\n\
         {:.1} for the matched same-binary coseva front end ({prose_byte_label}). This crate\n\
         locates the closing quote with a vector search and copies the field with one\n\
         `memcpy`. The longer the fields, the further those two diverge; a document of\n\
         short fields would not show it.\n",
        per_byte(prose_byte_csv),
        per_byte(prose_byte_best),
    )
    .unwrap();

    let mut narrowest: Option<(&Document, f64)> = None;
    for document in documents {
        let value = saving("byte_record", document)?;
        if narrowest.is_none_or(|(_, least)| value < least) {
            narrowest = Some((document, value));
        }
    }
    let (narrowest, byte_saving) = narrowest.into_app_err("no documents were measured")?;
    writeln!(
        out,
        "**The gap is narrowest on `{}`.** There the matched same-binary coseva front end\n\
         reads a `ByteRecord` in {byte_saving:.0}% fewer instructions than `csv`, and a\n\
         `TextRecord` in {:.0}% fewer. On `prose` the same figures are {:.0}% and {:.0}%.\n",
        narrowest.name,
        saving("text_record", narrowest)?,
        saving("byte_record", prose)?,
        saving("text_record", prose)?,
    )
    .unwrap();

    let mut further = Vec::new();
    for document in documents {
        let record = saving("byte_record", document)?.max(saving("text_record", document)?);
        if saving("deserialized", document)? > record {
            further.push(format!("`{}`", document.name));
        }
    }
    writeln!(
        out,
        "**The typed rows diverge for a different reason.** `csv` has no typed decoding of\n\
         its own, so its Serde path assembles a record first and deserializes out of it;\n\
         this crate decodes from the parsed field spans without materialising the record\n\
         in between. That is a structural difference rather than a faster loop. The\n\
         deserialized rows save more against `csv` than either record row does on {} of\n\
         the {} documents{}.\n",
        further.len(),
        documents.len(),
        if further.is_empty() {
            String::new()
        } else {
            format!(": {}", further.join(", "))
        },
    )
    .unwrap();

    let wide = document("wide")?;
    let metrics = document("metrics")?;
    let (wide_rec_bench, wide_rec) = measurement(counts, "record_slice", wide)?;
    let (wide_text_bench, wide_text) = measurement(counts, "text_record_slice", wide)?;
    let (metrics_rec_bench, metrics_rec) = measurement(counts, "record_slice", metrics)?;
    let (metrics_text_bench, metrics_text) = measurement(counts, "text_record_slice", metrics)?;
    if wide_rec_bench != wide_text_bench || metrics_rec_bench != metrics_text_bench {
        bail!("borrowed vs owned text comparison requires same-binary measurements");
    }
    writeln!(
        out,
        "**Borrowing is worth more the wider the record.** `Record` hands back borrowed\n\
         fields backed by the active input buffer or reusable parser scratch (for\n\
         unescaped quoted fields and records spanning refills), whereas `TextRecord`\n\
         validates UTF-8 and copies every field into owned `String` storage. Within\n\
         `{wide_rec_bench}` on `SliceReader`, a `wide` `Record` costs {wide_rec:.0}\n\
         instructions against {wide_text:.0} for a `TextRecord`; on `metrics` the figures\n\
         are {metrics_rec:.0} and {metrics_text:.0}. (`ByteRecord` slice counts are\n\
         measured in a separate benchmark binary and are reported as standalone\n\
         observations rather than directly ratioed against `Record`.) Each `Record` stays\n\
         valid while its `Line` is alive across `SliceReader`, `IoReader` (backed by its\n\
         refill window), and `ByteReader`.\n",
    )
    .unwrap();
    let raw = |function: &str| {
        counts
            .get(&(function, metrics.name.as_str()))
            .copied()
            .into_app_err_with(|| format!("no measurement for `{function}` on `metrics`"))
    };
    let (io_bench, io) = raw("record_io")?;
    let (push_bench, push) = raw("record_push")?;
    if io_bench != push_bench {
        bail!("`record_io` and `record_push` must come from the same binary for comparison");
    }
    let comparison = if io > push {
        format!(
            "costs {} instructions against {} for `ByteReader`, about {:.0} more per\n\
             record",
            thousands(io),
            thousands(push),
            per_record(io.abs_diff(push), metrics.records)
        )
    } else {
        format!(
            "costs {} instructions against {} for `ByteReader`, about {:.0} fewer per\n\
             record",
            thousands(io),
            thousands(push),
            per_record(io.abs_diff(push), metrics.records)
        )
    };
    let mut cheaper_io = Vec::new();
    for name in ["prose", "wide"] {
        let document = document(name)?;
        let (doc_io_bench, doc_io) = measurement(counts, "record_io", document)?;
        let (doc_push_bench, doc_push) = measurement(counts, "record_push", document)?;
        if doc_io_bench == doc_push_bench && doc_io < doc_push {
            cheaper_io.push(format!("`{name}`"));
        }
    }
    writeln!(
        out,
        "`IoReader` and `ByteReader` run the same parse; they differ in how input\n\
         reaches it. The copy into the `IoReader` read buffer costs about 0.1\n\
         instructions per byte, and the rest of the difference is per-record\n\
         bookkeeping in `next_line`. On `metrics`, the `IoReader` record case\n\
         {comparison}.{}\n",
        if cheaper_io.is_empty() {
            String::new()
        } else {
            format!(
                " On {}, `IoReader` is the cheaper reader, because\n\
                 `ByteReader` pays to carry records across its 8 KiB chunks.",
                cheaper_io.join(" and ")
            )
        }
    )
    .unwrap();
    Ok(())
}

fn instruction_map(section: &InstructionSection) -> BTreeMap<(&str, &str), u64> {
    section
        .counts
        .iter()
        .map(|count| ((count.case.as_str(), count.variant.as_str()), count.instructions))
        .collect()
}

fn instruction(counts: &BTreeMap<(&str, &str), u64>, case: &str, variant: &str) -> Result<u64, AppError> {
    counts
        .get(&(case, variant))
        .copied()
        .into_app_err_with(|| format!("no instruction measurement for `{case}.{variant}`"))
}

fn marginal(counts: &BTreeMap<(&str, &str), u64>, case: &str) -> Result<f64, AppError> {
    let low = instruction(counts, case, "rows_100")?;
    let high = instruction(counts, case, "rows_1000")?;
    marginal_delta(low, high, case)
}

fn marginal_delta(low: u64, high: u64, case: &str) -> Result<f64, AppError> {
    high.checked_sub(low)
        .map(|delta| delta as f64 / 900.0)
        .into_app_err_with(|| format!("instruction count decreased with more rows in `{case}`: {low} to {high}"))
}

fn render_write(out: &mut String, section: &InstructionSection) -> Result<(), AppError> {
    writeln!(out, "## Write instruction counts\n").unwrap();
    writeln!(
        out,
        "Marginal Callgrind instructions per record, computed as\n\
         `(rows_1000 - rows_100) / 900`; lower is better. The sinks are in memory, so\n\
         this isolates CSV emission rather than filesystem throughput.\n"
    )
    .unwrap();
    render_evidence(out, &section.evidence);
    let counts = instruction_map(section);
    let cases = [
        ("vec", "`BytesWriter`, borrowed slices"),
        ("push", "`RecordWriter`, borrowed slices"),
        ("io", "`IoWriter`, borrowed slices"),
        ("csv_writer", "`csv::Writer`, borrowed slices"),
        ("vec_encode", "`CsvEncode` struct"),
        ("vec_serialize", "coseva Serde struct"),
        ("vec_encode_dynamic", "`CsvEncode` struct, `Dynamic` dialect"),
        ("vec_serialize_dynamic", "coseva Serde struct, `Dynamic` dialect"),
        ("csv_serialize", "`csv` Serde struct"),
    ];
    writeln!(out, "| Path | Instructions/record |").unwrap();
    writeln!(out, "|---|---:|").unwrap();
    for (case, label) in cases {
        writeln!(out, "| {label} | {:.0} |", marginal(&counts, case)?).unwrap();
    }
    let vec = marginal(&counts, "vec")?;
    let csv = marginal(&counts, "csv_writer")?;
    writeln!(
        out,
        "\nFor pre-split borrowed fields, `BytesWriter` against `csv::Writer` on this corpus\n\
         runs {} instructions. Typed rows include field formatting and dispatch as well\n\
         as CSV framing.\n",
        match ratio(vec, csv)?.as_str() {
            "even" => "about the same number of".to_string(),
            other => other.to_string(),
        }
    )
    .unwrap();
    writeln!(
        out,
        "The `Dynamic` rows write the same structs through `BytesWriter<Dynamic>` built\n\
         from `FormatOptions::CSV`, so the dialect is a runtime value instead of a type.\n\
         Against the static rows, the `CsvEncode` struct costs {} per record and the Serde\n\
         struct {}.\n",
        relative(marginal(&counts, "vec_encode_dynamic")?, marginal(&counts, "vec_encode")?)?,
        relative(marginal(&counts, "vec_serialize_dynamic")?, marginal(&counts, "vec_serialize")?)?,
    )
    .unwrap();
    Ok(())
}

/// A percentage difference from a baseline in plain words.
fn relative(value: f64, baseline: f64) -> Result<String, AppError> {
    let percent = percent_change(value, baseline)?;
    Ok(if percent >= 0.05 {
        format!("{percent:.1}% more")
    } else if percent <= -0.05 {
        format!("{:.1}% less", -percent)
    } else {
        "the same".to_string()
    })
}

fn render_index(out: &mut String, section: &InstructionSection) -> Result<(), AppError> {
    writeln!(out, "## Index build, persistence, and seek\n").unwrap();
    writeln!(
        out,
        "Callgrind instructions. Build and persistence rows use the same marginal\n\
         calculation as writing, over an index of the same corpus held in memory;\n\
         seek rows are the fixed cost of resolving and reading one record.\n"
    )
    .unwrap();
    render_evidence(out, &section.evidence);
    let counts = instruction_map(section);
    writeln!(out, "| Path | Instructions/record |").unwrap();
    writeln!(out, "|---|---:|").unwrap();
    for (case, label) in [
        ("build", "in-memory `CsvIndex::build`"),
        ("create", "streaming `coseva::index::create`"),
        ("generate", "encode and index with `coseva::index::generate`"),
        ("save_to", "persist with `CsvIndex::save_to` into a `Vec`"),
        ("load_from", "load with `CsvIndex::load_from` over a `Cursor`"),
    ] {
        writeln!(out, "| {label} | {:.0} |", marginal(&counts, case)?).unwrap();
    }
    writeln!(out, "\n| Seek path | First | Middle | Last |\n|---|---:|---:|---:|").unwrap();
    for (case, label) in [("seek", "validated in-memory index"), ("reader_seek", "streamed index reader")] {
        writeln!(
            out,
            "| {label} | {} | {} | {} |",
            thousands(instruction(&counts, case, "at_first")?),
            thousands(instruction(&counts, case, "at_middle")?),
            thousands(instruction(&counts, case, "at_last")?),
        )
        .unwrap();
    }
    writeln!(out, "\n| Source rows | Plain seek | Bound seek |\n|---:|---:|---:|").unwrap();
    for rows in [1, 10, 100, 1000] {
        let variant = format!("rows_{rows}");
        writeln!(
            out,
            "| {rows} | {} | {} |",
            thousands(instruction(&counts, "seek_by_size", &variant)?),
            thousands(instruction(&counts, "bound_seek", &variant)?),
        )
        .unwrap();
    }
    writeln!(
        out,
        "\nBinding pays source validation once: plain seek grows with source size, while a\n\
         bound seek stays approximately constant.\n"
    )
    .unwrap();
    Ok(())
}

fn render_scaling_procedures(out: &mut String) {
    out.push_str(
        r#"## Large-input and parallel benchmarks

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

"#,
    );
}

fn render_tuning_procedure(out: &mut String) {
    out.push_str(
        r#"## Threshold sweeps and native ARM measurements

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

"#,
    );
}

fn render_caveats(out: &mut String) {
    writeln!(out, "## How to read the measurements\n").unwrap();
    writeln!(
        out,
        "- Instruction tables report Callgrind counts, not elapsed time.\n\
         - Allocation tables report allocation events and requested heap bytes.\n\
         - Every corpus is synthetic. Measure your own data when its shape differs.\n\
         - Instruction counts from different benchmark binaries are not comparable to each\n\
         \x20 other; the optimizer's inlining decisions inside a measured loop depend on the\n\
         \x20 rest of the binary. Every ratio quoted anywhere in this crate is between rows\n\
         \x20 measured in one binary.\n\
         - Source comments justifying an `#[inline]` with a percentage record what removing\n\
         \x20 it measured at the time. They are observations, not enforced properties: a\n\
         \x20 measurement can only see the code as written, never the counterfactual.\n"
    )
    .unwrap();
    writeln!(
        out,
        "Each section records the current rerun command alongside the host, toolchain,\n\
         base revision, and tree state captured when the report was generated. Generation\n\
         refuses a dirty tree unless `--allow-dirty` is passed; when a dirty tree is\n\
         allowed, every section notes that uncommitted changes were not captured in the\n\
         revision hash. Generation clears prior benchmark output first, so a missing\n\
         benchmark fails rather than reusing stale data or printing a placeholder."
    )
    .unwrap();
}

/// Group digits so a six-figure byte count is readable.
fn thousands(value: u64) -> String {
    let value = value.to_string();
    let mut out = String::with_capacity(value.len() + value.len() / 3);
    for (index, digit) in value.chars().enumerate() {
        if index > 0 && (value.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::{from_value, json};

    use super::*;

    #[test]
    fn allocation_measurements_require_both_counts_and_keep_zero() {
        let report = |metrics| {
            from_value(json!({
                "entries": [{
                    "identity": "matrix/record_slice/metrics",
                    "results": { "alloc_tracker": { "metrics": metrics } }
                }]
            }))
            .unwrap()
        };
        let counts = allocation_counts(
            report(json!({
                "Allocations": { "value": 0 },
                "Allocated bytes": { "value": 0 }
            })),
            "coseva_matrix",
        )
        .unwrap();
        assert_eq!((counts[0].allocations, counts[0].bytes), (0, 0));
        for metrics in [
            json!({}),
            json!({ "Allocations": { "value": 0 } }),
            json!({
                "Allocations": { "value": -1 },
                "Allocated bytes": { "value": 0 }
            }),
        ] {
            assert!(allocation_counts(report(metrics), "coseva_matrix").is_err());
        }
    }

    #[test]
    fn marginal_delta_rejects_decreasing_counts_and_normalizes_increases() {
        assert!(marginal_delta(2, 1, "decreasing").is_err());
        assert_eq!(marginal_delta(100, 1_000, "increasing").unwrap(), 1.0);
    }

    #[test]
    fn percentage_comparisons_reject_invalid_baselines_and_non_finite_values() {
        assert!(ratio(0.0, 0.0).is_err());
        assert!(relative(f64::NAN, 1.0).is_err());
        assert!(percent_change(1.0, f64::INFINITY).is_err());
    }

    #[test]
    fn same_binary_selection_ignores_faster_rows_from_other_binaries() {
        let doc = document_dimensions("metrics", 1_000, 10).unwrap();
        let counts = BTreeMap::from([
            (("byte_record_slice", "metrics"), ("coseva_matrix_byte_record", 4_130)),
            (("byte_record_push", "metrics"), ("coseva_matrix_byte_record", 4_200)),
            (("byte_record_io", "metrics"), ("coseva_matrix_byte_record_io", 4_380)),
            (("byte_record_csv", "metrics"), ("coseva_matrix_byte_record_io", 7_730)),
        ]);
        let (label, best) = best_same_binary(&counts, "byte_record", "coseva_matrix_byte_record_io", &doc).unwrap();
        assert_eq!(label, "`IoReader`");
        assert_eq!(best, 438.0);
    }

    #[test]
    fn formatted_command_matches_generator_arguments() {
        let command = format_bench_command("std,derive,serde", "coseva_matrix", "gungraun");
        assert!(command.contains("--bench coseva_matrix"));
        assert!(command.contains("-- --gungraun --no-baseline --output \"$PWD/target/perf-report/reports/coseva_matrix\""));
    }

    #[test]
    fn allocation_tables_select_full_write_batches_and_serial_parallel_phases() {
        for identity in [
            "encode/vec_encode/rows_1000",
            "activated/policy_nulls/postgres_vec",
            "activated/policy_multibyte/vec",
        ] {
            assert!(include_allocation("coseva_encode", identity), "{identity}");
        }
        assert!(!include_allocation("coseva_encode", "encode/vec_encode/rows_1"));
        for identity in [
            "parallel_phases/boundaries/rows_1000",
            "parallel_phases/index_hash/rows_1000",
            "parallel_phases/index_stitch/rows_1000",
        ] {
            assert!(include_allocation("coseva_parallel_phases", identity), "{identity}");
        }
        assert!(!include_allocation(
            "coseva_parallel_phases",
            "parallel_scaling/parse_owned/metrics_uniform_mib64_threads16"
        ));
    }

    #[test]
    fn document_dimensions_must_both_be_positive() {
        for (bytes, records) in [(0, 10), (10, 0)] {
            assert!(document_dimensions("empty", bytes, records).is_err());
        }
        assert!(document_dimensions("document", 20, 10).is_ok());

        let collected = collect_documents().unwrap();
        assert_eq!(collected.len(), documents::DOCUMENTS.len());
        for (actual, expected) in collected.iter().zip(documents::DOCUMENTS) {
            assert_eq!(actual.name, expected.name);
            assert_eq!(actual.bytes.get(), expected.bytes.len() as u64);
            assert_eq!(actual.records.get(), expected.records as u64);
        }
    }
}
