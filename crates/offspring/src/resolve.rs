// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// The extensions that Windows starts without a shell, in `PATHEXT` sequence.
const WINDOWS_BINARY_EXTENSIONS: [&str; 2] = [".com", ".exe"];

/// The script extensions that the Windows command processor starts.
const WINDOWS_SCRIPT_EXTENSIONS: [&str; 2] = [".bat", ".cmd"];

/// The input for program resolution.
#[derive(Debug)]
pub(crate) struct Resolution<'a> {
    /// The program as the caller wrote it.
    pub(crate) program: &'a OsStr,
    /// The `PATH` value of the child environment.
    pub(crate) path: Option<&'a OsStr>,
    /// The directory that a relative program path is relative to.
    pub(crate) base_dir: &'a Path,
    /// Selects the Windows rules.
    pub(crate) windows: bool,
    /// Allows bare names to resolve to `.bat` and `.cmd` scripts on Windows.
    pub(crate) allow_scripts: bool,
}

impl Resolution<'_> {
    /// Returns the absolute path of the program, or `None` if no file is found.
    ///
    /// `is_executable` tells if a candidate path is an executable file.
    pub(crate) fn resolve(&self, is_executable: impl Fn(&Path) -> bool) -> Option<PathBuf> {
        if self.program.is_empty() {
            return None;
        }

        if self.has_separator() {
            let path = if self.is_absolute() {
                PathBuf::from(self.program)
            } else {
                self.base_dir.join(self.program)
            };
            return self.candidates(&path).into_iter().find(|candidate| is_executable(candidate));
        }

        self.path_entries()
            .into_iter()
            .flat_map(|dir| self.candidates(&dir.join(self.program)))
            .find(|candidate| is_executable(candidate))
    }

    fn candidates(&self, path: &Path) -> Vec<PathBuf> {
        if !self.windows || has_extension(path.as_os_str(), self.windows) {
            return vec![path.to_path_buf()];
        }

        let scripts: &[&str] = if self.allow_scripts { &WINDOWS_SCRIPT_EXTENSIONS } else { &[] };
        WINDOWS_BINARY_EXTENSIONS
            .iter()
            .chain(scripts)
            .map(|extension| {
                let mut candidate = OsString::from(path.as_os_str());
                candidate.push(extension);
                PathBuf::from(candidate)
            })
            .collect()
    }

    fn path_entries(&self) -> Vec<PathBuf> {
        let Some(path) = self.path else {
            return Vec::new();
        };
        let separator = if self.windows { ';' } else { ':' };
        match path.to_str() {
            Some(text) => text
                .split(separator)
                .map(|entry| if self.windows { entry.trim_matches('"') } else { entry })
                .filter(|entry| !entry.is_empty())
                .map(PathBuf::from)
                .collect(),
            // Only a host value can be invalid Unicode, so the host rule applies.
            None => std::env::split_paths(path).filter(|entry| !entry.as_os_str().is_empty()).collect(),
        }
    }

    fn has_separator(&self) -> bool {
        self.program
            .as_encoded_bytes()
            .iter()
            .any(|byte| *byte == b'/' || (self.windows && (*byte == b'\\' || *byte == b':')))
    }

    fn is_absolute(&self) -> bool {
        let bytes = self.program.as_encoded_bytes();
        if self.windows {
            matches!(bytes.first(), Some(b'\\' | b'/')) || bytes.get(1) == Some(&b':')
        } else {
            bytes.first() == Some(&b'/')
        }
    }
}

