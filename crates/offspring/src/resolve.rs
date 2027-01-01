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
        let usable = |candidate: &PathBuf| is_executable(candidate) && !self.shadowed_by_exe(candidate, &is_executable);

        if self.has_separator() {
            let path = self.join_to_base(self.program)?;
            return self.candidates(&path).into_iter().find(usable);
        }

        // A relative entry is relative to the working directory of the child.
        self.path_entries()
            .into_iter()
            .filter_map(|dir| self.join_to_base(dir.as_os_str()))
            .flat_map(|dir| self.candidates(&dir.join(self.program)))
            .find(usable)
    }

    /// Returns `true` if Windows would start another file than `candidate`.
    ///
    /// The standard library starts `<file>.exe` instead of a file without the
    /// `.exe` extension when both exist. Offspring does not select such a
    /// file, so that the file it reports is the file that runs.
    fn shadowed_by_exe(&self, candidate: &Path, is_executable: impl Fn(&Path) -> bool) -> bool {
        if !self.windows || has_exe_extension(candidate.as_os_str()) {
            return false;
        }
        let mut exe = OsString::from(candidate.as_os_str());
        exe.push(".exe");
        is_executable(Path::new(&exe))
    }

    /// Joins `path` to the base directory, or returns `None` if the working
    /// directory that `path` is relative to is not known, or if `path` is
    /// drive-relative and it or the base directory is not valid Unicode.
    fn join_to_base(&self, path: &OsStr) -> Option<PathBuf> {
        match (self.windows, path.to_str(), self.base_dir.to_str()) {
            (true, Some(path), Some(base)) => join_windows(base, path),
            // A value that is not valid Unicode cannot be joined by the Windows
            // rules, and the host join would replace the base with the drive, so
            // the path would be relative to the working directory of this process.
            (true, _, _) if is_windows_drive_relative(path) => None,
            // Only a host value can be invalid Unicode, so the host rule applies.
            _ => Some(self.base_dir.join(path)),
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

/// Joins `path` to `base` by the Windows rules, the same way on every host.
///
/// An absolute path, with a drive and a root or a `\\` prefix, is kept. A
/// root-relative path, such as `\tools\tool.exe`, gets the drive of `base`. A
/// drive-relative path, such as `C:tool.exe`, is relative to `base` when it
/// names the drive of `base`. For another drive, the working directory is not
/// known, so the result is `None`.
fn join_windows(base: &str, path: &str) -> Option<PathBuf> {
    let mut chars = path.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some(first), Some(second), _) if is_windows_separator(first) && is_windows_separator(second) => Some(PathBuf::from(path)),
        (Some(first), _, _) if is_windows_separator(first) => {
            let drive = windows_drive(base)?;
            Some(if drive.starts_with(VERBATIM) {
                join_verbatim(drive, path)
            } else {
                PathBuf::from(format!("{drive}{path}"))
            })
        }
        (Some(drive), Some(':'), third) if drive.is_ascii_alphabetic() => {
            if third.is_some_and(is_windows_separator) {
                return Some(PathBuf::from(path));
            }
            let (drive, rest) = path.split_at(2);
            let base_drive = windows_drive(base)?;
            base_drive[base_drive.len() - 2..]
                .eq_ignore_ascii_case(drive)
                .then(|| join_relative(base, rest))
        }
        _ => Some(join_relative(base, path)),
    }
}

/// Returns `true` for a drive-relative Windows path, such as `C:tool.exe`.
fn is_windows_drive_relative(path: &OsStr) -> bool {
    let bytes = path.as_encoded_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(1) == Some(&b':')
        && !bytes.get(2).is_some_and(|byte| matches!(byte, b'\\' | b'/'))
}

/// The extended-length path prefix of Windows.
const VERBATIM: &str = r"\\?\";

/// Returns `true` for a path separator of Windows.
fn is_windows_separator(c: char) -> bool {
    c == '\\' || c == '/'
}

