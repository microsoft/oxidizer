#!/usr/bin/env -S cargo +nightly -Zscript
---
# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

[package]
edition = "2024"

[dependencies]
serde = { version = "1", features = ["derive"] }
serde_json = "1"
---

//! Render the per-header metabench results in `docs/PERF.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{self, Command, ExitCode};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

const SCHEMA_VERSION: u32 = 9;
const DEFAULT_ARTIFACT: &str = "target/metabench/http_headers_per_header/report.json";
const DEFAULT_REPORT: &str = "crates/http_headers/docs/PERF.md";

const ROWS: &[(&str, &str, bool)] = &[
    ("accept", "Accept", false),
    ("accept_encoding", "Accept-Encoding", false),
    ("accept_language", "Accept-Language", false),
    ("accept_ranges", "Accept-Ranges", true),
    ("access_control_allow_credentials", "Access-Control-Allow-Credentials", true),
    ("access_control_allow_headers", "Access-Control-Allow-Headers", true),
    ("access_control_allow_methods", "Access-Control-Allow-Methods", true),
    ("access_control_allow_origin", "Access-Control-Allow-Origin", true),
    ("access_control_expose_headers", "Access-Control-Expose-Headers", true),
    ("access_control_max_age", "Access-Control-Max-Age", true),
    ("access_control_request_headers", "Access-Control-Request-Headers", true),
    ("access_control_request_method", "Access-Control-Request-Method", true),
    ("allow", "Allow", true),
    ("authorization_basic", "Authorization (Basic)", true),
    ("authorization_bearer", "Authorization (Bearer)", true),
    ("cache_control", "Cache-Control", true),
    ("content_length", "Content-Length", true),
    ("content_range", "Content-Range", true),
    ("content_security_policy", "Content-Security-Policy", false),
    ("content_type", "Content-Type", true),
    ("etag", "ETag", true),
    ("host", "Host", true),
    ("if_match", "If-Match", true),
    ("if_modified_since", "If-Modified-Since", true),
    ("if_none_match", "If-None-Match", true),
    ("if_range", "If-Range", true),
    ("if_unmodified_since", "If-Unmodified-Since", true),
    ("last_modified", "Last-Modified", true),
    ("location", "Location", true),
    ("range", "Range", true),
    ("referrer_policy", "Referrer-Policy", true),
    ("sec_websocket_accept", "Sec-WebSocket-Accept", true),
    ("sec_websocket_extensions", "Sec-WebSocket-Extensions", false),
    ("sec_websocket_key", "Sec-WebSocket-Key", true),
    ("sec_websocket_protocol", "Sec-WebSocket-Protocol", false),
    ("sec_websocket_version", "Sec-WebSocket-Version", true),
    ("server", "Server", true),
    ("set_cookie", "Set-Cookie", true),
    ("strict_transport_security", "Strict-Transport-Security", true),
    ("user_agent", "User-Agent", true),
    ("vary", "Vary", true),
    ("x_content_type_options", "X-Content-Type-Options", false),
];

