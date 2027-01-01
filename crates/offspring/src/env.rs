// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::ffi::{OsStr, OsString};

/// The variables that the child starts with, before changes apply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum EnvBase {
    /// The child starts with all variables of the parent.
    #[default]
    Inherit,
    /// The child starts with no variables.
    Clear,
}

/// One change to the environment of the child.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum EnvChange {
    Set(OsString, OsString),
    Remove(OsString),
    Inherit(OsString),
}

/// An environment variable: a name and a value.
pub(crate) type EnvVar = (OsString, OsString);

/// Calculates the complete environment of the child.
///
/// `case_insensitive` selects the Windows rule for variable names.
pub(crate) fn build(base: EnvBase, changes: &[EnvChange], parent: &[EnvVar], case_insensitive: bool) -> Vec<EnvVar> {
    let mut env = match base {
        EnvBase::Inherit => parent.to_vec(),
        EnvBase::Clear => Vec::new(),
    };

    for change in changes {
        match change {
            EnvChange::Set(name, value) => set(&mut env, name, value, case_insensitive),
            EnvChange::Remove(name) => env.retain(|(existing, _)| !same_name(existing, name, case_insensitive)),
            EnvChange::Inherit(name) => {
                if let Some(value) = get(parent, name, case_insensitive) {
                    let value = value.to_owned();
                    set(&mut env, name, &value, case_insensitive);
                }
            }
        }
    }

    env
}

/// Returns the value of the variable `name`.
pub(crate) fn get<'a>(env: &'a [EnvVar], name: &OsStr, case_insensitive: bool) -> Option<&'a OsStr> {
    env.iter()
        .find(|(existing, _)| same_name(existing, name, case_insensitive))
        .map(|(_, value)| value.as_os_str())
}

fn set(env: &mut Vec<EnvVar>, name: &OsStr, value: &OsStr, case_insensitive: bool) {
    match env.iter_mut().find(|(existing, _)| same_name(existing, name, case_insensitive)) {
        Some((_, existing)) => value.clone_into(existing),
        None => env.push((name.to_owned(), value.to_owned())),
    }
}

fn same_name(left: &OsStr, right: &OsStr, case_insensitive: bool) -> bool {
    if !case_insensitive {
        return left == right;
    }
    name_key(left).eq(name_key(right))
}

/// One unit of a variable name that Windows compares.
#[derive(PartialEq)]
enum NameUnit {
    Char(char),
    /// A byte that is not part of valid Unicode, such as one of an unpaired
    /// surrogate on Windows.
    Byte(u8),
}

/// Returns the units that Windows compares for `name`.
///
/// Each character gives its one-character uppercase form. Each byte that is
/// not part of valid Unicode matches only itself.
fn name_key(name: &OsStr) -> impl Iterator<Item = NameUnit> + '_ {
    name.as_encoded_bytes().utf8_chunks().flat_map(|chunk| {
        let valid = chunk.valid().chars().map(|c| NameUnit::Char(simple_uppercase(c)));
        valid.chain(chunk.invalid().iter().map(|byte| NameUnit::Byte(*byte)))
    })
}

