// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use seismograph_sql::Database;
use sha2::{Digest, Sha256};

type Error = Box<dyn std::error::Error>;

// On-disk layout: versioned header, 32-byte source SHA-256, 32-byte database
// SHA-256. A layout change requires a different header.
const HEADER: &[u8] = b"seismograph-cli-cache-v1\n";
const MANIFEST_LEN: usize = HEADER.len() + 64;

#[derive(clap::Args)]
pub(crate) struct Args {
    /// Raw .seismograph snapshot. The command never changes this file.
    #[arg(value_name = "SNAPSHOT-FILE")]
    snapshot_file: PathBuf,
    /// One read-only SELECT. Quote the SQL as one argument. No row limit is added.
    #[arg(value_name = "SQL")]
    sql: String,
    /// Existing directory for the .duckdb, .duckdb.meta, and .duckdb.lock files.
    #[arg(long, value_name = "DIRECTORY")]
    cache_dir: Option<PathBuf>,
}

pub(crate) fn run(args: &Args) -> Result<(), Error> {
    let cache = Cache::new(&args.snapshot_file, args.cache_dir.as_deref())?;
    let bytes = fs::read(&args.snapshot_file).map_err(|error| context(&args.snapshot_file, "read snapshot", error))?;
    let model = cache.model(bytes, import)?;
    let result = model.query(&args.sql, &[])?;
    writeln!(io::stdout().lock(), "{result}")?;
    Ok(())
}

fn import(bytes: Vec<u8>) -> Result<Database, Error> {
    let snapshot = seismograph::snapshot::decode(&bytes)?;
    drop(bytes);
    let model = seismograph_model::Model::from_snapshot(snapshot)?;
    Ok(Database::from_model(&model)?)
}

struct Cache {
    source: PathBuf,
    database: PathBuf,
    manifest: PathBuf,
    // Keep this handle alive until the model and query results have been dropped.
    _lock: File,
}

impl Cache {
    fn new(source: &Path, directory: Option<&Path>) -> Result<Self, Error> {
        let metadata = fs::metadata(source).map_err(|error| context(source, "inspect snapshot", error))?;
        if !metadata.is_file() {
            return Err(context(source, "read snapshot", "expected a regular file").into());
        }
        let database = match directory {
            Some(directory) => directory
                .join(
                    source
                        .file_name()
                        .ok_or_else(|| context(source, "name cache", "snapshot has no filename"))?,
                )
                .with_extension("duckdb"),
            None => source.with_extension("duckdb"),
        };
        let manifest = database.with_extension("duckdb.meta");
        let lock_path = database.with_extension("duckdb.lock");
        inspect_paths(source, [&database, &manifest, &lock_path])?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|error| context(&lock_path, "open cache lock", error))?;
        lock.lock().map_err(|error| context(&lock_path, "lock cache", error))?;
        inspect_paths(source, [&database, &manifest, &lock_path])?;
        if lock.metadata()?.len() != 0 {
            return Err(context(&lock_path, "use cache lock", "expected an empty lock file; file was not changed").into());
        }
        Ok(Self {
            source: source.to_owned(),
            database,
            manifest,
            _lock: lock,
        })
    }

    fn model(&self, bytes: Vec<u8>, build: impl FnOnce(Vec<u8>) -> Result<Database, Error>) -> Result<Database, Error> {
        let source_hash = hash(&bytes);
        let exists = match (self.database.try_exists()?, self.manifest.try_exists()?) {
            (false, false) => false,
            (true, true) => {
                let manifest = self.read_manifest()?;
                if manifest[HEADER.len() + 32..] != hash_file(&self.database)? {
                    return Err(context(
                        &self.database,
                        "use cache",
                        "database hash mismatch; cache is corrupt or publication was interrupted",
                    )
                    .into());
                }
                match Database::open(&self.database) {
                    Ok(database) => {
                        if manifest[HEADER.len()..HEADER.len() + 32] == source_hash {
                            return Ok(database);
                        }
                    }
                    Err(error) if error.is_incompatible_database() => {}
                    Err(error) => return Err(error.into()),
                }
                true
            }
            _ => {
                return Err(context(
                    &self.database,
                    "use cache",
                    "database and metadata must both exist; incomplete or unrelated cache was not changed",
                )
                .into());
            }
        };
        let model = build(bytes).map_err(|error| context(&self.source, "import snapshot", error))?;
        let parent = self
            .database
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let staging = tempfile::tempdir_in(parent)?;
        let database = staging.path().join("model.duckdb");
        let manifest = staging.path().join("model.meta");
        model.save(&database)?;
        drop(model);
        let mut metadata = Vec::with_capacity(MANIFEST_LEN);
        metadata.extend_from_slice(HEADER);
        metadata.extend_from_slice(&source_hash);
        metadata.extend_from_slice(&hash_file(&database)?);
        let mut output = File::create_new(&manifest)?;
        output.write_all(&metadata)?;
        output.sync_all()?;
        drop(output);
        self.publish(database, manifest, exists)?;
        Ok(Database::open(&self.database)?)
    }

    fn read_manifest(&self) -> Result<Vec<u8>, Error> {
        let mut bytes = Vec::with_capacity(MANIFEST_LEN + 1);
        File::open(&self.manifest)?
            .take(u64::try_from(MANIFEST_LEN + 1)?)
            .read_to_end(&mut bytes)?;
        if bytes.len() != MANIFEST_LEN || !bytes.starts_with(HEADER) {
            return Err(context(&self.manifest, "use cache", "unrecognized cache metadata; file was not changed").into());
        }
        Ok(bytes)
    }

    fn publish(&self, database: PathBuf, manifest: PathBuf, replace: bool) -> Result<(), Error> {
        inspect_paths(&self.source, [&self.database, &self.manifest])?;
        publish_file(database, &self.database, replace)?;
        // The metadata includes the database digest. A failure between these two
        // publications cannot pair a new database with a falsely valid old hash.
        publish_file(manifest, &self.manifest, replace)
    }
}

