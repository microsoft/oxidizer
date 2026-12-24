// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use std::{env, mem};

use clap::builder::{BoolishValueParser, TypedValueParser as _};

use crate::error::Error;
use crate::mode::Mode;
use crate::report::DEFAULT_REGRESSION_THRESHOLD;

pub(crate) const WORKER_MODE_ENV: &str = "METABENCH_INTERNAL_WORKER_MODE";
pub(crate) const WORKER_TOKEN_ENV: &str = "METABENCH_INTERNAL_WORKER_TOKEN";

#[derive(Debug, Default)]
struct EngineArguments {
    criterion: Vec<OsString>,
    gungraun: Vec<OsString>,
    perf: Vec<OsString>,
    vtune: Vec<OsString>,
}

impl EngineArguments {
    fn get(&self, mode: Mode) -> &[OsString] {
        match mode {
            Mode::Criterion | Mode::Allocations => &self.criterion,
            Mode::Gungraun => &self.gungraun,
            Mode::Perf => &self.perf,
            Mode::Vtune => &self.vtune,
        }
    }

    fn get_mut(&mut self, mode: Mode) -> &mut Vec<OsString> {
        match mode {
            Mode::Criterion | Mode::Allocations => &mut self.criterion,
            Mode::Gungraun => &mut self.gungraun,
            Mode::Perf => &mut self.perf,
            Mode::Vtune => &mut self.vtune,
        }
    }
}

#[derive(Debug)]
#[expect(clippy::struct_excessive_bools, reason = "independent CLI switches are represented directly")]
pub(crate) struct Arguments {
    pub(crate) modes: Vec<Mode>,
    pub(crate) help: bool,
    pub(crate) list: bool,
    pub(crate) show_engine_output: bool,
    pub(crate) failure_mode: FailureMode,
    pub(crate) no_output: bool,
    pub(crate) export_markdown: Option<PathBuf>,
    pub(crate) export_json: Option<PathBuf>,
    pub(crate) baseline: Option<PathBuf>,
    pub(crate) automatic_baseline: bool,
    pub(crate) regression_threshold: f64,
    pub(crate) timeout: Option<Duration>,
    native_args: EngineArguments,
    trailing: Vec<OsString>,
    cargo_test: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FailureMode {
    KeepGoing,
    FailFast,
}

impl Arguments {
    pub(crate) fn smoke(&self) -> bool {
        self.cargo_test
            || self.native_args.criterion.iter().any(|argument| argument == "--test")
            || self.native_args.gungraun.iter().any(|argument| argument == "--test")
    }

    pub(crate) fn parse() -> Result<Self, Error> {
        Self::parse_process(env::args_os(), |name| env::var_os(name))
    }

    fn parse_process(
        arguments: impl IntoIterator<Item = OsString>,
        environment: impl FnOnce(&str) -> Option<OsString>,
    ) -> Result<Self, Error> {
        Self::parse_from(arguments.into_iter().skip(1), environment("BENCH_ENGINE"))
    }

    pub(crate) fn args_for(&self, mode: Mode) -> &[OsString] {
        self.native_args.get(mode)
    }

    pub(crate) fn criterion_args(&self) -> &[OsString] {
        &self.native_args.criterion
    }

    pub(crate) fn finalize_native_args(&mut self, modes: &[Mode]) -> Result<(), Error> {
        if !self.trailing.is_empty() {
            let [mode] = modes else {
                return Err(Error::AmbiguousArguments(mem::take(&mut self.trailing)));
            };
            self.native_args.get_mut(*mode).append(&mut self.trailing);
        }
        if !self.native_args.criterion.is_empty()
            && !modes.contains(&Mode::Criterion)
            && !modes.contains(&Mode::Allocations)
            && !modes.contains(&Mode::Perf)
            && !modes.contains(&Mode::Vtune)
        {
            return Err(Error::ArgumentsForUnselectedEngine(Mode::Criterion.as_str()));
        }
        if !self.native_args.gungraun.is_empty() && !modes.contains(&Mode::Gungraun) {
            return Err(Error::ArgumentsForUnselectedEngine(Mode::Gungraun.as_str()));
        }
        if !self.native_args.perf.is_empty() && !modes.contains(&Mode::Perf) {
            return Err(Error::ArgumentsForUnselectedEngine(Mode::Perf.as_str()));
        }
        if !self.native_args.vtune.is_empty() && !modes.contains(&Mode::Vtune) {
            return Err(Error::ArgumentsForUnselectedEngine(Mode::Vtune.as_str()));
        }
        let force_smoke = self.smoke();
        normalize_gungraun_test_arguments(&mut self.native_args.gungraun, force_smoke)?;
        if modes.contains(&Mode::Criterion)
            || modes.contains(&Mode::Allocations)
            || modes.contains(&Mode::Perf)
            || modes.contains(&Mode::Vtune)
        {
            if !self.smoke() {
                push_argument_unique(&mut self.native_args.criterion, "--bench");
            }
            if self.smoke() {
                push_argument_unique(&mut self.native_args.criterion, "--test");
            }
            if self.list {
                push_argument_unique(&mut self.native_args.criterion, "--list");
            }
        }
        if modes.contains(&Mode::Gungraun) {
            if !self.smoke() {
                push_argument_unique(&mut self.native_args.gungraun, "--bench");
            }
            if self.smoke() {
                push_argument_unique(&mut self.native_args.gungraun, "--test");
            }
            if self.list {
                push_argument_unique(&mut self.native_args.gungraun, "--list");
            }
        }
        Ok(())
    }

