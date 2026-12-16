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
            let path = self.join_to_base(self.program);
            return self.candidates(&path).into_iter().find(|candidate| is_executable(candidate));
        }

        // A relative entry is relative to the working directory of the child.
        self.path_entries()
            .into_iter()
            .flat_map(|dir| self.candidates(&self.join_to_base(dir.as_os_str()).join(self.program)))
            .find(|candidate| is_executable(candidate))
    }

    /// Joins `path` to the base directory, and keeps an absolute `path` as it is.
    ///
    /// `Path::join` uses the rules of the host. A Windows drive or root path
    /// is also kept on another host, so that the Windows rules give the same
    /// result on every host.
    fn join_to_base(&self, path: &OsStr) -> PathBuf {
        // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "On a Windows host, Path::join also keeps a drive or root path, and a Unix rule path never has a drive.")]
        if self.windows && is_windows_rooted(path) {
            PathBuf::from(path)
        } else {
            self.base_dir.join(path)
        }
    }

    fn candidates(&self, path: &Path) -> Vec<PathBuf> {
        if !self.windows || has_windows_extension(path.as_os_str()) {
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
        let entries = match path.to_str() {
            Some(text) if self.windows => split_windows_path(text),
            Some(text) => text.split(':').map(str::to_owned).collect(),
            // Only a host value can be invalid Unicode, so the host rule applies.
            None => return std::env::split_paths(path).filter(|entry| !entry.as_os_str().is_empty()).collect(),
        };
        entries.into_iter().filter(|entry| !entry.is_empty()).map(PathBuf::from).collect()
    }

    fn has_separator(&self) -> bool {
        self.program
            .as_encoded_bytes()
            .iter()
            .any(|byte| *byte == b'/' || (self.windows && (*byte == b'\\' || *byte == b':')))
    }
}

/// Splits a Windows `PATH` at `;`, except inside double quotes, and removes the quotes.
///
/// This is the rule of `std::env::split_paths` on Windows.
fn split_windows_path(text: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut entry = String::new();
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => entries.push(std::mem::take(&mut entry)),
            _ => entry.push(c),
        }
    }
    entries.push(entry);
    entries
}

/// Returns `true` if `path` starts with a root or a drive, by the Windows rules.
fn is_windows_rooted(path: &OsStr) -> bool {
    let bytes = path.as_encoded_bytes();
    matches!(bytes.first(), Some(b'\\' | b'/')) || bytes.get(1) == Some(&b':')
}

/// Returns `true` if the last component of `path` has an extension, by the Windows rules.
fn has_windows_extension(path: &OsStr) -> bool {
    let bytes = path.as_encoded_bytes();
    let name_start = bytes
        .iter()
        .rposition(|byte| matches!(byte, b'/' | b'\\' | b':'))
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
    fn unix_keeps_quotes_in_path_entries() {
        // The quoted entry is a relative directory named `"`, not `/q`.
        let resolution = unix("git", Some("\"/q\""));
        assert_eq!(resolve(&resolution, &["/work/\"/q\"/git"]).as_deref(), Some("/work/\"/q\"/git"));
    }

    #[test]
    fn relative_path_entries_use_base_dir() {
        let resolution = unix("git", Some("bin:/usr/bin"));
        assert_eq!(
            resolve(&resolution, &["/work/bin/git", "/usr/bin/git"]).as_deref(),
            Some("/work/bin/git")
        );
        assert_eq!(resolve(&resolution, &["bin/git"]), None);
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
    fn windows_relative_paths_use_base_dir() {
        assert_eq!(
            resolve(&windows("bin\\tool", None, false), &["C:/work/bin\\tool.exe"]).as_deref(),
            Some("C:/work/bin/tool.exe")
        );
        assert_eq!(
            resolve(&windows("bin.d\\tool", None, false), &["C:/work/bin.d\\tool.exe"]).as_deref(),
            Some("C:/work/bin.d/tool.exe")
        );
    }

    #[test]
    fn windows_drive_prefix_makes_a_path() {
        // A path is never searched in `PATH`, even without a slash.
        assert_eq!(
            resolve(&windows("C:tool", None, false), &["C:tool.exe"]).as_deref(),
            Some("C:tool.exe")
        );
    }

    #[test]
    fn windows_absolute_paths_are_kept() {
        assert_eq!(
            resolve(&windows("C:\\x\\tool", None, false), &["C:\\x\\tool.exe"]).as_deref(),
            Some("C:/x/tool.exe")
        );
        assert_eq!(
            resolve(&windows("\\x\\tool.exe", None, false), &["\\x\\tool.exe"]).as_deref(),
            Some("/x/tool.exe")
        );
    }

    #[test]
    fn windows_path_keeps_quoted_separators_and_joins_relative_entries() {
        let resolution = windows("git", Some("\"C:/a;b\";rel"), false);
        assert_eq!(resolve(&resolution, &["C:/a;b/git.exe"]).as_deref(), Some("C:/a;b/git.exe"));
        assert_eq!(resolve(&resolution, &["C:/a/git.exe", "b/git.exe"]), None);
        assert_eq!(
            resolve(&resolution, &["C:/work/rel/git.exe"]).as_deref(),
            Some("C:/work/rel/git.exe")
        );
    }

    #[test]
    fn windows_rooted_paths_have_a_root_or_a_drive() {
        for rooted in ["\\x", "/x", "C:x", "C:\\x"] {
            assert!(is_windows_rooted(OsStr::new(rooted)), "{rooted}");
        }
        for relative in ["x", ":x", "Cx:", ""] {
            assert!(!is_windows_rooted(OsStr::new(relative)), "{relative}");
        }
    }

    #[test]
    fn extension_detection_uses_last_component() {
        assert!(has_windows_extension(OsStr::new("a.b")));
        assert!(has_windows_extension(OsStr::new("dir.d/tool.exe")));
        assert!(has_windows_extension(OsStr::new("dir/a.b")));
        assert!(!has_windows_extension(OsStr::new("dir.d/tool")));
        assert!(!has_windows_extension(OsStr::new(".hidden")));
        assert!(!has_windows_extension(OsStr::new("dir/.hidden")));
        assert!(!has_windows_extension(OsStr::new("C:dir.d\\tool")));
        assert!(!has_windows_extension(OsStr::new("dir.d:tool")));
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