/// Benchmarks the harness measures but the report omits, because they cover a
/// secondary shape of a header the report already lists.
const UNREPORTED: &[&str] = &["sec_websocket_version_advertisement"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Provenance {
    package_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    git_revision: Option<String>,
}

#[derive(Deserialize)]
struct Report {
    schema_version: u32,
    #[serde(default)]
    provenance: Option<Provenance>,
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    identity: String,
    results: BTreeMap<String, EngineResult>,
}

#[derive(Deserialize)]
struct EngineResult {
    metrics: BTreeMap<String, Metric>,
}

#[derive(Deserialize)]
struct Metric {
    value: MetricValue,
    unit: Option<String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(untagged)]
enum MetricValue {
    Integer(u64),
    Float(f64),
}

#[derive(Clone, Copy)]
struct Measurements {
    time_ns: f64,
    instructions: u64,
    allocations: u64,
    allocated_bytes: u64,
}

struct Arguments {
    artifact: PathBuf,
    report: PathBuf,
    no_run: bool,
    check: bool,
    package_version: Option<String>,
    git_revision: Option<String>,
}

fn main() -> ExitCode {
    if env::args().skip(1).any(|argument| matches!(argument.as_str(), "--help" | "-h")) {
        println!("{}", usage());
        return ExitCode::SUCCESS;
    }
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

fn run() -> Result<String, String> {
    let root = workspace_root()?;
    let arguments = arguments(&root)?;
    if !arguments.no_run && !arguments.check {
        let provenance = capture_provenance(&root)?;
        collect(&root, &arguments.artifact)?;
        embed_provenance(&arguments.artifact, &provenance)?;
    }
    let parsed = read_report(&arguments.artifact)?;
    let provenance = resolve_provenance(&parsed, arguments.package_version.as_deref(), arguments.git_revision.as_deref())?;
    let report = render(&parsed, &provenance)?;
    check_or_write_report(&report, &arguments.report, arguments.check)
}

fn check_or_write_report(report: &str, destination: &Path, check: bool) -> Result<String, String> {
    if check {
        let existing = fs::read_to_string(destination).map_err(|error| format!("cannot read {}: {error}", destination.display()))?;
        if existing != report {
            return Err(format!("{} differs from the metabench report", destination.display()));
        }
        return Ok(format!("{} is up to date", destination.display()));
    }
    write_file_atomically(destination, report.as_bytes())?;
    Ok(format!("wrote {} with {} header rows", destination.display(), ROWS.len()))
}

fn resolve_output_target(path: &Path) -> Result<PathBuf, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => match fs::canonicalize(path) {
            Ok(resolved) => Ok(resolved),
            Err(error) if error.kind() == io::ErrorKind::NotFound => resolve_dangling_symlink(path),
            Err(error) => Err(format!("cannot resolve symlink {}: {error}", path.display())),
        },
        Ok(_) => Ok(path.to_path_buf()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(error) => Err(format!("cannot inspect {}: {error}", path.display())),
    }
}

fn resolve_dangling_symlink(path: &Path) -> Result<PathBuf, String> {
    const MAX_SYMLINK_HOPS: usize = 40;
    let mut current = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_HOPS {
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let link_target = fs::read_link(&current).map_err(|error| format!("cannot read symlink {}: {error}", current.display()))?;
                current = if link_target.is_absolute() {
                    link_target
                } else {
                    current.parent().unwrap_or_else(|| Path::new(".")).join(link_target)
                };
            }
            Ok(_) => return Ok(current),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(current),
            Err(error) => return Err(format!("cannot inspect {}: {error}", current.display())),
        }
    }
    Err(format!(
        "cannot resolve symlink {}: too many levels of symbolic links",
        path.display()
    ))
}

struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn path(&self) -> &Path {
        self.path.as_deref().expect("temp file guard is accessed only while armed")
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

fn create_unique_temp_file(dir: &Path, target: &Path) -> Result<(File, TempFileGuard), String> {
    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    const MAX_ATTEMPTS: usize = 1024;

    let file_name = target.file_name().and_then(|name| name.to_str()).unwrap_or("report");
    let pid = process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());

    for _ in 0..MAX_ATTEMPTS {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{file_name}.tmp.{pid}.{nanos}.{seq}"));
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(file) => return Ok((file, TempFileGuard::new(candidate))),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!("cannot create temporary file {}: {error}", candidate.display()));
            }
        }
    }

    Err(format!("cannot allocate a unique temporary file in {}", dir.display()))
}