/// Returns `true` if the last component of `path` has an extension.
fn has_extension(path: &OsStr, windows: bool) -> bool {
    let bytes = path.as_encoded_bytes();
    let name_start = bytes
        .iter()
        .rposition(|byte| *byte == b'/' || (windows && (*byte == b'\\' || *byte == b':')))
        .map_or(0, |position| position + 1);
    bytes[name_start..].iter().skip(1).any(|byte| *byte == b'.')
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn resolve(resolution: &Resolution<'_>, files: &[&str]) -> Option<String> {
        let files: HashSet<PathBuf> = files.iter().map(PathBuf::from).collect();
        resolution
            .resolve(|candidate| files.contains(candidate))
            .map(|path| path.to_string_lossy().replace('\\', "/"))
    }

    fn unix<'a>(program: &'a str, path: Option<&'a str>) -> Resolution<'a> {
        Resolution {
            program: OsStr::new(program),
            path: path.map(OsStr::new),
            base_dir: Path::new("/work"),
            windows: false,
            allow_scripts: false,
        }
    }

    fn windows<'a>(program: &'a str, path: Option<&'a str>, allow_scripts: bool) -> Resolution<'a> {
        Resolution {
            program: OsStr::new(program),
            path: path.map(OsStr::new),
            base_dir: Path::new("C:/work"),
            windows: true,
            allow_scripts,
        }
    }

    #[test]
    fn unix_searches_path_in_sequence_and_skips_empty_entries() {
        let resolution = unix("git", Some("::/usr/local/bin:/usr/bin"));
        assert_eq!(
            resolve(&resolution, &["/usr/bin/git", "/usr/local/bin/git"]).as_deref(),
            Some("/usr/local/bin/git")
        );
        assert_eq!(resolve(&resolution, &["/usr/bin/git"]).as_deref(), Some("/usr/bin/git"));
        assert_eq!(resolve(&resolution, &["/work/git"]), None);
    }

    #[test]
    fn unix_relative_path_uses_base_dir_and_absolute_path_is_kept() {
        assert_eq!(resolve(&unix("./tool", None), &["/work/./tool"]).as_deref(), Some("/work/./tool"));
        assert_eq!(resolve(&unix("/opt/tool", None), &["/opt/tool"]).as_deref(), Some("/opt/tool"));
        assert_eq!(resolve(&unix("bin/tool", None), &[]), None);
    }

    #[test]
    fn unix_treats_backslash_as_part_of_name() {
        let resolution = unix("a\\b", Some("/bin"));
        assert_eq!(resolve(&resolution, &["/bin/a\\b"]).as_deref(), Some("/bin/a/b"));
    }

    #[test]
    fn missing_path_or_empty_program_resolves_nothing() {
        assert_eq!(resolve(&unix("git", None), &["/work/git"]), None);
        assert_eq!(resolve(&unix("", Some("/bin")), &["/bin"]), None);
    }

    #[test]
    fn windows_adds_binary_extensions_in_pathext_sequence() {
        let resolution = windows("cargo", Some("C:/a;\"C:/b\";;"), false);
        assert_eq!(
            resolve(&resolution, &["C:/a/cargo.exe", "C:/a/cargo.com"]).as_deref(),
            Some("C:/a/cargo.com")
        );
        assert_eq!(resolve(&resolution, &["C:/b/cargo.exe"]).as_deref(), Some("C:/b/cargo.exe"));
        assert_eq!(resolve(&resolution, &["C:/a/cargo"]), None);
    }

    #[test]
    fn windows_finds_scripts_only_when_allowed() {
        let files = ["C:/tools/az.cmd"];
        assert_eq!(resolve(&windows("az", Some("C:/tools"), false), &files), None);
        assert_eq!(
            resolve(&windows("az", Some("C:/tools"), true), &files).as_deref(),
            Some("C:/tools/az.cmd")
        );
        assert_eq!(
            resolve(&windows("az.cmd", Some("C:/tools"), false), &files).as_deref(),
            Some("C:/tools/az.cmd")
        );
    }

    #[test]
    fn windows_paths_with_separators_drives_and_extensions() {
        assert_eq!(
            resolve(&windows("C:\\x\\tool", None, false), &["C:\\x\\tool.exe"]).as_deref(),
            Some("C:/x/tool.exe")
        );
        assert_eq!(
            resolve(&windows("\\x\\tool.exe", None, false), &["\\x\\tool.exe"]).as_deref(),
            Some("/x/tool.exe")
        );
        assert_eq!(
            resolve(&windows("bin\\tool", None, false), &["C:/work/bin\\tool.exe"]).as_deref(),
            Some("C:/work/bin/tool.exe")
        );
    }

    #[test]
    fn extension_detection_uses_last_component() {
        assert!(has_extension(OsStr::new("dir.d/tool.exe"), false));
        assert!(!has_extension(OsStr::new("dir.d/tool"), false));
        assert!(!has_extension(OsStr::new(".hidden"), false));
        assert!(!has_extension(OsStr::new("C:dir.d\\tool"), true));
    }

    #[cfg(unix)]
    #[test]
    fn invalid_unicode_path_uses_host_split() {
        use std::os::unix::ffi::OsStrExt;

        let path = OsStr::from_bytes(b"/bad\xff::/bin");
        let resolution = Resolution {
            path: Some(path),
            ..unix("git", None)
        };
        assert_eq!(resolve(&resolution, &["/bin/git"]).as_deref(), Some("/bin/git"));
    }

    #[cfg(windows)]
    #[test]
    fn invalid_unicode_path_uses_host_split() {
        use std::os::windows::ffi::OsStringExt;

        let mut wide: Vec<u16> = "C:\\bad".encode_utf16().collect();
        wide.push(0xD800);
        wide.extend(";;C:\\bin".encode_utf16());
        let path = OsString::from_wide(&wide);
        let resolution = Resolution {
            path: Some(path.as_os_str()),
            ..windows("git", None, false)
        };
        assert_eq!(resolve(&resolution, &["C:\\bin\\git.exe"]).as_deref(), Some("C:/bin/git.exe"));
    }
}