/// Joins a relative `path` to `base`.
fn join_relative(base: &str, path: &str) -> PathBuf {
    // #[gamma::skip(call.replace_with_default, call_result.default, tag = "equivalent", reason = "On a Windows host, std joins onto a verbatim base by the same rules; this branch keeps the other hosts equal, and their tests reject the mutant.")]
    match windows_drive(base) {
        // #[gamma::skip(match_guard.always_false, string.starts_with_to_ends_with, tag = "equivalent", reason = "On a Windows host, std joins onto a verbatim base by the same rules; this branch keeps the other hosts equal, and their tests reject the mutant.")]
        Some(drive) if drive.starts_with(VERBATIM) => join_verbatim(base, path),
        _ => Path::new(base).join(path),
    }
}

/// Joins `path` to `base`, which starts with an extended-length drive such as
/// `\\?\C:`.
///
/// Windows does not translate `/` or resolve `.` and `..` after this prefix,
/// so this function does. A `..` at the root of the drive stays at the root.
fn join_verbatim(base: &str, path: &str) -> PathBuf {
    let (drive, rest) = base.split_at(VERBATIM.len() + 2);
    let mut parts = Vec::new();
    for part in rest.split(is_windows_separator).chain(path.split(is_windows_separator)) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    PathBuf::from(format!(r"{drive}\{}", parts.join(r"\")))
}

/// Returns the drive of `path`, such as `C:`, if it starts with one.
///
/// An extended-length prefix stays with the drive, so `\\?\C:\work` gives
/// `\\?\C:`.
fn windows_drive(path: &str) -> Option<&str> {
    let start = if path.starts_with(VERBATIM) { VERBATIM.len() } else { 0 };
    let bytes = path.as_bytes();
    (bytes.get(start).is_some_and(u8::is_ascii_alphabetic) && bytes.get(start + 1) == Some(&b':')).then(|| &path[..start + 2])
}

/// Returns `true` if the last component of `path` has the extension `.exe`, in any case.
fn has_exe_extension(path: &OsStr) -> bool {
    let bytes = path.as_encoded_bytes();
    bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".exe")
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
    fn windows_drive_relative_paths_use_base_dir_on_the_same_drive_only() {
        // A path is never searched in `PATH`, even without a slash.
        assert_eq!(
            resolve(
                &windows("c:tool", Some("C:/bin"), false),
                &["C:/work/tool.exe", "C:/bin/c:tool.exe"]
            )
            .as_deref(),
            Some("C:/work/tool.exe")
        );
        // The working directory on another drive is not known.
        assert_eq!(resolve(&windows("D:tool", None, false), &["D:tool.exe", "C:/work/tool.exe"]), None);
    }

    #[test]
    fn windows_absolute_paths_are_kept_and_root_paths_get_the_base_drive() {
        assert_eq!(
            resolve(&windows("C:\\x\\tool", None, false), &["C:\\x\\tool.exe"]).as_deref(),
            Some("C:/x/tool.exe")
        );
        assert_eq!(
            resolve(&windows("\\x\\tool.exe", None, false), &["C:\\x\\tool.exe", "\\x\\tool.exe"]).as_deref(),
            Some("C:/x/tool.exe")
        );
        assert_eq!(
            resolve(&windows("\\\\srv\\share\\tool.exe", None, false), &["\\\\srv\\share\\tool.exe"]).as_deref(),
            Some("//srv/share/tool.exe")
        );
    }

    #[test]
    fn windows_path_entries_follow_the_same_drive_rules() {
        let resolution = windows("git", Some("D:bin;C:bin;\\tools"), false);
        assert_eq!(resolve(&resolution, &["D:bin/git.exe"]), None);
        assert_eq!(
            resolve(&resolution, &["C:/work/bin/git.exe"]).as_deref(),
            Some("C:/work/bin/git.exe")
        );
        assert_eq!(resolve(&resolution, &["C:\\tools/git.exe"]).as_deref(), Some("C:/tools/git.exe"));
    }

    #[test]
    fn windows_join_without_base_drive_rejects_drive_and_root_relative_paths() {
        let base = "\\\\srv\\share";
        assert_eq!(join_windows(base, "\\tools"), None);
        assert_eq!(join_windows(base, "C:tools"), None);
        assert_eq!(join_windows(base, "tools"), Some(Path::new(base).join("tools")));
        // Only a letter makes a drive.
        assert_eq!(join_windows("C:/work", "1:x"), Some(Path::new("C:/work").join("1:x")));
        assert_eq!(join_windows("C:/work", ":x"), Some(Path::new("C:/work").join(":x")));
        assert_eq!(windows_drive("1:/x"), None);
        assert_eq!(windows_drive("C"), None);
        // Forward slashes are separators too.
        assert_eq!(join_windows("C:/work", "/tools"), Some(PathBuf::from("C:/tools")));
        assert_eq!(join_windows("C:/work", "//srv/x"), Some(PathBuf::from("//srv/x")));
        // An absolute path on another drive is kept.
        assert_eq!(join_windows("C:/work", "D:/x"), Some(PathBuf::from("D:/x")));
        assert_eq!(join_windows("C:/work", "D:\\x"), Some(PathBuf::from("D:\\x")));
    }

    #[test]
    fn windows_extended_length_base_keeps_its_prefix_and_drive() {
        let base = r"\\?\C:\work";
        assert_eq!(windows_drive(base), Some(r"\\?\C:"));
        assert_eq!(
            join_windows(base, r"\tools\tool.exe"),
            Some(PathBuf::from(r"\\?\C:\tools\tool.exe"))
        );
        assert_eq!(join_windows(base, "c:tool.exe"), Some(PathBuf::from(r"\\?\C:\work\tool.exe")));
        assert_eq!(join_windows(base, "D:tool.exe"), None);
        // The prefix needs the backslashes and a drive after it.
        assert_eq!(windows_drive(r"\\?\UNC\srv\share"), None);
        assert_eq!(windows_drive("//?/C:/work"), None);
    }

    #[test]
    fn windows_extended_length_base_resolves_separators_and_dots() {
        // Windows takes the text after `\\?\` literally, so `/`, `.`, and `..`
        // must be resolved before the path reaches it.
        let base = r"\\?\C:\work\sub";
        let join = |path| join_windows(base, path).map(|path| path.to_string_lossy().into_owned());
        assert_eq!(join("/tools/./tool.exe").as_deref(), Some(r"\\?\C:\tools\tool.exe"));
        assert_eq!(join(r"\tools\..\bin\tool.exe").as_deref(), Some(r"\\?\C:\bin\tool.exe"));
        assert_eq!(join(r"\..\..\tool.exe").as_deref(), Some(r"\\?\C:\tool.exe"));
        assert_eq!(join(r"\").as_deref(), Some(r"\\?\C:\"));
        assert_eq!(join("../bin/tool.exe").as_deref(), Some(r"\\?\C:\work\bin\tool.exe"));
        assert_eq!(join(r"C:..\tool.exe").as_deref(), Some(r"\\?\C:\work\tool.exe"));
        // Without the prefix, Windows resolves these itself.
        assert_eq!(
            join_windows("C:/work", "/tools/./tool.exe"),
            Some(PathBuf::from("C:/tools/./tool.exe"))
        );
    }

    #[test]
    fn exe_extension_ignores_case_and_needs_the_dot() {
        assert!(has_exe_extension(OsStr::new(".exe")));
        assert!(has_exe_extension(OsStr::new("a.EXE")));
        assert!(!has_exe_extension(OsStr::new("exe")));
        assert!(!has_exe_extension(OsStr::new("x")));
        assert!(!has_exe_extension(OsStr::new("a.com")));
    }

    #[test]
    fn windows_skips_files_that_an_exe_file_shadows() {
        let shadowed = ["C:/work/tool.com", "C:/work/tool.com.exe"];
        assert_eq!(resolve(&windows("./tool.com", None, false), &shadowed), None);
        assert_eq!(
            resolve(&windows("./tool.com", None, false), &shadowed[..1]).as_deref(),
            Some("C:/work/./tool.com")
        );
        // A bare name then gets the next extension.
        assert_eq!(
            resolve(
                &windows("tool", Some("C:/work"), false),
                &["C:/work/tool.com", "C:/work/tool.com.exe", "C:/work/tool.exe"]
            )
            .as_deref(),
            Some("C:/work/tool.exe")
        );
        // An `.exe` file in any case is never shadowed.
        assert_eq!(
            resolve(&windows("./x.EXE", None, false), &["C:/work/./x.EXE", "C:/work/./x.EXE.exe"]).as_deref(),
            Some("C:/work/./x.EXE")
        );
        // The Unix rules have no such search.
        assert_eq!(
            resolve(&unix("./t", None), &["/work/./t", "/work/./t.exe"]).as_deref(),
            Some("/work/./t")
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

    /// Returns `prefix` followed by a code unit that is not valid Unicode.
    #[cfg(unix)]
    fn invalid_unicode(prefix: &str) -> OsString {
        use std::os::unix::ffi::OsStringExt;

        let mut bytes = prefix.as_bytes().to_vec();
        bytes.push(0xFF);
        OsString::from_vec(bytes)
    }

    /// Returns `prefix` followed by a code unit that is not valid Unicode.
    #[cfg(windows)]
    fn invalid_unicode(prefix: &str) -> OsString {
        use std::os::windows::ffi::OsStringExt;

        let mut wide: Vec<u16> = prefix.encode_utf16().collect();
        wide.push(0xD800);
        OsString::from_wide(&wide)
    }

    /// Returns the `.exe` candidate that the host join of `path` to `base_dir` gives.
    fn host_join_exe(base_dir: &Path, path: &OsStr) -> PathBuf {
        let mut joined = base_dir.join(path).into_os_string();
        joined.push(".exe");
        PathBuf::from(joined)
    }

    #[test]
    fn windows_drive_relative_path_with_invalid_unicode_base_dir_is_not_resolved() {
        let base_dir = PathBuf::from(invalid_unicode("C:/bad"));
        let resolution = |program| Resolution {
            base_dir: &base_dir,
            ..windows(program, None, false)
        };
        // The host join would drop the base and find the file in the working
        // directory of this process.
        let fallback = host_join_exe(&base_dir, OsStr::new("C:tool"));
        assert_eq!(resolution("C:tool").resolve(|candidate| candidate == fallback), None);
        // Other relative paths still join to the base.
        let joined = base_dir.join(".\\tool.exe");
        assert_eq!(resolution(".\\tool").resolve(|candidate| candidate == joined), Some(joined));
    }

    #[test]
    fn windows_drive_relative_program_with_invalid_unicode_is_not_resolved() {
        let program = invalid_unicode("D:tool");
        let resolution = Resolution {
            program: &program,
            ..windows("unused", None, false)
        };
        let fallback = host_join_exe(resolution.base_dir, &program);
        assert_eq!(resolution.resolve(|candidate| candidate == fallback), None);
    }

    #[test]
    fn windows_drive_relative_paths_are_recognized() {
        let is_drive_relative = |path: &str| is_windows_drive_relative(OsStr::new(path));
        assert!(is_drive_relative("C:tool"));
        assert!(is_drive_relative("c:"));
        assert!(!is_drive_relative("C:\\tool"));
        assert!(!is_drive_relative("C:/tool"));
        assert!(!is_drive_relative("1:tool"));
        assert!(!is_drive_relative("tool"));
        assert!(!is_drive_relative("\\tool"));
    }
}