fn write_file_atomically(destination: &Path, contents: &[u8]) -> Result<(), String> {
    let target = resolve_output_target(destination)?;
    let parent = target
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", target.display()))?;
    if !parent.as_os_str().is_empty() {
        fs::create_dir_all(parent).map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let stage_dir = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
    let (mut file, mut guard) = create_unique_temp_file(stage_dir, &target)?;
    file.write_all(contents)
        .map_err(|error| format!("cannot write {}: {error}", guard.path().display()))?;
    file.flush()
        .map_err(|error| format!("cannot flush {}: {error}", guard.path().display()))?;
    drop(file);
    fs::rename(guard.path(), &target).map_err(|error| format!("cannot replace {}: {error}", target.display()))?;
    guard.disarm();
    Ok(())
}

fn arguments(root: &Path) -> Result<Arguments, String> {
    let cwd = env::current_dir().map_err(|error| format!("cannot determine current directory: {error}"))?;
    parse_arguments(root, &cwd, env::args().skip(1))
}

fn parse_arguments(root: &Path, cwd: &Path, args: impl IntoIterator<Item = String>) -> Result<Arguments, String> {
    let mut artifact = root.join(DEFAULT_ARTIFACT);
    let mut report = root.join(DEFAULT_REPORT);
    let mut no_run = false;
    let mut check = false;
    let mut package_version = None;
    let mut git_revision = None;
    let mut values = args.into_iter();
    while let Some(value) = values.next() {
        match value.as_str() {
            "--artifact" => artifact = absolute(cwd, values.next().ok_or("missing artifact path")?),
            "--output" => report = absolute(cwd, values.next().ok_or("missing output path")?),
            "--no-run" => no_run = true,
            "--check" => {
                no_run = true;
                check = true;
            }
            "--package-version" => {
                let version = values.next().ok_or("missing package version")?;
                if version.trim().is_empty() {
                    return Err("package version cannot be empty".to_string());
                }
                package_version = Some(version);
            }
            "--git-revision" => {
                let revision = values.next().ok_or("missing git revision")?;
                if revision.trim().is_empty() {
                    return Err("git revision cannot be empty".to_string());
                }
                git_revision = Some(revision);
            }
            other => return Err(format!("unknown argument `{other}`\n{}", usage())),
        }
    }
    Ok(Arguments {
        artifact,
        report,
        no_run,
        check,
        package_version,
        git_revision,
    })
}

fn usage() -> &'static str {
    "usage: perf_report.rs [--no-run|--check] [--artifact PATH] [--output PATH] [--package-version VERSION] [--git-revision REV]"
}

fn absolute(base: &Path, value: String) -> PathBuf {
    let path = PathBuf::from(value);
    if path.is_absolute() { path } else { base.join(path) }
}

fn workspace_root() -> Result<PathBuf, String> {
    if let Ok(manifest_dir) = env::var("CARGO_MANIFEST_DIR") {
        let dir = PathBuf::from(manifest_dir);
        if let Some(root) = find_workspace_root(&dir) {
            return Ok(root);
        }
    }
    let cwd = env::current_dir().map_err(|error| format!("cannot determine current directory: {error}"))?;
    if let Some(root) = find_workspace_root(&cwd) {
        return Ok(root);
    }
    let script = env::args()
        .next()
        .ok_or("missing script path")?
        .parse::<PathBuf>()
        .map_err(|error| error.to_string())?
        .canonicalize()
        .map_err(|error| format!("cannot resolve script path: {error}"))?;
    find_workspace_root(&script).ok_or_else(|| "cannot locate workspace root".to_string())
}

fn find_workspace_root(start: &Path) -> Option<PathBuf> {
    let mut current = if start.is_dir() { start } else { start.parent()? };
    loop {
        if current.join("crates/http_headers/Cargo.toml").is_file() {
            return Some(current.to_path_buf());
        }
        current = current.parent()?;
    }
}

fn collect(root: &Path, artifact: &Path) -> Result<(), String> {
    if let Some(parent) = artifact.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let status = Command::new("cargo")
        .current_dir(root)
        .args([
            "bench",
            "-p",
            "http_headers",
            "--features",
            "benchmarking,http",
            "--bench",
            "http_headers_per_header",
            "--",
            "--criterion",
            "--gungraun",
            "--allocations",
            "--show-engine-output",
            "--no-baseline",
            "--export-json",
        ])
        .arg(artifact)
        .status()
        .map_err(|error| format!("cannot run metabench: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("metabench failed with {status}"))
    }
}

fn read_report(path: &Path) -> Result<Report, String> {
    let text = fs::read_to_string(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let report: Report = serde_json::from_str(&text).map_err(|error| format!("cannot parse {}: {error}", path.display()))?;
    if report.schema_version != SCHEMA_VERSION {
        return Err(format!("expected metabench schema {SCHEMA_VERSION}, got {}", report.schema_version));
    }
    Ok(report)
}

fn read_crate_version(root: &Path) -> Result<String, String> {
    let manifest_path = root.join("crates/http_headers/Cargo.toml");
    let manifest = fs::read_to_string(&manifest_path).map_err(|error| format!("cannot read {}: {error}", manifest_path.display()))?;
    for line in manifest.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("version") {
            let rest = rest.trim_start();
            if let Some(rest) = rest.strip_prefix('=') {
                let value = rest.trim().trim_matches('"');
                if !value.is_empty() {
                    return Ok(value.to_string());
                }
            }
        }
    }
    Err(format!("cannot locate package version in {}", manifest_path.display()))
}

fn capture_provenance(root: &Path) -> Result<Provenance, String> {
    Ok(Provenance {
        package_version: read_crate_version(root)?,
        git_revision: read_git_revision(root),
    })
}

fn read_git_revision(root: &Path) -> Option<String> {
    let output = Command::new("git")
        .current_dir(root)
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let revision = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (!revision.is_empty()).then_some(revision)
}

fn embed_provenance(artifact: &Path, provenance: &Provenance) -> Result<(), String> {
    let text = fs::read_to_string(artifact).map_err(|error| format!("cannot read {}: {error}", artifact.display()))?;
    let mut value: Value = serde_json::from_str(&text).map_err(|error| format!("cannot parse {}: {error}", artifact.display()))?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| format!("{} is not a JSON object", artifact.display()))?;
    let serialized_provenance = serde_json::to_value(provenance).map_err(|error| format!("cannot serialize provenance: {error}"))?;
    object.insert("provenance".to_string(), serialized_provenance);
    let updated = serde_json::to_string_pretty(&value).map_err(|error| format!("cannot encode {}: {error}", artifact.display()))?;
    write_file_atomically(artifact, updated.as_bytes())
}