/// Returns the one-character uppercase form of `c`, as Windows compares
/// variable names.
///
/// Windows uses a one-to-one uppercase mapping, so `ä` matches `Ä`, but `ß`
/// does not match `SS`. When the full uppercase form of `c` has more than one
/// character, the first character of the lowercase form of `c` stands for it
/// instead. This keeps `ß` apart from `SS`, and matches a letter such as `ᾈ`
/// with its lowercase form `ᾀ`, which Windows maps to `ᾈ`.
fn simple_uppercase(c: char) -> char {
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(upper), None) => upper,
        _ => c.to_lowercase().next().unwrap_or(c),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var(name: &str, value: &str) -> EnvVar {
        (name.into(), value.into())
    }

    fn parent() -> Vec<EnvVar> {
        vec![
            var("PATH", "/bin"),
            var("HOME", "/home/user"),
            var("CARGO_TARGET_DIR", "/tmp/target"),
        ]
    }

    #[test]
    fn inherit_keeps_parent_and_applies_changes_in_sequence() {
        let changes = [
            EnvChange::Set("LANG".into(), "C".into()),
            EnvChange::Remove("CARGO_TARGET_DIR".into()),
            EnvChange::Set("PATH".into(), "/usr/bin".into()),
        ];
        let env = build(EnvBase::Inherit, &changes, &parent(), false);
        assert_eq!(env, vec![var("PATH", "/usr/bin"), var("HOME", "/home/user"), var("LANG", "C")]);
    }

    #[test]
    fn clear_starts_empty_and_copies_selected_variables() {
        let changes = [
            EnvChange::Inherit("PATH".into()),
            EnvChange::Inherit("MISSING".into()),
            EnvChange::Set("TOKEN_FILE".into(), "/run/token".into()),
        ];
        let env = build(EnvBase::Clear, &changes, &parent(), false);
        assert_eq!(env, vec![var("PATH", "/bin"), var("TOKEN_FILE", "/run/token")]);
    }

    #[test]
    fn inherit_change_restores_parent_value_after_set() {
        let changes = [EnvChange::Set("HOME".into(), "/other".into()), EnvChange::Inherit("HOME".into())];
        let env = build(EnvBase::Inherit, &changes, &parent(), false);
        assert_eq!(get(&env, OsStr::new("HOME"), false), Some(OsStr::new("/home/user")));
    }

    #[test]
    fn case_insensitive_names_match_any_case() {
        let changes = [EnvChange::Set("path".into(), "C:\\bin".into()), EnvChange::Remove("home".into())];
        let env = build(EnvBase::Inherit, &changes, &parent(), true);
        assert_eq!(env, vec![var("PATH", "C:\\bin"), var("CARGO_TARGET_DIR", "/tmp/target")]);
        assert_eq!(get(&env, OsStr::new("Path"), true), Some(OsStr::new("C:\\bin")));
    }

    #[test]
    fn case_insensitive_inherit_finds_and_replaces_any_case() {
        let changes = [EnvChange::Set("PATH".into(), "/x".into()), EnvChange::Inherit("path".into())];
        let env = build(EnvBase::Inherit, &changes, &parent(), true);
        assert_eq!(
            env,
            vec![
                var("PATH", "/bin"),
                var("HOME", "/home/user"),
                var("CARGO_TARGET_DIR", "/tmp/target")
            ]
        );
    }

    #[test]
    fn case_insensitive_names_use_unicode_uppercase() {
        let parent = vec![var("Ä_TOKEN", "1"), var("STRASSE", "2"), var("straße", "3")];
        let changes = [EnvChange::Remove("ä_token".into()), EnvChange::Remove("STRAßE".into())];
        let env = build(EnvBase::Inherit, &changes, &parent, true);
        // `ß` has no one-character uppercase form, so it matches only itself.
        assert_eq!(env, vec![var("STRASSE", "2")]);
        assert!(!same_name(OsStr::new("ß"), OsStr::new("S"), true));
        // The Kelvin sign lowercases to `k`, but Windows compares uppercase forms.
        assert!(!same_name(OsStr::new("\u{212a}"), OsStr::new("k"), true));
        // Windows maps `ᾀ` to `ᾈ`, although the full uppercase form of
        // both is `ἈΙ`.
        let parent = vec![var("\u{1f80}_TOKEN", "1"), var("\u{1f08}\u{399}_TOKEN", "2")];
        let changes = [EnvChange::Remove("\u{1f88}_TOKEN".into())];
        let env = build(EnvBase::Inherit, &changes, &parent, true);
        assert_eq!(env, vec![var("\u{1f08}\u{399}_TOKEN", "2")]);
    }

    #[cfg(unix)]
    #[test]
    fn invalid_unicode_names_compare_unicode_case() {
        use std::os::unix::ffi::OsStrExt;

        let with_byte = |text: &str, byte: u8| [text.as_bytes(), &[byte]].concat();
        let name = with_byte("aä", 0xFF);
        let name = OsStr::from_bytes(&name);
        assert!(same_name(name, OsStr::from_bytes(&with_byte("AÄ", 0xFF)), true));
        assert!(!same_name(name, OsStr::from_bytes(&with_byte("aä", 0xFE)), true));
        assert!(!same_name(name, OsStr::new("aä"), true));
    }

    #[cfg(windows)]
    #[test]
    fn invalid_unicode_names_compare_unicode_case() {
        use std::os::windows::ffi::OsStringExt;

        let name = OsString::from_wide(&[u16::from(b'a'), 0xE4, 0xD800]);
        let upper = OsString::from_wide(&[u16::from(b'A'), 0xC4, 0xD800]);
        let other = OsString::from_wide(&[u16::from(b'a'), 0xE4, 0xD801]);
        assert!(same_name(&name, &upper, true));
        assert!(!same_name(&name, &other, true));
        assert!(!same_name(&name, OsStr::new("aä"), true));
    }

    #[test]
    fn case_sensitive_names_are_distinct() {
        let changes = [EnvChange::Set("path".into(), "/x".into())];
        let env = build(EnvBase::Inherit, &changes, &parent(), false);
        assert_eq!(get(&env, OsStr::new("PATH"), false), Some(OsStr::new("/bin")));
        assert_eq!(get(&env, OsStr::new("path"), false), Some(OsStr::new("/x")));
    }
}
