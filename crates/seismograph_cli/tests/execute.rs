// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Headless SQL command behavior through the executable.

#![cfg(feature = "execute")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("seismograph_sql")
        .join("tests")
        .join("fixtures")
        .join("empty.seismograph")
}

fn command(source: &Path, directory: &Path, sql: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_seismograph"));
    command.arg("execute").arg(source).arg(sql).arg("--cache-dir").arg(directory);
    command
}

fn project_database(source: &Path) -> seismograph_sql::Database {
    let bytes = fs::read(source).unwrap();
    let snapshot = seismograph::snapshot::decode(&bytes).unwrap();
    let model = seismograph_model::Model::from_snapshot(snapshot).unwrap();
    seismograph_sql::Database::from_model(&model).unwrap()
}

#[cfg(test)]
fn success(output: Output) -> String {
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.stderr.is_empty(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap().replace("\r\n", "\n")
}

#[cfg(test)]
fn failure(output: Output, message: &str) {
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty(), "{}", String::from_utf8_lossy(&output.stdout));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains(message), "{stderr}");
    assert!(!stderr.contains("interactive terminal"), "{stderr}");
}

#[test]
fn creates_and_reuses_cache_with_exact_output_and_no_terminal() {
    let directory = tempfile::tempdir().unwrap();
    let sql = "SELECT total_events, lost_events FROM snapshot";
    let expected = "[\"total_events\", \"lost_events\"]\n[0, 0]\n";
    assert_eq!(success(command(&fixture(), directory.path(), sql).output().unwrap()), expected);
    assert!(directory.path().join("empty.duckdb").is_file());
    assert!(directory.path().join("empty.duckdb.meta").is_file());
    assert!(directory.path().join("empty.duckdb.lock").is_file());
    assert_eq!(success(command(&fixture(), directory.path(), sql).output().unwrap()), expected);

    let sql = "SELECT CAST('340282366920938463463374607431768211455' AS UHUGEINT) AS u, \
               CAST('-170141183460469231731687303715884105728' AS HUGEINT) AS i, \
               'line' || chr(10) || 'break' AS text, NULL AS absent, TRUE AS flag, from_hex('00ff') AS bytes";
    assert_eq!(
        success(command(&fixture(), directory.path(), sql).output().unwrap()),
        "[\"u\", \"i\", \"text\", \"absent\", \"flag\", \"bytes\"]\n\
         [340282366920938463463374607431768211455, -170141183460469231731687303715884105728, \"line\\nbreak\", NULL, true, 0x00ff]\n"
    );
    assert_eq!(
        success(
            command(&fixture(), directory.path(), "SELECT 1 AS empty WHERE FALSE")
                .output()
                .unwrap()
        ),
        "[\"empty\"]\n"
    );
}

#[test]
fn does_not_apply_viewer_row_limit_and_preserves_query_errors() {
    let directory = tempfile::tempdir().unwrap();
    let sql = "SELECT i FROM range(30) AS t(i) ORDER BY i";
    let mut expected = String::from("[\"i\"]\n");
    for index in 0..30 {
        use std::fmt::Write as _;
        writeln!(expected, "[{index}]").unwrap();
    }
    assert_eq!(success(command(&fixture(), directory.path(), sql).output().unwrap()), expected);
    for (sql, message) in [
        ("SELECT missing FROM snapshot", "missing"),
        ("SELECT 1; SELECT 2", "exactly one SELECT"),
        ("DELETE FROM snapshot", "read-only SELECT"),
        ("SELECT DATE '2026-01-01'", "unsupported SQL result type"),
        ("SELECT * FROM read_csv('missing.csv')", "disabled"),
    ] {
        failure(command(&fixture(), directory.path(), sql).output().unwrap(), message);
    }
    assert_eq!(
        success(
            command(&fixture(), directory.path(), "SELECT count(*) AS captures FROM snapshot")
                .output()
                .unwrap()
        ),
        "[\"captures\"]\n[1]\n"
    );
}

#[test]
fn help_version_and_missing_arguments_keep_standard_exit_behavior() {
    let binary = env!("CARGO_BIN_EXE_seismograph");
    let help = success(Command::new(binary).args(["execute", "--help"]).output().unwrap());
    assert!(help.contains("<SNAPSHOT-FILE> <SQL>"), "{help}");
    assert!(help.contains("--cache-dir"), "{help}");
    assert!(success(Command::new(binary).arg("--version").output().unwrap()).starts_with("seismograph "));
    failure(Command::new(binary).arg("execute").output().unwrap(), "<SNAPSHOT-FILE>");
    failure(
        Command::new(binary).args(["execute", "capture.seismograph"]).output().unwrap(),
        "<SQL>",
    );
    let directory = tempfile::tempdir().unwrap();
    failure(
        command(&directory.path().join("missing.seismograph"), directory.path(), "SELECT 1")
            .output()
            .unwrap(),
        "missing.seismograph",
    );
    failure(
        command(directory.path(), directory.path(), "SELECT 1").output().unwrap(),
        "expected a regular file",
    );
}