fn resolve_provenance(report: &Report, explicit_version: Option<&str>, explicit_revision: Option<&str>) -> Result<Provenance, String> {
    if let Some(recorded) = &report.provenance {
        if recorded.package_version.trim().is_empty() {
            return Err("artifact provenance contains an empty package_version".to_string());
        }
        if let Some(version) = explicit_version
            && version != recorded.package_version
        {
            return Err(format!(
                "artifact provenance records package version `{}`, which conflicts with `--package-version {version}`",
                recorded.package_version
            ));
        }
        if let Some(revision) = explicit_revision
            && let Some(recorded_revision) = recorded.git_revision.as_deref()
            && revision != recorded_revision
        {
            return Err(format!(
                "artifact provenance records git revision `{recorded_revision}`, which conflicts with `--git-revision {revision}`"
            ));
        }
        return Ok(Provenance {
            package_version: recorded.package_version.clone(),
            git_revision: recorded.git_revision.clone().or_else(|| explicit_revision.map(str::to_owned)),
        });
    }

    let Some(version) = explicit_version else {
        return Err(
            "artifact has no recorded provenance; pass `--package-version <VERSION>` (and optionally `--git-revision <REV>`) instead of inferring from the current checkout"
                .to_string(),
        );
    };
    Ok(Provenance {
        package_version: version.to_owned(),
        git_revision: explicit_revision.map(str::to_owned),
    })
}