fn publish_file(staged: PathBuf, destination: &Path, replace: bool) -> Result<(), Error> {
    let staged = tempfile::TempPath::try_from_path(staged)?;
    if replace {
        staged.persist(destination)
    } else {
        staged.persist_noclobber(destination)
    }
    .map_err(|error| context(destination, "publish cache", error))?;
    Ok(())
}

fn inspect_paths<const N: usize>(source: &Path, paths: [&PathBuf; N]) -> Result<(), Error> {
    for (index, path) in paths.iter().enumerate() {
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                if !metadata.file_type().is_file() {
                    return Err(context(path, "use cache path", "expected a regular file, not a symbolic link or directory").into());
                }
                for other in std::iter::once(source).chain(paths[..index].iter().map(|path| path.as_path())) {
                    if other.try_exists()? && same_file::is_same_file(path, other)? {
                        return Err(context(path, "use cache path", "cache paths must not alias the snapshot or each other").into());
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(context(path, "inspect cache path", error).into()),
        }
    }
    Ok(())
}

fn hash(bytes: &[u8]) -> [u8; 32] {
    let mut output = [0; 32];
    output.copy_from_slice(Sha256::digest(bytes).as_slice());
    output
}

fn hash_file(path: &Path) -> Result<[u8; 32], Error> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    let mut output = [0; 32];
    output.copy_from_slice(digest.finalize().as_slice());
    Ok(output)
}

