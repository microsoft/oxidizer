// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Dependencies and implementation details used by macro expansions.

pub use criterion;
pub use gungraun;

pub use crate::allocation::begin as begin_allocation_measurement;
pub use crate::allocator::Allocator;
pub use crate::gungraun_perf::run as run_gungraun_perf;
pub use crate::perf::begin as begin_perf_measurement;
pub use crate::probe::{ProbeBenchmark, ProbeGroup, run_probe_groups, run_probe_groups_with};
pub use crate::runner::{EngineSet, run};
pub use crate::vtune::begin as begin_vtune_measurement;

/// Consumes the internal worker authorization token through the production runner seam.
///
/// # Errors
///
/// Returns an error string when the worker token is missing, malformed, or cannot be consumed.
#[doc(hidden)]
pub fn consume_worker_token() -> Result<(), String> {
    crate::runner::consume_worker_token().map_err(|error| error.to_string())
}

#[must_use]
// #[gamma::skip(fn_value.default, reason = "Both the original and the mutation call Criterion::default()")]
pub fn default_criterion() -> criterion::Criterion {
    criterion::Criterion::default()
}

#[doc(hidden)]
#[cfg(any(test, feature = "private-test-util"))]
pub mod artifact_admission {
    //! Hidden adapters that let integration tests exercise private artifact admission paths.

    use std::path::{Path, PathBuf};

    use crate::artifact;

    /// Maximum admitted JSON artifact size used by the production readers.
    pub const MAX_JSON_BYTES: u64 = artifact::MAX_ARTIFACT_JSON_BYTES;

    /// Creates one run directory through the production private-directory admission path.
    ///
    /// # Errors
    ///
    /// Returns an error string when the native operation fails.
    #[doc(hidden)]
    pub fn create_private_run(path: &Path) -> Result<(), String> {
        crate::artifact::ArtifactDirectory::create_private_run(path).map_err(|error| error.to_string())
    }

    /// Creates default and home-owned run directories and returns their paths.
    ///
    /// # Errors
    ///
    /// Returns an error string when the native operation fails.
    #[doc(hidden)]
    pub fn create_run(root: &Path, criterion_home: &Path, gungraun_home: &Path) -> Result<Vec<PathBuf>, String> {
        let artifacts = crate::artifact::ArtifactDirectory::create_with_homes(
            root,
            Some(criterion_home.as_os_str().to_owned()),
            Some(gungraun_home.as_os_str().to_owned()),
        )
        .map_err(|error| error.to_string())?;
        Ok(vec![
            artifacts.path().to_owned(),
            artifacts.criterion_path(),
            artifacts.gungraun_path(),
        ])
    }

    /// Keeps one admitted native file open for path-replacement and sharing tests.
    #[doc(hidden)]
    #[derive(Debug)]
    pub struct OpenFile {
        inner: artifact::RegularFile,
    }

    impl OpenFile {
        /// Returns the size observed through the admitted handle.
        ///
        /// # Errors
        ///
        /// Returns an error string when native metadata cannot be read.
        #[doc(hidden)]
        pub fn length(&self) -> Result<u64, String> {
            self.inner
                .metadata()
                .map(|metadata| metadata.length)
                .map_err(|error| error.to_string())
        }

        /// Reads the admitted handle with production metadata and stream limits.
        ///
        /// # Errors
        ///
        /// Returns an error string when the artifact is rejected or cannot be read.
        #[doc(hidden)]
        pub fn read_bounded(self, path: &Path, limit: u64) -> Result<Vec<u8>, String> {
            artifact::read_bounded_file(self.inner, path, limit, "JSON").map_err(|error| error.to_string())
        }

        /// Reads the admitted handle with only the production stream limit.
        ///
        /// # Errors
        ///
        /// Returns an error string when the stream exceeds its limit or cannot be read.
        #[doc(hidden)]
        pub fn read_bounded_stream(self, path: &Path, limit: u64) -> Result<Vec<u8>, String> {
            artifact::read_bounded_stream(self.inner, path, limit, "JSON").map_err(|error| error.to_string())
        }
    }

    /// Opens one artifact through native regular-file admission.
    ///
    /// # Errors
    ///
    /// Returns an error string when the path is not admitted as a regular file.
    #[doc(hidden)]
    pub fn open_file(path: &Path) -> Result<OpenFile, String> {
        artifact::open_regular_file(path)
            .map(|inner| OpenFile { inner })
            .map_err(|error| error.to_string())
    }

    /// Reads one JSON artifact through native admission.
    ///
    /// # Errors
    ///
    /// Returns an error string when admission, reading, or JSON parsing fails.
    #[doc(hidden)]
    pub fn read_json(path: &Path) -> Result<serde_json::Value, String> {
        artifact::read_json(path).map_err(|error| error.to_string())
    }

    /// Reads one perf artifact through native admission.
    ///
    /// # Errors
    ///
    /// Returns an error string when admission or parsing fails.
    #[doc(hidden)]
    pub fn read_perf(path: &Path, artifact_root: &Path) -> Result<(), String> {
        artifact::parse_perf(path, artifact_root, "group/case".to_owned(), "native/case".to_owned())
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// Reads one VTune artifact through native admission.
    ///
    /// # Errors
    ///
    /// Returns an error string when admission or parsing fails.
    #[doc(hidden)]
    pub fn read_vtune(path: &Path, artifact_root: &Path) -> Result<(), String> {
        artifact::parse_vtune(path, artifact_root, "group/case".to_owned(), "native/case".to_owned())
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// Reads one allocation artifact through native admission.
    ///
    /// # Errors
    ///
    /// Returns an error string when admission or parsing fails.
    #[doc(hidden)]
    pub fn read_allocation(path: &Path) -> Result<(), String> {
        crate::allocation::read_artifact(path, "native/case".to_owned(), "allocation.json".to_owned())
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// Finds summary artifacts while applying production discovery admission.
    ///
    /// # Errors
    ///
    /// Returns an error string when native discovery fails or reaches its limits.
    #[doc(hidden)]
    pub fn find_summaries(root: &Path) -> Result<Vec<PathBuf>, String> {
        artifact::find_artifact_files(root, |path| path.ends_with("summary.json")).map_err(|error| error.to_string())
    }
}