fn render(report: &Report, provenance: &Provenance) -> Result<String, String> {
    let entries = report
        .entries
        .iter()
        .map(|entry| (entry.identity.as_str(), entry))
        .collect::<BTreeMap<_, _>>();
    if entries.len() != report.entries.len() {
        return Err("metabench report contains duplicate identities".to_string());
    }
    let expected = ROWS
        .iter()
        .flat_map(|(id, _, supported)| {
            let mut identities = vec![
                format!("http_headers_per_header/per_header/http_headers_owned/{id}"),
                format!("http_headers_per_header/per_header/http_headers_borrowed/{id}"),
            ];
            if *supported {
                identities.push(format!("http_headers_per_header/per_header/headers/{id}"));
            }
            identities
        })
        .collect::<BTreeSet<_>>();
    let unreported = UNREPORTED
        .iter()
        .flat_map(|id| {
            [
                format!("http_headers_per_header/per_header/http_headers_owned/{id}"),
                format!("http_headers_per_header/per_header/http_headers_borrowed/{id}"),
                format!("http_headers_per_header/per_header/headers/{id}"),
            ]
        })
        .collect::<BTreeSet<_>>();
    let actual = entries
        .keys()
        .map(|identity| (*identity).to_owned())
        .filter(|identity| !unreported.contains(identity))
        .collect();
    if actual != expected {
        let missing = expected.difference(&actual).cloned().collect::<Vec<_>>();
        let extra = actual.difference(&expected).cloned().collect::<Vec<_>>();
        return Err(format!("metabench inventory mismatch; missing: {missing:?}; extra: {extra:?}"));
    }

    let source_label = match provenance.git_revision.as_deref() {
        Some(revision) if !revision.is_empty() => {
            format!("`http_headers` {} (`{revision}`)", provenance.package_version)
        }
        _ => format!("`http_headers` {}", provenance.package_version),
    };
    let mut output = String::with_capacity(16 * 1024);
    writeln!(output, "# Performance\n").map_err(|error| format!("cannot render report heading: {error}"))?;
    writeln!(
        output,
        "This table is the comparative snapshot generated for {source_label}. It\n\
         is not a promise of current timing on different hardware or dependency\n\
         versions; use the repository's metabench targets to measure the current\n\
         checkout.\n"
    )
    .map_err(|error| format!("cannot render report disclaimer: {error}"))?;
    writeln!(
        output,
        "Each cell reports Criterion's primary wall-clock estimate, Callgrind instruction\n\
         count, allocation count, and total allocated bytes for one typed decode and\n\
         read. Benchmarks consume the decoded value and force comparable semantic work\n\
         when `headers 0.4.1` defers parsing. Setup uses a prebuilt `HeaderMap` outside\n\
         the measured operation. Criterion uses a 1 s warm-up, 3 s measurement period,\n\
         and 60 samples per arm. Each cell is formatted as time, instructions, then\n\
         allocation count / allocated bytes. `n/a` means `headers 0.4.1` does not\n\
         provide that typed header.\n"
    )
    .map_err(|error| format!("cannot render report description: {error}"))?;
    writeln!(
        output,
        "| Header | `headers 0.4.1` | `http_headers` (owned) | `http_headers` (borrowed) |"
    )
    .and_then(|()| writeln!(output, "|---|---:|---:|---:|"))
    .map_err(|error| format!("cannot render table heading: {error}"))?;

    for (id, header, supported) in ROWS {
        let theirs = if *supported {
            format_measurements(measurements(required_entry(&entries, id, "headers")?)?)
        } else {
            "n/a".to_string()
        };
        let owned = format_measurements(measurements(required_entry(&entries, id, "http_headers_owned")?)?);
        let borrowed = format_measurements(measurements(required_entry(&entries, id, "http_headers_borrowed")?)?);
        writeln!(output, "| {header} | {theirs} | {owned} | {borrowed} |").map_err(|error| format!("cannot render `{id}`: {error}"))?;
    }
    Ok(output)
}

fn required_entry<'a>(entries: &'a BTreeMap<&str, &Entry>, group: &str, benchmark: &str) -> Result<&'a Entry, String> {
    let identity = format!("http_headers_per_header/per_header/{benchmark}/{group}");
    entries
        .get(identity.as_str())
        .copied()
        .ok_or_else(|| format!("missing benchmark `{identity}`"))
}

fn measurements(entry: &Entry) -> Result<Measurements, String> {
    let time = metric(entry, "criterion", "time")?;
    if time.unit.as_deref() != Some("ns") {
        return Err(format!(
            "`{}` criterion primary estimate (`time`) has unit {}, expected ns",
            entry.identity,
            time.unit.as_deref().unwrap_or("<missing>")
        ));
    }
    Ok(Measurements {
        time_ns: finite_nonnegative(entry, "criterion/time", float_value(time.value))?,
        instructions: integer_metric(entry, "gungraun.callgrind", "Ir")?,
        allocations: integer_metric(entry, "alloc_tracker", "Allocations")?,
        allocated_bytes: integer_metric(entry, "alloc_tracker", "Allocated bytes")?,
    })
}

fn metric<'a>(entry: &'a Entry, engine: &str, name: &str) -> Result<&'a Metric, String> {
    entry
        .results
        .get(engine)
        .and_then(|result| result.metrics.get(name))
        .ok_or_else(|| format!("`{}` lacks `{engine}/{name}`", entry.identity))
}

fn integer_metric(entry: &Entry, engine: &str, name: &str) -> Result<u64, String> {
    match metric(entry, engine, name)?.value {
        MetricValue::Integer(value) => Ok(value),
        MetricValue::Float(_) => Err(format!("`{}` has non-integer `{engine}/{name}` value", entry.identity)),
    }
}

fn float_value(value: MetricValue) -> f64 {
    match value {
        MetricValue::Integer(value) => value as f64,
        MetricValue::Float(value) => value,
    }
}