fn context(path: &Path, action: &str, error: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("failed to {action} {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("seismograph_sql")
            .join("tests")
            .join("fixtures")
            .join("empty.seismograph")
    }

    fn count(model: &Database) -> String {
        model
            .query("SELECT capture_duration_nanos AS duration FROM snapshot", &[])
            .unwrap()
            .to_string()
    }

    #[test]
    fn reuse_does_not_import_and_same_length_changed_bytes_rebuild() {
        let directory = tempfile::tempdir().unwrap();
        let source = fixture();
        let source_metadata = fs::metadata(&source).unwrap();
        let cache = Cache::new(&source, Some(directory.path())).unwrap();
        let first = cache
            .model(b"first".to_vec(), |bytes| {
                assert_eq!(bytes, b"first");
                let model = seismograph_model::Model::from_snapshot(Default::default())?;
                Ok(Database::from_model(&model)?)
            })
            .unwrap();
        assert_eq!(count(&first), "[\"duration\"]\n[0]");
        drop(first);
        let initial = fs::read(&cache.manifest).unwrap();
        let database_metadata = fs::metadata(&cache.database).unwrap();
        let reopened = cache.model(b"first".to_vec(), |_| panic!("cache hit must not import")).unwrap();
        assert_eq!(count(&reopened), "[\"duration\"]\n[0]");
        drop(reopened);
        assert_eq!(fs::read(&cache.manifest).unwrap(), initial);
        assert_eq!(
            fs::metadata(&cache.database).unwrap().modified().unwrap(),
            database_metadata.modified().unwrap()
        );

        let changed = cache
            .model(b"other".to_vec(), |bytes| {
                assert_eq!(bytes, b"other");
                let snapshot = seismograph::snapshot::DecodedSnapshot {
                    capture_duration_nanos: 9,
                    ..Default::default()
                };
                let model = seismograph_model::Model::from_snapshot(snapshot)?;
                Ok(Database::from_model(&model)?)
            })
            .unwrap();
        assert_eq!(count(&changed), "[\"duration\"]\n[9]");
        drop(changed);
        assert_ne!(fs::read(&cache.manifest).unwrap(), initial);
        let reopened = cache
            .model(b"other".to_vec(), |_| panic!("rebuilt cache must be reusable"))
            .unwrap();
        assert_eq!(count(&reopened), "[\"duration\"]\n[9]");
        drop(reopened);
        let manifest = fs::read(&cache.manifest).unwrap();
        let database_hash = hash_file(&cache.database).unwrap();
        cache.model(b"invalid changed snapshot".to_vec(), import).unwrap_err();
        assert_eq!(fs::read(&cache.manifest).unwrap(), manifest);
        assert_eq!(hash_file(&cache.database).unwrap(), database_hash);
        assert_eq!(fs::metadata(&source).unwrap().len(), source_metadata.len());
        assert_eq!(
            fs::metadata(&source).unwrap().modified().unwrap(),
            source_metadata.modified().unwrap()
        );
    }

    #[test]
    fn interrupted_replacement_cannot_validate_against_old_metadata() {
        let directory = tempfile::tempdir().unwrap();
        let cache = Cache::new(&fixture(), Some(directory.path())).unwrap();
        let bytes = fs::read(fixture()).unwrap();
        drop(cache.model(bytes.clone(), import).unwrap());
        let old_manifest = fs::read(&cache.manifest).unwrap();
        let replacement = directory.path().join("replacement.duckdb");
        let snapshot = seismograph::snapshot::DecodedSnapshot {
            capture_duration_nanos: 17,
            ..Default::default()
        };
        let model = seismograph_model::Model::from_snapshot(snapshot).unwrap();
        Database::from_model(&model).unwrap().save(&replacement).unwrap();
        // Simulate interruption after the database publication but before metadata.
        publish_file(replacement, &cache.database, true).unwrap();
        let error = cache.model(bytes, |_| panic!("interrupted cache must not import")).unwrap_err();
        assert!(error.to_string().contains("database hash mismatch"), "{error}");
        assert_eq!(fs::read(&cache.manifest).unwrap(), old_manifest);
    }

    #[test]
    fn matching_digests_do_not_bypass_database_validation() {
        let directory = tempfile::tempdir().unwrap();
        let cache = Cache::new(&fixture(), Some(directory.path())).unwrap();
        let bytes = fs::read(fixture()).unwrap();
        drop(cache.model(bytes.clone(), import).unwrap());
        // Corrupt a generated output, then bind its digest. Database::open must
        // still reject it rather than treating a matching digest as a schema check.
        fs::write(&cache.database, b"not a DuckDB database").unwrap();
        let mut manifest = fs::read(&cache.manifest).unwrap();
        manifest[HEADER.len() + 32..].copy_from_slice(&hash_file(&cache.database).unwrap());
        fs::write(&cache.manifest, manifest).unwrap();
        let error = cache.model(bytes, |_| panic!("corrupt database must not import")).unwrap_err();
        assert!(error.to_string().contains("failed to open database"), "{error}");
    }

    #[test]
    fn owned_incompatible_database_rebuilds_under_the_existing_lock() {
        let directory = tempfile::tempdir().unwrap();
        let cache = Cache::new(&fixture(), Some(directory.path())).unwrap();
        let bytes = fs::read(fixture()).unwrap();
        drop(cache.model(bytes.clone(), import).unwrap());
        {
            let connection = duckdb::Connection::open(&cache.database).unwrap();
            connection
                .execute_batch(
                    "ALTER TABLE __seismograph_sql RENAME TO __seismograph_model;
                     UPDATE __seismograph_model
                     SET format = 'seismograph_model', schema_version = 11;
                     CHECKPOINT",
                )
                .unwrap();
        }
        let mut manifest = fs::read(&cache.manifest).unwrap();
        manifest[HEADER.len() + 32..].copy_from_slice(&hash_file(&cache.database).unwrap());
        fs::write(&cache.manifest, manifest).unwrap();

        let rebuilt = cache.model(bytes.clone(), import).unwrap();
        assert_eq!(count(&rebuilt), "[\"duration\"]\n[0]");
        drop(rebuilt);
        cache
            .model(bytes, |_| panic!("rebuilt compatible database must be reused"))
            .unwrap();
    }

    #[test]
    fn failed_import_leaves_no_database_or_metadata() {
        let directory = tempfile::tempdir().unwrap();
        let cache = Cache::new(&fixture(), Some(directory.path())).unwrap();
        let error = cache.model(b"invalid snapshot".to_vec(), import).unwrap_err();
        assert!(!error.to_string().is_empty());
        assert!(!cache.database.exists());
        assert!(!cache.manifest.exists());
        drop(cache.model(fs::read(fixture()).unwrap(), import).unwrap());
    }

    #[test]
    fn lock_is_exclusive_persistent_and_never_truncated() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("empty.duckdb.lock");
        let cache = Cache::new(&fixture(), Some(directory.path())).unwrap();
        let contender = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        assert!(matches!(contender.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
        drop(cache);
        contender.try_lock().unwrap();
        drop(contender);
        assert!(path.exists());
        assert_eq!(fs::metadata(path).unwrap().len(), 0);
    }
}