    #[expect(clippy::too_many_lines, reason = "single-pass parsing preserves native argument order")]
    pub(crate) fn parse_from(arguments: impl IntoIterator<Item = OsString>, environment_engine: Option<OsString>) -> Result<Self, Error> {
        let mut selected = Vec::new();
        let mut all_engines = false;
        let mut help = false;
        let mut list = false;
        let mut show_engine_output = false;
        let mut failure_mode = None;
        let mut no_output = false;
        let mut output_base = None;
        let mut export_markdown = None;
        let mut export_json = None;
        let mut baseline = None;
        let mut automatic_baseline = true;
        let mut regression_threshold = DEFAULT_REGRESSION_THRESHOLD;
        let mut timeout = None;
        let mut engine_arguments = EngineArguments::default();
        let mut trailing = Vec::new();
        let mut cargo_test = false;
        let mut arguments = arguments.into_iter().peekable();
        if arguments.peek().is_none() {
            // Cargo invokes harness-free `cargo test --bench` binaries without --bench.
            cargo_test = true;
        }

        while let Some(argument) = arguments.next() {
            if argument == OsStr::new("--") {
                trailing.extend(arguments);
                break;
            }
            match argument.to_str() {
                Some("--criterion") => push_unique(&mut selected, Mode::Criterion),
                Some("--gungraun") => push_unique(&mut selected, Mode::Gungraun),
                Some("--perf") => push_unique(&mut selected, Mode::Perf),
                Some("--vtune") => push_unique(&mut selected, Mode::Vtune),
                Some("--allocations") => push_unique(&mut selected, Mode::Allocations),
                Some("--all-engines") => all_engines = true,
                Some("--help" | "-h") => help = true,
                Some("--list") => list = true,
                Some("--show-engine-output") => show_engine_output = true,
                Some("--fail-fast") => set_failure_mode(&mut failure_mode, FailureMode::FailFast)?,
                Some("--keep-going") => set_failure_mode(&mut failure_mode, FailureMode::KeepGoing)?,
                Some("--no-output") => {
                    if no_output {
                        return Err(Error::ConflictingOutputOptions);
                    }
                    no_output = true;
                }
                // #[gamma::skip(assign_value.default, reason = "bool Default is exactly the assigned false value")]
                Some("--no-baseline") => automatic_baseline = false,
                // Native benchmark flags are added when finalizing non-smoke invocations.
                Some("--bench") => {}
                Some("--test") => cargo_test = true,
                Some("--criterion-arg") => engine_arguments
                    .criterion
                    .push(arguments.next().ok_or(Error::MissingOptionValue("--criterion-arg"))?),
                Some("--gungraun-arg") => engine_arguments
                    .gungraun
                    .push(arguments.next().ok_or(Error::MissingOptionValue("--gungraun-arg"))?),
                Some("--perf-arg") => engine_arguments
                    .perf
                    .push(arguments.next().ok_or(Error::MissingOptionValue("--perf-arg"))?),
                Some("--vtune-arg") => engine_arguments
                    .vtune
                    .push(arguments.next().ok_or(Error::MissingOptionValue("--vtune-arg"))?),
                Some("--export-md") => export_markdown = Some(next_path(&mut arguments, "--export-md")?),
                Some("--export-json") => export_json = Some(next_path(&mut arguments, "--export-json")?),
                Some("--output") => output_base = Some(next_path(&mut arguments, "--output")?),
                Some("--baseline") => baseline = Some(next_path(&mut arguments, "--baseline")?),
                Some("--timeout") => {
                    timeout = Some(parse_duration(&arguments.next().ok_or(Error::MissingOptionValue("--timeout"))?)?);
                }
                Some("--regression-threshold") => {
                    regression_threshold = parse_threshold(&arguments.next().ok_or(Error::MissingOptionValue("--regression-threshold"))?)?;
                }
                Some(value) if value.starts_with("--criterion-arg=") => {
                    engine_arguments.criterion.push(value["--criterion-arg=".len()..].into());
                }
                Some(value) if value.starts_with("--gungraun-arg=") => {
                    engine_arguments.gungraun.push(value["--gungraun-arg=".len()..].into());
                }
                Some(value) if value.starts_with("--perf-arg=") => {
                    engine_arguments.perf.push(value["--perf-arg=".len()..].into());
                }
                Some(value) if value.starts_with("--vtune-arg=") => {
                    engine_arguments.vtune.push(value["--vtune-arg=".len()..].into());
                }
                Some(value) if value.starts_with("--export-md=") => {
                    export_markdown = Some(value["--export-md=".len()..].into());
                }
                Some(value) if value.starts_with("--export-json=") => {
                    export_json = Some(value["--export-json=".len()..].into());
                }
                Some(value) if value.starts_with("--output=") => {
                    output_base = Some(value["--output=".len()..].into());
                }
                Some(value) if value.starts_with("--baseline=") => {
                    baseline = Some(value["--baseline=".len()..].into());
                }
                Some(value) if value.starts_with("--timeout=") => {
                    timeout = Some(parse_duration(OsStr::new(&value["--timeout=".len()..]))?);
                }
                Some(value) if value.starts_with("--regression-threshold=") => {
                    regression_threshold = parse_threshold(OsStr::new(&value["--regression-threshold=".len()..]))?;
                }
                _ => return Err(Error::UnknownOption(argument)),
            }
        }

        if all_engines && !selected.is_empty() {
            return Err(Error::ConflictingModes);
        }
        if !automatic_baseline && baseline.is_some() {
            return Err(Error::ConflictingBaselineOptions);
        }
        if no_output && (output_base.is_some() || export_markdown.is_some() || export_json.is_some()) {
            return Err(Error::ConflictingOutputOptions);
        }
        if let Some(base) = output_base {
            if export_markdown.is_some() || export_json.is_some() {
                return Err(Error::ConflictingOutputOptions);
            }
            export_markdown = Some(base.with_extension("md"));
            export_json = Some(base.with_extension("json"));
        }
        if let (Some(markdown), Some(json)) = (&export_markdown, &export_json)
            && paths_alias(markdown, json)
        {
            return Err(Error::ConflictingOutputOptions);
        }

        if selected.is_empty()
            && !all_engines
            && let Some(value) = environment_engine
        {
            selected.push(Mode::from_os_str(&value)?);
        }
        let modes = if all_engines {
            Mode::ALL.to_vec()
        } else if selected.is_empty() {
            Mode::default_set()
        } else {
            selected
        };
        Ok(Self {
            modes,
            help,
            list,
            show_engine_output,
            failure_mode: failure_mode.unwrap_or(FailureMode::KeepGoing),
            no_output,
            export_markdown,
            export_json,
            baseline,
            automatic_baseline,
            regression_threshold,
            timeout,
            native_args: engine_arguments,
            trailing,
            cargo_test,
        })
    }
}

pub(crate) fn paths_alias(left: &Path, right: &Path) -> bool {
    paths_alias_with(left, right, path_metadata, metadata_identifies_same_file, resolved_path)
}

fn path_metadata(path: &Path) -> std::io::Result<std::fs::Metadata> {
    #[cfg(test)]
    if TEST_RESOLUTION_HOOKS.get().is_some() {
        return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
    }
    path.metadata()
}

#[cfg(test)]
pub(super) fn with_in_memory_paths<R>(run: impl FnOnce() -> R) -> R {
    struct Reset(Option<TestResolutionHooks>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_RESOLUTION_HOOKS.set(self.0);
        }
    }
    let reset = Reset(TEST_RESOLUTION_HOOKS.replace(Some(TestResolutionHooks {
        current_directory: || Ok(PathBuf::from(std::path::MAIN_SEPARATOR_STR)),
        exists: |_| true,
        canonicalize: |path| Ok(path.to_owned()),
    })));
    let result = run();
    drop(reset);
    result
}

fn paths_alias_with<M>(
    left: &Path,
    right: &Path,
    mut metadata: impl FnMut(&Path) -> std::io::Result<M>,
    same_file: impl FnOnce(&M, &M) -> bool,
    mut resolve: impl FnMut(&Path) -> Option<PathBuf>,
) -> bool {
    if left == right {
        return true;
    }
    if let (Ok(left_metadata), Ok(right_metadata)) = (metadata(left), metadata(right))
        && same_file(&left_metadata, &right_metadata)
    {
        return true;
    }
    resolve(left).zip(resolve(right)).is_some_and(|(left, right)| left == right)
}