fn finite_nonnegative(entry: &Entry, name: &str, value: f64) -> Result<f64, String> {
    if value.is_finite() && value >= 0.0 {
        Ok(value)
    } else {
        Err(format!("`{}` has invalid `{name}` value", entry.identity))
    }
}

fn format_measurements(value: Measurements) -> String {
    format!(
        "{}<br>{} instr<br>{} allocs / {}",
        time(value.time_ns),
        grouped(value.instructions),
        grouped(value.allocations),
        bytes(value.allocated_bytes)
    )
}

fn time(nanoseconds: f64) -> String {
    if nanoseconds >= 999.95 {
        format!("{:.2} µs", nanoseconds / 1_000.0)
    } else {
        format!("{nanoseconds:.1} ns")
    }
}

fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut output = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, byte) in digits.bytes().enumerate() {
        if index != 0 && (digits.len() - index).is_multiple_of(3) {
            output.push(',');
        }
        output.push(char::from(byte));
    }
    output
}

fn bytes(value: u64) -> String {
    format!("{} B", grouped(value))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::{env, fs, process, thread};

    use serde_json::{Value, json};

    use super::{
        Provenance, ROWS, Report, SCHEMA_VERSION, check_or_write_report, embed_provenance, measurements, read_report, render,
        resolve_provenance, workspace_root, write_file_atomically,
    };

    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(label: &str) -> Self {
            static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);
            let base = workspace_root()
                .map(|root| root.join("target"))
                .unwrap_or_else(|_| env::current_dir().unwrap());
            let seq = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("perf_report_test_{label}_{}_{seq}", process::id()));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn minimal_report_json(provenance: Option<&Provenance>) -> Value {
        let mut entries = Vec::new();
        for (id, _, supported) in ROWS {
            let mut arms = vec!["http_headers_owned", "http_headers_borrowed"];
            if *supported {
                arms.push("headers");
            }
            for arm in arms {
                entries.push(json!({
                    "identity": format!("http_headers_per_header/per_header/{arm}/{id}"),
                    "results": {
                        "criterion": {"metrics": {"time": {"value": 10.0, "unit": "ns"}}},
                        "gungraun.callgrind": {"metrics": {"Ir": {"value": 100}}},
                        "alloc_tracker": {"metrics": {
                            "Allocations": {"value": 0},
                            "Allocated bytes": {"value": 0}
                        }}
                    }
                }));
            }
        }
        let mut object = serde_json::Map::new();
        object.insert("schema_version".to_string(), json!(SCHEMA_VERSION));
        object.insert("entries".to_string(), Value::Array(entries));
        if let Some(provenance) = provenance {
            object.insert("provenance".to_string(), serde_json::to_value(provenance).unwrap());
        }
        Value::Object(object)
    }

    #[test]
    fn schema_nine_primary_estimate_preserves_allocation_metrics() {
        let mut report: Report = serde_json::from_str(
            r#"{
                "schema_version": 9,
                "entries": [{
                    "identity": "example",
                    "results": {
                        "criterion": {"metrics": {"time": {"value": 12.5, "unit": "ns"}}},
                        "gungraun.callgrind": {"metrics": {"Ir": {"value": 123}}},
                        "alloc_tracker": {"metrics": {
                            "Allocations": {"value": 2},
                            "Allocated bytes": {"value": 64}
                        }}
                    }
                }]
            }"#,
        )
        .unwrap();
        assert_eq!(report.schema_version, SCHEMA_VERSION);
        let entry = &mut report.entries[0];
        let result = measurements(entry).unwrap();
        assert_eq!(result.time_ns, 12.5);
        assert_eq!(result.instructions, 123);
        assert_eq!(result.allocations, 2);
        assert_eq!(result.allocated_bytes, 64);

        let metrics = &mut entry.results.get_mut("criterion").unwrap().metrics;
        let time = metrics.remove("time").unwrap();
        metrics.insert("median".to_string(), time);
        assert!(measurements(entry).err().unwrap().contains("criterion/time"));
    }

    #[test]
    fn write_report_preserves_existing_sibling_tmp_file() {
        let dir = TestDir::new("sibling");
        let report_path = dir.path().join("PERF.md");
        let sibling_tmp = dir.path().join("PERF.md.tmp");
        fs::write(&sibling_tmp, "unrelated sibling content").unwrap();

        write_file_atomically(&report_path, b"new report").unwrap();

        assert_eq!(fs::read_to_string(&report_path).unwrap(), "new report");
        assert_eq!(fs::read_to_string(&sibling_tmp).unwrap(), "unrelated sibling content");
    }

    #[test]
    fn concurrent_writes_with_shared_stem_publish_independent_reports() {
        let dir = TestDir::new("concurrent");
        let extensions = ["md", "txt", "out", "bak", "v1", "v2"];
        let handles = extensions
            .into_iter()
            .map(|ext| {
                let target = dir.path().join(format!("report.{ext}"));
                let payload = format!("payload-for-{ext}\n");
                thread::spawn(move || {
                    for iteration in 0..25 {
                        let body = format!("{payload}iter={iteration}\n");
                        write_file_atomically(&target, body.as_bytes()).unwrap();
                    }
                    (target, format!("{payload}iter=24\n"))
                })
            })
            .collect::<Vec<_>>();

        for handle in handles {
            let (target, expected) = handle.join().unwrap();
            assert_eq!(fs::read_to_string(&target).unwrap(), expected);
        }

        let leftover_temps = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp."))
            .count();
        assert_eq!(leftover_temps, 0);
    }

    #[cfg(unix)]
    #[test]
    fn write_report_preserves_symlink_destination() {
        use std::os::unix::fs::symlink;

        let dir = TestDir::new("symlink");
        let target_dir = dir.path().join("targets");
        let link_dir = dir.path().join("links");
        fs::create_dir_all(&target_dir).unwrap();
        fs::create_dir_all(&link_dir).unwrap();

        let real_target = target_dir.join("PERF.md");
        fs::write(&real_target, "stale report").unwrap();
        let link_path = link_dir.join("PERF.md");
        symlink(&real_target, &link_path).unwrap();

        write_file_atomically(&link_path, b"fresh report").unwrap();

        assert!(fs::symlink_metadata(&link_path).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_link(&link_path).unwrap(), real_target);
        assert_eq!(fs::read_to_string(&real_target).unwrap(), "fresh report");
        assert_eq!(fs::read_to_string(&link_path).unwrap(), "fresh report");
    }

    #[test]
    fn render_and_check_preserve_older_artifact_provenance_under_newer_checkout() {
        let dir = TestDir::new("provenance");
        let artifact_path = dir.path().join("report.json");
        let output_path = dir.path().join("PERF.md");

        let legacy_json = minimal_report_json(None);
        fs::write(&artifact_path, serde_json::to_string_pretty(&legacy_json).unwrap()).unwrap();

        let recorded = Provenance {
            package_version: "0.1.4".to_string(),
            git_revision: Some("abcdef012345".to_string()),
        };
        embed_provenance(&artifact_path, &recorded).unwrap();

        let loaded = read_report(&artifact_path).unwrap();
        let resolved = resolve_provenance(&loaded, None, None).unwrap();
        assert_eq!(resolved, recorded);

        let rendered = render(&loaded, &resolved).unwrap();
        assert!(rendered.contains("generated for `http_headers` 0.1.4 (`abcdef012345`)."));
        assert!(!rendered.contains("0.1.5"));

        check_or_write_report(&rendered, &output_path, false).unwrap();
        check_or_write_report(&rendered, &output_path, true).unwrap();
    }

    #[test]
    fn legacy_artifact_requires_explicit_provenance_and_rejects_mismatched_override() {
        let dir = TestDir::new("legacy_provenance");
        let artifact_path = dir.path().join("legacy.json");
        fs::write(&artifact_path, serde_json::to_string_pretty(&minimal_report_json(None)).unwrap()).unwrap();

        let loaded = read_report(&artifact_path).unwrap();
        assert!(resolve_provenance(&loaded, None, None).err().unwrap().contains("--package-version"));

        let explicit = resolve_provenance(&loaded, Some("0.1.4"), None).unwrap();
        let rendered = render(&loaded, &explicit).unwrap();
        assert!(rendered.contains("generated for `http_headers` 0.1.4."));

        embed_provenance(&artifact_path, &explicit).unwrap();
        let reloaded = read_report(&artifact_path).unwrap();
        assert!(
            resolve_provenance(&reloaded, Some("0.1.5"), None)
                .err()
                .unwrap()
                .contains("conflicts with `--package-version 0.1.5`")
        );
    }
}