#[test]
fn malformed_snapshot_error_names_the_input_without_publishing_a_cache() {
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let before = fs::read(&source).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let output = command(&source, directory.path(), "SELECT 1").output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("failed to import snapshot {}:", source.display())),
        "{stderr}"
    );
    failure(output, "the seismograph snapshot is malformed or unsupported");
    assert!(!directory.path().join("Cargo.duckdb").exists());
    assert!(!directory.path().join("Cargo.duckdb.meta").exists());
    assert_eq!(fs::metadata(directory.path().join("Cargo.duckdb.lock")).unwrap().len(), 0);
    assert_eq!(fs::read(source).unwrap(), before);
}

#[test]
fn rejects_foreign_and_incomplete_outputs_without_overwriting_them() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("empty.duckdb");
    project_database(&fixture()).save(&database).unwrap();
    let original = fs::read(&database).unwrap();
    failure(
        command(&fixture(), directory.path(), "SELECT 1").output().unwrap(),
        "database and metadata must both exist",
    );
    assert_eq!(fs::read(&database).unwrap(), original);

    let directory = tempfile::tempdir().unwrap();
    success(command(&fixture(), directory.path(), "SELECT 1").output().unwrap());
    fs::remove_file(directory.path().join("empty.duckdb")).unwrap();
    let manifest = fs::read(directory.path().join("empty.duckdb.meta")).unwrap();
    failure(
        command(&fixture(), directory.path(), "SELECT 1").output().unwrap(),
        "database and metadata must both exist",
    );
    assert_eq!(fs::read(directory.path().join("empty.duckdb.meta")).unwrap(), manifest);
}

#[test]
fn rejects_corrupt_generated_outputs_instead_of_returning_empty_success() {
    for (corrupt, message) in [
        ("empty.duckdb", "database hash mismatch"),
        ("empty.duckdb.meta", "unrecognized cache metadata"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        success(command(&fixture(), directory.path(), "SELECT 1").output().unwrap());
        fs::write(directory.path().join(corrupt), b"corrupt generated output").unwrap();
        failure(command(&fixture(), directory.path(), "SELECT 1").output().unwrap(), message);
        assert_eq!(fs::read(directory.path().join(corrupt)).unwrap(), b"corrupt generated output");
    }
}

#[test]
fn protects_snapshot_aliases_and_foreign_lock_files() {
    let source = fixture();
    let before = fs::read(&source).unwrap();
    for alias in ["empty.duckdb", "empty.duckdb.meta", "empty.duckdb.lock"] {
        let directory = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        fs::hard_link(&source, directory.path().join(alias)).unwrap();
        failure(command(&source, directory.path(), "SELECT 1").output().unwrap(), "must not alias");
        assert_eq!(fs::read(directory.path().join(alias)).unwrap(), before);
    }
    let directory = tempfile::tempdir().unwrap();
    let lock = directory.path().join("empty.duckdb.lock");
    project_database(&source).save(&lock).unwrap();
    let original = fs::read(&lock).unwrap();
    failure(
        command(&source, directory.path(), "SELECT 1").output().unwrap(),
        "expected an empty lock file",
    );
    assert_eq!(fs::read(lock).unwrap(), original);
    let database = directory.path().join("source.duckdb");
    project_database(&source).save(&database).unwrap();
    let original = fs::read(&database).unwrap();
    failure(command(&database, directory.path(), "SELECT 1").output().unwrap(), "must not alias");
    assert_eq!(fs::read(database).unwrap(), original);
    assert_eq!(fs::read(source).unwrap(), before);
}

#[test]
fn cooperating_first_queries_publish_one_reusable_cache() {
    let directory = tempfile::tempdir().unwrap();
    let source = fixture();
    let sql = "SELECT count(*) AS captures FROM snapshot";
    let mut first = command(&source, directory.path(), sql);
    let mut second = command(&source, directory.path(), sql);
    let first = first.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let second = second.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    assert_eq!(success(first.wait_with_output().unwrap()), "[\"captures\"]\n[1]\n");
    assert_eq!(success(second.wait_with_output().unwrap()), "[\"captures\"]\n[1]\n");
    assert_eq!(
        success(command(&source, directory.path(), sql).output().unwrap()),
        "[\"captures\"]\n[1]\n"
    );
}

#[cfg(unix)]
#[test]
fn rejects_cache_symlinks_without_touching_targets() {
    let directory = tempfile::tempdir().unwrap();
    let source = fixture();
    let before = fs::read(&source).unwrap();
    for name in ["empty.duckdb", "empty.duckdb.meta", "empty.duckdb.lock"] {
        let path = directory.path().join(name);
        std::os::unix::fs::symlink(&source, &path).unwrap();
        failure(
            command(&source, directory.path(), "SELECT 1").output().unwrap(),
            "not a symbolic link",
        );
        fs::remove_file(path).unwrap();
    }
    assert_eq!(fs::read(source).unwrap(), before);
}