fn resolved_path(path: &Path) -> Option<PathBuf> {
    resolved_path_with(path, resolve_current_directory, resolve_path_exists, resolve_canonical_path)
}

fn resolve_current_directory() -> std::io::Result<PathBuf> {
    #[cfg(test)]
    if let Some(hooks) = TEST_RESOLUTION_HOOKS.get() {
        return (hooks.current_directory)();
    }
    env::current_dir()
}

fn resolve_path_exists(path: &Path) -> bool {
    #[cfg(test)]
    let path = ResolutionPath(path);
    path.exists()
}

#[cfg(test)]
struct ResolutionPath<'a>(&'a Path);

#[cfg(test)]
impl ResolutionPath<'_> {
    fn exists(&self) -> bool {
        TEST_RESOLUTION_HOOKS
            .get()
            .map_or_else(|| self.0.exists(), |hooks| (hooks.exists)(self.0))
    }
}

fn resolve_canonical_path(path: &Path) -> std::io::Result<PathBuf> {
    #[cfg(test)]
    if let Some(hooks) = TEST_RESOLUTION_HOOKS.get() {
        return (hooks.canonicalize)(path);
    }
    path.canonicalize()
}

#[cfg(test)]
#[derive(Clone, Copy)]
struct TestResolutionHooks {
    current_directory: fn() -> std::io::Result<PathBuf>,
    exists: fn(&Path) -> bool,
    canonicalize: fn(&Path) -> std::io::Result<PathBuf>,
}

#[cfg(test)]
thread_local! {
    static TEST_RESOLUTION_HOOKS: std::cell::Cell<Option<TestResolutionHooks>> = const { std::cell::Cell::new(None) };
}

