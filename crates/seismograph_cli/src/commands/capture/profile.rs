// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::path::{Path, PathBuf};

use clap::{Args, ValueEnum};
use seismograph::recorder::{Configuration, Policies, Policy};

use super::Error;

#[derive(Args, Debug, Default, Eq, PartialEq)]
pub(crate) struct ProfileArgs {
    /// Built-in profile to apply when --profile-file is absent. Defaults to full.
    #[arg(long = "profile", value_enum, conflicts_with = "profile_file")]
    pub(crate) preset: Option<ProfileArg>,
    /// JSON recording profile to load.
    #[arg(long, value_name = "PROFILE-FILE", conflicts_with = "preset")]
    pub(crate) profile_file: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub(crate) enum ProfileArg {
    #[default]
    Full,
    Allocations,
    GeneralEvents,
    ArcDereferences,
    RuntimeTasks,
    Io,
    Cache,
}

pub(super) fn load(args: &ProfileArgs) -> Result<Configuration, Error> {
    load_with(args, |path| std::fs::read(path))
}

fn load_with(args: &ProfileArgs, read: impl FnOnce(&Path) -> std::io::Result<Vec<u8>>) -> Result<Configuration, Error> {
    let configuration: Configuration = if let Some(path) = &args.profile_file {
        let bytes = read(path).map_err(|error| Error::profile_file("read", path, error))?;
        serde_json::from_slice(&bytes).map_err(|error| Error::profile_file("parse", path, error))?
    } else {
        preset(args.preset.unwrap_or_default())
    };
    if !has_enabled_policy(configuration) {
        return Err(Error::stage("validate profile", "at least one recording category must be enabled"));
    }
    Ok(configuration)
}

fn preset(profile: ProfileArg) -> Configuration {
    let enabled = Policy::enabled().capture_backtraces(true);
    let policies = match profile {
        ProfileArg::Full => return Configuration::full(),
        ProfileArg::Allocations => Policies::new().allocations(enabled),
        ProfileArg::GeneralEvents => Policies::new().general_events(enabled),
        ProfileArg::ArcDereferences => Policies::new().arc_dereferences(enabled),
        ProfileArg::RuntimeTasks => Policies::new().runtime_tasks(enabled),
        ProfileArg::Io => Policies::new().io(enabled),
        ProfileArg::Cache => Policies::new().cache(enabled),
    };
    Configuration::new().policies(policies)
}

fn has_enabled_policy(configuration: Configuration) -> bool {
    let policies = configuration.policies;
    policies.allocations.enabled
        || policies.general_events.enabled
        || policies.arc_dereferences.enabled
        || policies.runtime_tasks.enabled
        || policies.io.enabled
        || policies.cache.enabled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_cli_profile_maps_to_the_matching_configuration() {
        let enabled = Policy::enabled().capture_backtraces(true);
        for (argument, configuration) in [
            (ProfileArg::Full, Configuration::full()),
            (
                ProfileArg::Allocations,
                Configuration::new().policies(Policies::new().allocations(enabled)),
            ),
            (
                ProfileArg::GeneralEvents,
                Configuration::new().policies(Policies::new().general_events(enabled)),
            ),
            (
                ProfileArg::ArcDereferences,
                Configuration::new().policies(Policies::new().arc_dereferences(enabled)),
            ),
            (
                ProfileArg::RuntimeTasks,
                Configuration::new().policies(Policies::new().runtime_tasks(enabled)),
            ),
            (ProfileArg::Io, Configuration::new().policies(Policies::new().io(enabled))),
            (ProfileArg::Cache, Configuration::new().policies(Policies::new().cache(enabled))),
        ] {
            assert_eq!(preset(argument), configuration);
            assert_eq!(
                load_with(
                    &ProfileArgs {
                        preset: Some(argument),
                        profile_file: None,
                    },
                    |_path| panic!("presets do not read files"),
                )
                .unwrap(),
                configuration
            );
        }
    }

    #[test]
    fn profile_files_load_custom_builders_and_report_file_errors() {
        let path = PathBuf::from("runtime-io.json");
        let enabled = Policy::enabled().capture_backtraces(true);
        let configuration = Configuration::new().policies(Policies::new().runtime_tasks(enabled).io(enabled));
        let bytes = serde_json::to_vec(&configuration).unwrap();
        assert_eq!(
            load_with(
                &ProfileArgs {
                    preset: None,
                    profile_file: Some(path.clone()),
                },
                |actual| {
                    assert_eq!(actual, path);
                    Ok(bytes)
                },
            )
            .unwrap(),
            configuration
        );
        assert_eq!(
            load_with(&ProfileArgs::default(), |_path| panic!("presets do not read files")).unwrap(),
            Configuration::full()
        );

        let error = load_with(
            &ProfileArgs {
                preset: None,
                profile_file: Some(PathBuf::from("missing.json")),
            },
            |_path| Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing profile")),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("missing.json"));
        assert!(error.contains("missing profile"));

        let error = load_with(
            &ProfileArgs {
                preset: None,
                profile_file: Some(path.clone()),
            },
            |_path| Ok(b"not json".to_vec()),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(path.to_string_lossy().as_ref()));

        let error = load_with(
            &ProfileArgs {
                preset: None,
                profile_file: Some(path.clone()),
            },
            |_path| Ok(br#"{"runtime_tasks":true,"event_capacity_per_thread":65}"#.to_vec()),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(path.to_string_lossy().as_ref()));

        _ = load_with(
            &ProfileArgs {
                preset: None,
                profile_file: Some(PathBuf::from("disabled.json")),
            },
            |_path| Ok(b"{}".to_vec()),
        )
        .unwrap_err();
    }
}