fn resolved_path_with(
    path: &Path,
    current_dir: impl FnOnce() -> std::io::Result<PathBuf>,
    mut exists: impl FnMut(&Path) -> bool,
    canonicalize: impl FnOnce(&Path) -> std::io::Result<PathBuf>,
) -> Option<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        current_dir().ok()?.join(path)
    };
    let normalized = normalize_path(&absolute);
    let mut existing = normalized.as_path();
    let mut suffix = Vec::new();
    while !exists(existing) {
        suffix.push(existing.file_name()?.to_owned());
        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        // #[gamma::skip(try.propagate_to_unwrap, reason = "the preceding successful file_name proves this path is not a root or empty path and therefore has a parent")]
        existing = existing.parent()?;
    }
    let mut resolved = canonicalize(existing).ok()?;
    for component in suffix.iter().rev() {
        resolved.push(component);
    }
    Some(normalize_path(&resolved))
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir if normalized.file_name().is_some() => {
                normalized.pop();
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

#[cfg(unix)]
fn metadata_identifies_same_file(left: &std::fs::Metadata, right: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    same_file_identity((left.dev(), left.ino()), (right.dev(), right.ino()))
}

#[cfg(unix)]
fn same_file_identity(left: (u64, u64), right: (u64, u64)) -> bool {
    left == right
}

#[cfg(not(unix))]
fn metadata_identifies_same_file(_left: &std::fs::Metadata, _right: &std::fs::Metadata) -> bool {
    false
}

fn next_path(arguments: &mut impl Iterator<Item = OsString>, option: &'static str) -> Result<PathBuf, Error> {
    arguments.next().map(PathBuf::from).ok_or(Error::MissingOptionValue(option))
}

fn set_failure_mode(current: &mut Option<FailureMode>, requested: FailureMode) -> Result<(), Error> {
    if current.is_some_and(|value| value != requested) {
        Err(Error::ConflictingFailureModes)
    } else {
        *current = Some(requested);
        Ok(())
    }
}

fn push_unique(values: &mut Vec<Mode>, value: Mode) {
    if !values.contains(&value) {
        values.push(value);
    }
}

fn push_argument_unique(arguments: &mut Vec<OsString>, argument: &str) {
    if !arguments.iter().any(|current| current == OsStr::new(argument)) {
        arguments.push(argument.into());
    }
}

fn normalize_gungraun_test_arguments(arguments: &mut [OsString], force_smoke: bool) -> Result<(), Error> {
    let mut smoke = force_smoke;
    for argument in arguments.iter() {
        if !argument.as_encoded_bytes().starts_with(b"--test=") {
            continue;
        }
        let value = argument
            .to_str()
            .and_then(|argument| argument.strip_prefix("--test="))
            .ok_or_else(|| Error::InvalidGungraunTestArgument(argument.clone()))?;
        // Use the same boolean parser as Gungraun.
        smoke |= BoolishValueParser::new()
            .parse_ref(
                &clap::Command::new({
                    // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "BoolishValueParser uses the command name only in its diagnostic context; this caller discards every clap error and returns the original argument unchanged")]
                    "gungraun"
                }),
                None,
                OsStr::new(value),
            )
            .map_err(|_error| Error::InvalidGungraunTestArgument(argument.clone()))?;
    }
    for argument in arguments {
        if argument.as_encoded_bytes().starts_with(b"--test=") {
            *argument = if smoke { "--test" } else { "--test=false" }.into();
        }
    }
    Ok(())
}

fn parse_threshold(value: &OsStr) -> Result<f64, Error> {
    let text = value.to_string_lossy();
    let threshold = text
        .parse::<f64>()
        .map_err(|_error| Error::InvalidThreshold(text.clone().into_owned()))?;
    if threshold.is_finite() && threshold >= 0.0 {
        Ok(threshold)
    } else {
        Err(Error::InvalidThreshold(text.into_owned()))
    }
}

fn parse_duration(value: &OsStr) -> Result<Duration, Error> {
    let text = value.to_string_lossy();
    let (number, multiplier) = if let Some(number) = text.strip_suffix("ms") {
        (number, 1)
    } else if let Some(number) = text.strip_suffix('s') {
        (number, 1_000)
    } else if let Some(number) = text.strip_suffix('m') {
        (number, 60_000)
    } else if let Some(number) = text.strip_suffix('h') {
        (number, 3_600_000)
    } else {
        return Err(Error::InvalidTimeout(text.into_owned()));
    };
    // #[gamma::skip(logical.or_remove_left, reason = "an empty number fails the following u64 parse and returns the same InvalidTimeout with the same original input")]
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::InvalidTimeout(text.into_owned()));
    }
    let amount = number
        .parse::<u64>()
        .map_err(|_error| Error::InvalidTimeout(text.clone().into_owned()))?;
    let milliseconds = amount
        .checked_mul(multiplier)
        .filter(|value| *value > 0)
        .ok_or_else(|| Error::InvalidTimeout(text.into_owned()))?;
    Ok(Duration::from_millis(milliseconds))
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    #[test]
    #[cfg(unix)]
    fn file_identity_requires_both_device_and_inode() {
        assert!(super::same_file_identity((3, 19), (3, 19)));
        assert!(!super::same_file_identity((3, 19), (4, 19)));
        assert!(!super::same_file_identity((3, 19), (3, 20)));
    }

    #[test]
    #[cfg(unix)]
    fn argument_validation_rejects_hard_linked_output_paths() {
        let directory = tempfile::tempdir().unwrap();
        let markdown = directory.path().join("report.md");
        let json = directory.path().join("report.json");
        std::fs::write(&markdown, b"").unwrap();
        std::fs::hard_link(&markdown, &json).unwrap();

        assert!(matches!(
            Arguments::parse_from(
                [
                    OsString::from("--export-md"),
                    markdown.into_os_string(),
                    OsString::from("--export-json"),
                    json.into_os_string(),
                ],
                None,
            ),
            Err(Error::ConflictingOutputOptions)
        ));
    }

    #[test]
    fn actual_path_resolution_retains_declared_identity_and_native_errors_without_filesystem_observation() {
        struct Restore(Option<TestResolutionHooks>);
        impl Drop for Restore {
            fn drop(&mut self) {
                TEST_RESOLUTION_HOOKS.set(self.0);
            }
        }
        fn root() -> PathBuf {
            if cfg!(windows) {
                PathBuf::from(r"C:\canonical")
            } else {
                PathBuf::from(std::path::MAIN_SEPARATOR_STR).join("canonical")
            }
        }
        let _restore = Restore(TEST_RESOLUTION_HOOKS.replace(Some(TestResolutionHooks {
            current_directory: || Ok(root()),
            exists: |path| path == root(),
            canonicalize: |path| {
                assert_eq!(path, root());
                Ok(root().join("resolved"))
            },
        })));
        assert_eq!(
            resolved_path(Path::new("first").join("second").as_path()),
            Some(root().join("resolved").join("first").join("second"))
        );
        TEST_RESOLUTION_HOOKS.set(Some(TestResolutionHooks {
            current_directory: || Err(std::io::Error::from_raw_os_error(5)),
            exists: |_| panic!("failed working-directory observation must short-circuit"),
            canonicalize: |_| panic!("failed working-directory observation must short-circuit"),
        }));
        assert_eq!(resolved_path(Path::new("declared")), None);
    }

    #[test]
    fn boolish_command_name_changes_only_discarded_error_context() {
        for value in [
            "true", "false", "yes", "no", "y", "n", "1", "0", "on", "off", "TRUE", "TrUe", "", "xyzzy",
        ] {
            let parse = |command: &'static str| {
                BoolishValueParser::new()
                    .parse_ref(&clap::Command::new(command), None, OsStr::new(value))
                    .map_err(|_error| ())
            };
            assert_eq!(parse("gungraun"), parse(""));
            assert_eq!(parse("gungraun"), parse("xyzzy"));
        }
    }

    #[test]
    fn path_resolution_retains_missing_suffix_order_and_failure_policy() {
        let working = if cfg!(windows) {
            PathBuf::from(r"C:\working")
        } else {
            PathBuf::from(std::path::MAIN_SEPARATOR_STR).join("working")
        };
        let input = Path::new("existing").join("first").join("second");
        let existing = working.join("existing");
        let mut visited = Vec::new();
        let result = resolved_path_with(
            &input,
            || Ok(working.clone()),
            |path| {
                visited.push(path.to_owned());
                path == existing
            },
            |path| {
                assert_eq!(path, existing);
                Ok(working.join("physical"))
            },
        );
        assert_eq!(result, Some(working.join("physical").join("first").join("second")));
        assert_eq!(
            visited,
            [existing.join("first").join("second"), existing.join("first"), existing.clone()]
        );
        let result = resolved_path_with(
            &existing,
            || panic!("absolute path needs no current directory"),
            |_| true,
            |path| Ok(path.to_owned()),
        );
        assert_eq!(result, Some(existing.clone()));
        assert!(
            resolved_path_with(
                &input,
                || Err(std::io::Error::other("no current directory")),
                |_| panic!("no directory"),
                |_| panic!("no directory")
            )
            .is_none()
        );
        assert!(
            resolved_path_with(
                &existing,
                || panic!("absolute path"),
                |_| true,
                |_| Err(std::io::Error::other("canonicalize refused"))
            )
            .is_none()
        );
        assert!(resolved_path_with(&existing, || panic!("absolute path"), |_| false, |_| panic!("no existing ancestor")).is_none());
    }

    #[test]
    fn path_alias_preserves_metadata_short_circuit_and_resolved_fallback() {
        let left = Path::new("left");
        let right = Path::new("right");
        assert!(paths_alias_with::<u8>(
            left,
            left,
            |_| panic!("identical path"),
            |_, _| panic!("identical path"),
            |_| panic!("identical path")
        ));
        assert!(paths_alias_with(
            left,
            right,
            |_| Ok(7),
            |first, second| {
                assert_eq!((*first, *second), (7, 7));
                true
            },
            |_| panic!("same native file")
        ));
        for (first, second, expected) in [
            (Some("canonical"), Some("canonical"), true),
            (Some("canonical"), Some("other"), false),
            (None, Some("canonical"), false),
            (Some("canonical"), None, false),
        ] {
            let mut resolved = Vec::new();
            let actual = paths_alias_with::<u8>(
                left,
                right,
                |_| Err(std::io::Error::other("no metadata")),
                |_, _| panic!("failed metadata"),
                |path| {
                    resolved.push(path.to_owned());
                    if path == left {
                        first.map(PathBuf::from)
                    } else {
                        assert_eq!(path, right);
                        second.map(PathBuf::from)
                    }
                },
            );
            assert_eq!(actual, expected);
            assert_eq!(resolved, [left, right]);
        }
    }

    #[test]
    fn process_arguments_skip_only_the_program_and_read_bench_engine() {
        let arguments = Arguments::parse_process(["program.exe", "--vtune", "--show-engine-output"].map(OsString::from), |name| {
            assert_eq!(name, "BENCH_ENGINE");
            None
        })
        .unwrap();
        assert_eq!(arguments.modes, [Mode::Vtune]);
        assert!(arguments.show_engine_output);
        let arguments = Arguments::parse_process([OsString::from("program.exe")], |name| {
            assert_eq!(name, "BENCH_ENGINE");
            Some("perf".into())
        })
        .unwrap();
        assert_eq!(arguments.modes, [Mode::Perf]);
    }

    #[test]
    fn native_argument_selection() {
        use super::*;
        for (option, mode) in [
            ("--criterion-arg", Mode::Criterion),
            ("--gungraun-arg", Mode::Gungraun),
            ("--perf-arg", Mode::Perf),
            ("--vtune-arg", Mode::Vtune),
        ] {
            for selected in Mode::ALL {
                let mut arguments =
                    Arguments::parse_from([format!("--{}", selected.as_str()).into(), option.into(), "native".into()], None).unwrap();
                let accepted = mode == selected || (mode == Mode::Criterion && selected != Mode::Gungraun);
                assert_eq!(arguments.finalize_native_args(&[selected]).is_ok(), accepted, "{option}/{selected}");
                if accepted {
                    assert_eq!(arguments.args_for(mode)[0], "native");
                }
            }
        }
        let mut empty = Arguments::parse_from(["--gungraun".into()], None).unwrap();
        empty.finalize_native_args(&[Mode::Gungraun]).unwrap();
        assert!(empty.criterion_args().is_empty());
        for option in ["--perf-arg", "--vtune-arg"] {
            assert!(matches!(
                Arguments::parse_from([option.into()], None),
                Err(Error::MissingOptionValue(found)) if found == option
            ));
        }
        let arguments = Arguments::parse_from(["--perf".into(), "--perf-arg=--event=cycles".into()], None).unwrap();
        assert_eq!(arguments.args_for(Mode::Perf), [OsString::from("--event=cycles")]);
    }

    #[test]
    fn argument_modes_outputs_and_numbers() {
        use super::*;
        assert_eq!(Arguments::parse_from(["--all-engines".into()], None).unwrap().modes, Mode::ALL);
        assert_eq!(
            Arguments::parse_from(["--no-output".into()], None).unwrap().modes,
            Mode::default_set()
        );
        let expected = if cfg!(target_os = "linux") {
            vec![Mode::Criterion, Mode::Gungraun, Mode::Allocations]
        } else {
            vec![Mode::Criterion, Mode::Allocations]
        };
        assert_eq!(Mode::default_set(), expected);
        for mode in Mode::ALL {
            assert_eq!(mode.to_string(), mode.as_str());
        }
        assert_eq!(
            Arguments::parse_from(["--perf".into()], Some("vtune".into())).unwrap().modes,
            [Mode::Perf]
        );
        for output in ["--output", "--export-json", "--export-md"] {
            assert!(matches!(
                Arguments::parse_from(["--no-output".into(), output.into(), "report".into()], None,),
                Err(Error::ConflictingOutputOptions)
            ));
        }
        assert!(matches!(
            Arguments::parse_from(["--no-output".into(), "--no-output".into()], None),
            Err(Error::ConflictingOutputOptions)
        ));
        assert_eq!(
            Arguments::parse_from(["--all-engines".into()], Some("not-an-engine".into()))
                .unwrap()
                .modes,
            Mode::ALL
        );
        assert!(matches!(
            Arguments::parse_from(["--output".into(), "report".into(), "--export-md".into(), "other".into()], None,),
            Err(Error::ConflictingOutputOptions)
        ));
        for option in ["--timeout=bad", "--timeout=s", "--regression-threshold=bad"] {
            Arguments::parse_from([option.into()], None).unwrap_err();
        }
        for text in ["ms", "s", "m", "h", "18446744073709551616s"] {
            parse_duration(OsStr::new(text)).unwrap_err();
        }
        let arguments = Arguments::parse_from(["--no-baseline".into()], None).unwrap();
        assert!(!arguments.automatic_baseline);
    }

    #[test]
    fn lexical_path_normalization() {
        use std::path::PathBuf;

        use super::normalize_path;
        for (input, output) in [
            (&["a", ".", "b", "..", "c"][..], &["a", "c"][..]),
            (&["..", "a", "..", "b"][..], &["..", "b"][..]),
            (&["..", "..", "a"][..], &["..", "..", "a"][..]),
            (&[".", "a"][..], &["a"][..]),
        ] {
            assert_eq!(
                normalize_path(&input.iter().collect::<PathBuf>()),
                output.iter().collect::<PathBuf>()
            );
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn invalid_engine_encoding() {
        #[cfg(windows)]
        let value = {
            use std::os::windows::ffi::OsStringExt as _;
            std::ffi::OsString::from_wide(&[0xd800])
        };
        #[cfg(unix)]
        let value = {
            use std::os::unix::ffi::OsStringExt as _;
            std::ffi::OsString::from_vec(vec![0xff])
        };
        assert!(matches!(super::Mode::from_os_str(&value), Err(super::Error::InvalidMode(_))));
    }

    use super::*;

    fn parse(arguments: &[&str], environment: Option<&str>) -> Result<Arguments, Error> {
        Arguments::parse_from(arguments.iter().map(OsString::from), environment.map(OsString::from))
    }

    fn error(arguments: &[&str]) -> String {
        parse(arguments, None).unwrap_err().to_string()
    }

    fn assert_float_eq(actual: f64, expected: f64) {
        assert!((actual - expected).abs() <= f64::EPSILON);
    }

    #[test]
    fn parses_native_engine_selection_and_arguments() {
        let mut arguments = Arguments::parse_from(
            [
                "--criterion".into(),
                "--criterion-arg".into(),
                "--sample-size".into(),
                "--criterion-arg=20".into(),
            ],
            None,
        )
        .unwrap();
        arguments.finalize_native_args(&[Mode::Criterion]).unwrap();

        assert_eq!(arguments.modes, [Mode::Criterion]);
        assert!(arguments.args_for(Mode::Criterion).contains(&"--bench".into()));
        assert!(arguments.args_for(Mode::Criterion).contains(&"--sample-size".into()));
    }

    #[test]
    fn parses_gungraun_selection() {
        let arguments = Arguments::parse_from(["--gungraun".into(), "--gungraun-arg".into(), "--baseline".into()], None).unwrap();
        assert_eq!(arguments.modes, [Mode::Gungraun]);
        assert_eq!(arguments.args_for(Mode::Gungraun), ["--baseline"]);
    }

    #[test]
    fn gungraun_bench_flag_follows_measurement_intent() {
        for (options, expected) in [
            (&[][..], &["--test"][..]),
            (&["--gungraun"][..], &["--bench"][..]),
            (&["--gungraun", "--bench"][..], &["--bench"][..]),
            (&["--gungraun", "--test"][..], &["--test"][..]),
            (&["--gungraun", "--bench", "--test"][..], &["--test"][..]),
            (&["--gungraun", "--gungraun-arg=--bench"][..], &["--bench"][..]),
            (&["--gungraun", "--gungraun-arg=--test"][..], &["--test"][..]),
            (&["--gungraun", "--gungraun-arg=--test=true"][..], &["--test"][..]),
            (&["--gungraun", "--gungraun-arg=--test=false"][..], &["--test=false", "--bench"][..]),
            (&["--gungraun", "--gungraun-arg", "--test=true"][..], &["--test"][..]),
            (&["--gungraun", "--", "--bench"][..], &["--bench"][..]),
            (&["--gungraun", "--", "--test"][..], &["--test"][..]),
            (&["--gungraun", "--", "--test=true"][..], &["--test"][..]),
            (&["--gungraun", "--", "--test=false"][..], &["--test=false", "--bench"][..]),
            (&["--gungraun", "--list"][..], &["--bench", "--list"][..]),
            (
                &["--gungraun", "--list", "--gungraun-arg=--test=true"][..],
                &["--test", "--list"][..],
            ),
            (
                &["--gungraun", "--list", "--gungraun-arg=--test=false"][..],
                &["--test=false", "--bench", "--list"][..],
            ),
            (&["--gungraun", "--test", "--list"][..], &["--test", "--list"][..]),
        ] {
            let mut arguments = parse(options, None).unwrap();
            arguments.finalize_native_args(&[Mode::Gungraun]).unwrap();
            assert_eq!(arguments.args_for(Mode::Gungraun), expected);
        }
    }

    #[test]
    fn gungraun_test_values_match_native_boolean_spellings() {
        for (values, smoke, expected) in [
            (&["y", "yes", "t", "true", "on", "1", "TRUE", "YeS"][..], true, &["--test"][..]),
            (
                &["n", "no", "f", "false", "off", "0", "FALSE", "oFf"][..],
                false,
                &["--test=false", "--bench"][..],
            ),
        ] {
            for value in values {
                let option = format!("--gungraun-arg=--test={value}");
                let mut arguments = parse(&["--gungraun", &option], None).unwrap();
                arguments.finalize_native_args(&[Mode::Gungraun]).unwrap();
                assert_eq!(arguments.smoke(), smoke, "{value}");
                assert_eq!(arguments.args_for(Mode::Gungraun), expected, "{value}");
                assert_eq!(arguments.criterion_args(), &[] as &[OsString]);
            }
        }
    }

    #[test]
    fn gungraun_test_values_follow_shared_smoke_intent() {
        for (options, criterion) in [
            (&["--gungraun", "--test", "--gungraun-arg=--test=false"][..], &[][..]),
            (&["--gungraun", "--gungraun-arg=--test=off", "--test"][..], &[][..]),
            (&["--gungraun", "--test", "--", "--test=0"][..], &[][..]),
            (&["--criterion", "--gungraun", "--gungraun-arg=--test=yes"][..], &["--test"][..]),
            (
                &["--criterion", "--gungraun", "--criterion-arg=--test", "--gungraun-arg=--test=false"][..],
                &["--test"][..],
            ),
        ] {
            let mut arguments = parse(options, None).unwrap();
            arguments.finalize_native_args(&arguments.modes.clone()).unwrap();
            assert!(arguments.smoke());
            assert_eq!(arguments.args_for(Mode::Gungraun), ["--test"]);
            assert_eq!(arguments.criterion_args(), criterion);
        }
    }

    #[test]
    fn gungraun_test_normalization_preserves_other_arguments_and_is_repeatable() {
        for (value, expected) in [
            ("Yes", &["--baseline=before", "--test", "checksum", "--list"][..]),
            ("off", &["--baseline=before", "--test=false", "checksum", "--bench", "--list"][..]),
        ] {
            let option = format!("--gungraun-arg=--test={value}");
            let mut arguments = parse(
                &[
                    "--gungraun",
                    "--gungraun-arg=--baseline=before",
                    &option,
                    "--gungraun-arg=checksum",
                    "--list",
                ],
                None,
            )
            .unwrap();
            for _ in 0..2 {
                arguments.finalize_native_args(&[Mode::Gungraun]).unwrap();
                assert_eq!(arguments.args_for(Mode::Gungraun), expected);
            }
        }
    }

    #[test]
    fn mixed_gungraun_test_values_follow_combined_smoke_intent() {
        for values in [
            ["--test=true", "--test=false"],
            ["--test=false", "--test=true"],
            ["--test=off", "--test=yes"],
            ["--test", "--test=false"],
        ] {
            let mut arguments = parse(
                &[
                    "--criterion",
                    "--gungraun",
                    "--gungraun-arg",
                    values[0],
                    "--gungraun-arg",
                    values[1],
                ],
                None,
            )
            .unwrap();
            for _ in 0..2 {
                arguments.finalize_native_args(&[Mode::Criterion, Mode::Gungraun]).unwrap();
                assert!(arguments.smoke());
                assert_eq!(arguments.args_for(Mode::Gungraun), ["--test", "--test"]);
                assert_eq!(arguments.criterion_args(), ["--test"]);
            }
        }
    }

    #[test]
    fn gungraun_test_validation_does_not_partially_normalize_arguments() {
        let mut arguments = parse(
            &[
                "--gungraun",
                "--gungraun-arg=--test=true",
                "--gungraun-arg=--test=off",
                "--gungraun-arg=--test=maybe",
            ],
            None,
        )
        .unwrap();
        for _ in 0..2 {
            assert!(matches!(
                arguments.finalize_native_args(&[Mode::Gungraun]).unwrap_err(),
                Error::InvalidGungraunTestArgument(actual) if actual == OsStr::new("--test=maybe")
            ));
            assert_eq!(arguments.args_for(Mode::Gungraun), ["--test=true", "--test=off", "--test=maybe"]);
        }
    }

    #[test]
    fn invalid_gungraun_test_values_fail_before_worker_launch() {
        for value in ["", "maybe", "2", "true=false", " true", "false "] {
            let native_argument = format!("--test={value}");
            let mut arguments = parse(&["--gungraun", "--test", "--gungraun-arg", &native_argument], None).unwrap();
            assert!(matches!(
                arguments.finalize_native_args(&[Mode::Gungraun]).unwrap_err(),
                Error::InvalidGungraunTestArgument(actual) if actual == OsStr::new(&native_argument)
            ));
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn non_unicode_gungraun_test_values_are_rejected() {
        #[cfg(unix)]
        let native_argument = {
            use std::os::unix::ffi::OsStringExt as _;
            OsString::from_vec(b"--test=\xff".to_vec())
        };
        #[cfg(windows)]
        let native_argument = {
            use std::os::windows::ffi::OsStringExt as _;
            let mut value: Vec<u16> = "--test=".encode_utf16().collect();
            value.push(0xd800);
            OsString::from_wide(&value)
        };
        let mut arguments = Arguments::parse_from(["--gungraun".into(), "--gungraun-arg".into(), native_argument.clone()], None).unwrap();
        assert!(matches!(
            arguments.finalize_native_args(&[Mode::Gungraun]).unwrap_err(),
            Error::InvalidGungraunTestArgument(actual) if actual == native_argument
        ));
    }

    #[test]
    fn environment_selected_gungraun_measurements_enable_bench_mode() {
        let mut arguments = parse(&["--no-output"], Some("gungraun")).unwrap();
        arguments.finalize_native_args(&[Mode::Gungraun]).unwrap();
        assert_eq!(arguments.args_for(Mode::Gungraun), ["--bench"]);
    }

    #[test]
    fn parses_perf_selection_and_arguments() {
        let mut arguments = Arguments::parse_from(["--perf".into(), "--perf-arg".into(), "--event=cpu-clock".into()], None).unwrap();
        arguments.finalize_native_args(&[Mode::Perf]).unwrap();

        assert_eq!(arguments.modes, [Mode::Perf]);
        assert_eq!(arguments.args_for(Mode::Perf), ["--event=cpu-clock"]);
        assert_eq!(arguments.criterion_args(), ["--bench"]);
    }

    #[test]
    fn parses_vtune_selection_and_arguments() {
        let mut arguments = Arguments::parse_from(["--vtune".into(), "--vtune-arg".into(), "-knob".into()], None).unwrap();
        arguments.finalize_native_args(&[Mode::Vtune]).unwrap();

        assert_eq!(arguments.modes, [Mode::Vtune]);
        assert_eq!(arguments.args_for(Mode::Vtune), ["-knob"]);
        assert_eq!(arguments.criterion_args(), ["--bench"]);
    }

    #[test]
    fn parses_vtune_arg_equals_form() {
        let arguments = Arguments::parse_from(["--vtune".into(), "--vtune-arg=-knob".into()], None).unwrap();

        assert_eq!(arguments.args_for(Mode::Vtune), ["-knob"]);
    }

    #[test]
    fn vtune_only_selection_permits_criterion_arguments() {
        // Vtune internally probes with Criterion, so criterion arguments must
        // remain accepted even when only `Mode::Vtune` is selected.
        let mut arguments = Arguments::parse_from(["--vtune".into(), "--criterion-arg=--quick".into()], None).unwrap();

        arguments.finalize_native_args(&[Mode::Vtune]).unwrap();
        assert!(arguments.criterion_args().contains(&"--quick".into()));
    }

    #[test]
    fn rejects_removed_valgrind_selector() {
        assert!(matches!(
            Arguments::parse_from(["--valgrind".into()], None),
            Err(Error::UnknownOption(_))
        ));
    }

    #[test]
    fn smoke_intent_covers_cargo_and_forwarded_native_arguments() {
        for options in [
            &[][..],
            &["--test"][..],
            &["--criterion", "--criterion-arg=--test"][..],
            &["--allocations", "--", "--test"][..],
        ] {
            let mut arguments = Arguments::parse_from(options.iter().map(OsString::from), None).unwrap();
            arguments.finalize_native_args(&arguments.modes.clone()).unwrap();
            assert!(arguments.smoke());
            assert!(arguments.criterion_args().contains(&"--test".into()));
            assert!(!arguments.criterion_args().contains(&"--bench".into()));
        }
        for options in [&["--bench"][..], &["--criterion"][..], &["--allocations"][..]] {
            let mut arguments = Arguments::parse_from(options.iter().map(OsString::from), None).unwrap();
            arguments.finalize_native_args(&arguments.modes.clone()).unwrap();
            assert!(!arguments.smoke());
            assert!(arguments.criterion_args().contains(&"--bench".into()));
        }
    }

    #[test]
    fn defaults_exclude_opt_in_perf_and_keep_going() {
        let arguments = parse(&[], None).unwrap();

        assert_eq!(arguments.modes, Mode::default_set());
        assert_eq!(arguments.failure_mode, FailureMode::KeepGoing);
        assert!(!arguments.help);
        assert!(!arguments.list);
        assert!(!arguments.show_engine_output);
        assert!(!arguments.no_output);
        assert!(arguments.export_markdown.is_none());
        assert!(arguments.export_json.is_none());
        assert!(arguments.baseline.is_none());
        assert!(arguments.timeout.is_none());
        assert!(arguments.automatic_baseline);
        assert_float_eq(arguments.regression_threshold, DEFAULT_REGRESSION_THRESHOLD);
    }

    #[test]
    fn environment_selects_one_engine() {
        assert_eq!(parse(&[], Some("criterion")).unwrap().modes, [Mode::Criterion]);
        assert_eq!(parse(&[], Some("perf")).unwrap().modes, [Mode::Perf]);
        assert_eq!(parse(&[], Some("vtune")).unwrap().modes, [Mode::Vtune]);
        assert_eq!(parse(&[], Some("allocations")).unwrap().modes, [Mode::Allocations]);
        assert!(matches!(parse(&[], Some("unknown")), Err(Error::InvalidMode(_))));
    }

    #[test]
    fn explicit_selector_takes_precedence_over_environment() {
        assert_eq!(parse(&["--gungraun"], Some("criterion")).unwrap().modes, [Mode::Gungraun]);
    }

    #[test]
    fn rejects_conflicting_modes_and_failure_modes() {
        assert_eq!(
            error(&["--all-engines", "--criterion"]),
            "--all-engines cannot be combined with individual engine selectors"
        );
        assert_eq!(
            error(&["--fail-fast", "--keep-going"]),
            "--fail-fast cannot be combined with --keep-going"
        );
    }

    #[test]
    fn rejects_conflicting_baseline_and_output_options() {
        assert!(matches!(
            parse(&["--baseline", "old.json", "--no-baseline"], None),
            Err(Error::ConflictingBaselineOptions)
        ));
        for options in [
            &["--no-output", "--output", "report"][..],
            &["--output", "report", "--export-json", "other.json"],
            &["--export-json", "report", "--export-md", "report"],
        ] {
            assert!(matches!(parse(options, None), Err(Error::ConflictingOutputOptions)));
        }
    }

    #[test]
    fn derives_output_extensions() {
        for options in [&["--output", "reports/latest"][..], &["--output=reports/latest"][..]] {
            let arguments = parse(options, None).unwrap();
            assert_eq!(arguments.export_json, Some(PathBuf::from("reports/latest.json")));
            assert_eq!(arguments.export_markdown, Some(PathBuf::from("reports/latest.md")));
        }
    }

    #[test]
    fn parses_every_value_option_in_separate_and_inline_forms() {
        for options in [
            vec!["--export-md", "report.md"],
            vec!["--export-md=report.md"],
            vec!["--export-json", "report.json"],
            vec!["--export-json=report.json"],
            vec!["--baseline", "before.json"],
            vec!["--baseline=before.json"],
            vec!["--timeout", "2s"],
            vec!["--timeout=2s"],
            vec!["--regression-threshold", "2.5"],
            vec!["--regression-threshold=2.5"],
        ] {
            let arguments = parse(&options, None).unwrap();
            if options[0].starts_with("--export-md") {
                assert_eq!(arguments.export_markdown.as_deref(), Some(Path::new("report.md")));
            } else if options[0].starts_with("--export-json") {
                assert_eq!(arguments.export_json.as_deref(), Some(Path::new("report.json")));
            } else if options[0].starts_with("--baseline") {
                assert_eq!(arguments.baseline.as_deref(), Some(Path::new("before.json")));
            } else if options[0].starts_with("--timeout") {
                assert_eq!(arguments.timeout, Some(Duration::from_secs(2)));
            } else {
                assert_float_eq(arguments.regression_threshold, 2.5);
            }
        }
    }

    #[test]
    fn parses_switches_and_repeated_selectors() {
        let arguments = parse(
            &[
                "--criterion",
                "--criterion",
                "-h",
                "--list",
                "--show-engine-output",
                "--fail-fast",
                "--no-output",
                "--no-baseline",
            ],
            None,
        )
        .unwrap();

        assert_eq!(arguments.modes, [Mode::Criterion]);
        assert!(arguments.help);
        assert!(arguments.list);
        assert!(arguments.show_engine_output);
        assert_eq!(arguments.failure_mode, FailureMode::FailFast);
        assert!(arguments.no_output);
        assert!(!arguments.automatic_baseline);
    }

    #[test]
    fn reports_exact_missing_value_and_unknown_option_errors() {
        for option in [
            "--criterion-arg",
            "--gungraun-arg",
            "--export-md",
            "--export-json",
            "--output",
            "--baseline",
            "--timeout",
            "--regression-threshold",
        ] {
            assert_eq!(error(&[option]), format!("{option} requires a value"));
        }
        assert_eq!(
            error(&["--native-option"]),
            "unknown metabench option --native-option; use --criterion-arg, --gungraun-arg, --perf-arg, or --vtune-arg for native options"
        );
    }

    #[test]
    fn validates_timeout_and_threshold_boundaries() {
        for timeout in ["0ms", "1", "-1s", "18446744073709551615h"] {
            assert!(matches!(parse(&["--timeout", timeout], None), Err(Error::InvalidTimeout(_))));
        }
        assert_eq!(parse(&["--timeout", "1ms"], None).unwrap().timeout, Some(Duration::from_millis(1)));
        for threshold in ["-1", "NaN", "inf"] {
            assert!(matches!(
                parse(&["--regression-threshold", threshold], None),
                Err(Error::InvalidThreshold(_))
            ));
        }
        assert_float_eq(parse(&["--regression-threshold", "0"], None).unwrap().regression_threshold, 0.0);
    }

    #[test]
    fn forwards_trailing_arguments_only_to_one_engine() {
        let mut arguments = parse(&["--criterion", "--", "--sample-size", "10"], None).unwrap();
        arguments.finalize_native_args(&[Mode::Criterion]).unwrap();
        assert_eq!(arguments.args_for(Mode::Criterion), ["--sample-size", "10", "--bench"]);

        let mut arguments = parse(&["--", "--sample-size"], None).unwrap();
        assert!(matches!(
            arguments.finalize_native_args(&Mode::ALL),
            Err(Error::AmbiguousArguments(_))
        ));
    }

    #[test]
    fn rejects_arguments_for_unselected_engine() {
        let mut arguments = parse(&["--criterion", "--gungraun-arg", "--baseline"], None).unwrap();
        assert!(matches!(
            arguments.finalize_native_args(&[Mode::Criterion]),
            Err(Error::ArgumentsForUnselectedEngine("gungraun"))
        ));
    }

    #[test]
    fn cargo_flags_and_listing_are_forwarded_once() {
        let mut arguments = parse(&["--criterion", "--bench", "--test", "--list", "--criterion-arg=--bench"], None).unwrap();
        arguments.finalize_native_args(&[Mode::Criterion]).unwrap();

        assert_eq!(arguments.args_for(Mode::Criterion), ["--bench", "--test", "--list"]);
    }

    #[test]
    fn native_routing_matrix_matches_engine_contracts() {
        struct Case {
            options: &'static [&'static str],
            modes: &'static [Mode],
            criterion: &'static [&'static str],
            gungraun: &'static [&'static str],
        }
        for case in [
            Case {
                options: &["--criterion"],
                modes: &[Mode::Criterion],
                criterion: &["--bench"],
                gungraun: &[],
            },
            Case {
                options: &["--criterion", "--test"],
                modes: &[Mode::Criterion],
                criterion: &["--test"],
                gungraun: &[],
            },
            Case {
                options: &["--gungraun", "--bench", "--list"],
                modes: &[Mode::Gungraun],
                criterion: &[],
                gungraun: &["--bench", "--list"],
            },
            Case {
                options: &["--all-engines", "--test"],
                modes: &Mode::ALL,
                criterion: &["--test"],
                gungraun: &["--test"],
            },
        ] {
            let mut arguments = parse(case.options, None).unwrap();
            arguments.finalize_native_args(case.modes).unwrap();
            assert_eq!(arguments.args_for(Mode::Criterion), case.criterion);
            assert_eq!(arguments.args_for(Mode::Gungraun), case.gungraun);
        }
    }

    #[test]
    fn generated_duration_inputs_have_contract_oracles() {
        for (suffix, multiplier) in [("ms", 1_u64), ("s", 1_000), ("m", 60_000), ("h", 3_600_000)] {
            for amount in [1_u64, 2, 17, 999] {
                let value = format!("{amount}{suffix}");
                assert_eq!(
                    parse(&["--timeout", &value], None).unwrap().timeout,
                    Some(Duration::from_millis(amount * multiplier))
                );
            }
        }
        for value in ["", "0", "0s", "1.0s", " 1s", "1S", "+1s", "1seconds"] {
            assert_eq!(
                error(&["--timeout", value]),
                format!("invalid worker timeout '{value}'; expected a positive integer followed by ms, s, m, or h")
            );
        }
    }

    #[test]
    fn generated_argument_streams_are_deterministic_and_preserve_invariants() {
        const OPTIONS: [&str; 13] = [
            "--criterion",
            "--gungraun",
            "--allocations",
            "--all-engines",
            "--help",
            "--list",
            "--show-engine-output",
            "--fail-fast",
            "--keep-going",
            "--no-output",
            "--no-baseline",
            "--bench",
            "--test",
        ];

        bolero::check!().with_type::<Vec<u8>>().for_each(|input| {
            let values = input
                .iter()
                .map(|byte| OsString::from(OPTIONS[usize::from(*byte) % OPTIONS.len()]))
                .collect::<Vec<_>>();
            let first = Arguments::parse_from(values.clone(), None);
            let second = Arguments::parse_from(values, None);
            assert_eq!(format!("{first:?}"), format!("{second:?}"));
            if let Ok(arguments) = first {
                assert!(!arguments.modes.is_empty());
                assert!(arguments.regression_threshold.is_finite());
                assert!(arguments.regression_threshold >= 0.0);
                assert!(arguments.timeout.is_none_or(|timeout| !timeout.is_zero()));
            }
        });
    }
}
