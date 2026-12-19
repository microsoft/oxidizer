// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Behavior of `Launcher::new` with real, misbehaving child processes.
//!
//! Offspring exists to contain processes that hang, flood their output, or
//! leave descendants behind, so these tests are an exception to the repository
//! rule against spawning processes. Each child is this test executable, started
//! again with the ignored `helper` test and a role in `OFFSPRING_TEST_ROLE`.
//! Every child exits on its own after `LIFETIME`, whatever it is doing, so a
//! broken kill or pipe slows a test down but never hangs the test run or
//! leaves a process behind for long.

#![cfg(not(miri))]

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use offspring::{CaptureLimit, Command, ErrorKind, Launcher, Stdin, Stdio};

const ROLE: &str = "OFFSPRING_TEST_ROLE";

/// Runs only the ignored `helper` test, with its output going to the parent.
const HELPER_ARGS: [&str; 6] = ["--ignored", "--exact", "helper", "--nocapture", "--quiet", "--test-threads=1"];

/// How long a child runs at most when nothing kills it.
const LIFETIME: Duration = Duration::from_secs(30);

/// A timeout that a hung child always reaches, and that leaves a loaded host
/// enough time to start the child and let it write its first line.
const TIMEOUT: Duration = Duration::from_secs(2);

/// Long enough for a stop request and the end of the output, and much shorter
/// than `LIFETIME`, so that a pipe held open by a live descendant shows up as
/// an incomplete capture.
const GRACE: Duration = Duration::from_secs(2);

fn manifest_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// A command that starts this test executable as a child with `role`.
fn child(role: &str) -> Command {
    let exe = std::env::current_exe().expect("the test executable has a path");
    Command::new(exe).args(HELPER_ARGS).env(ROLE, role).grace_period(GRACE)
}

#[test]
fn reports_exit_code_output_and_stdin() {
    let output = Launcher::new().run(child("echo").stdin(Stdin::bytes("ping"))).unwrap();

    assert_eq!(output.status().code(), Some(7));
    assert!(output.stdout().to_string_lossy().contains("stdin=ping"));
    assert_eq!(output.stderr().to_string_lossy(), "to stderr");
    assert!(output.stdout().is_complete());
    assert!(output.stderr().is_complete());
}

#[test]
fn passes_environment_and_working_directory() {
    let dir = manifest_dir().join("src");
    let output = Launcher::new()
        .run(child("describe").env("OFFSPRING_TEST_VALUE", "a b=c").current_dir(&dir))
        .unwrap();

    let stdout = output.stdout().to_string_lossy();
    assert!(stdout.contains("value=a b=c\n"), "{stdout}");
    let reported = stdout
        .lines()
        .find_map(|line| line.strip_prefix("dir="))
        .expect("the child reports its directory");
    assert_eq!(std::fs::canonicalize(reported).unwrap(), std::fs::canonicalize(dir).unwrap());
}

#[test]
fn timeout_stops_a_hung_child() {
    let error = Launcher::new().run(child("hang").timeout(TIMEOUT)).unwrap_err();

    assert_eq!(error.kind(), ErrorKind::TimedOut);
    let output = error.output().expect("a timed out run holds its output");
    assert!(output.stdout().to_string_lossy().contains("hanging"));
    // On Unix the graceful stop request is `SIGTERM`, and the child does not
    // handle it.
    #[cfg(unix)]
    assert_eq!(output.status().signal(), Some(nix::libc::SIGTERM));
}

#[test]
fn kills_a_grandchild_that_holds_the_output_pipe_open() {
    // The grandchild inherits stdout and runs for `LIFETIME`. Unless the tree
    // is killed when the main child exits, the pipe stays open past the grace
    // period and the capture is incomplete.
    let output = Launcher::new().run(child("orphan")).unwrap();

    assert!(output.status().success());
    assert!(output.stdout().to_string_lossy().contains("grandchild started"));
    assert!(output.stdout().is_complete());
}

#[test]
fn timeout_kills_the_whole_tree() {
    let error = Launcher::new().run(child("orphan-and-hang").timeout(TIMEOUT)).unwrap_err();

    assert_eq!(error.kind(), ErrorKind::TimedOut);
    let output = error.output().expect("a timed out run holds its output");
    assert!(output.stdout().to_string_lossy().contains("grandchild started"));
    assert!(output.stdout().is_complete());
}

#[test]
fn bounds_a_flood_of_output() {
    let limit = CaptureLimit::new(1024, 512);
    let output = Launcher::new()
        .run(child("flood").stdout(Stdio::null()).stderr(Stdio::capture_with(limit)))
        .unwrap();

    let stderr = output.stderr();
    assert!(output.status().success());
    assert_eq!(stderr.total_len(), FLOOD_LEN);
    assert_eq!(stderr.head().len(), 1024);
    assert_eq!(stderr.tail().len(), 512);
    assert!(stderr.head().iter().chain(stderr.tail()).all(|&byte| byte == b'x'));
    assert!(stderr.is_truncated());
    assert!(stderr.is_complete());
}

#[test]
fn a_child_that_does_not_read_stdin_does_not_block_the_run() {
    // Much more than a pipe buffer, so a writer that waited for the child
    // would never finish.
    let input = vec![b'i'; 8 * 1024 * 1024];
    let output = Launcher::new().run(child("exit").stdin(Stdin::bytes(input))).unwrap();

    assert!(output.status().success());
}

/// The group that Offspring waits on is empty once the child leaves it, so
/// only the child itself can report the exit.
#[cfg(unix)]
#[test]
fn a_child_that_leaves_its_process_group_is_still_seen_to_exit() {
    let output = Launcher::new().run(child("leave-group").timeout(LIFETIME)).unwrap();

    assert_eq!(output.status().code(), Some(3));
}

#[test]
fn missing_program_is_not_found() {
    let error = Launcher::new()
        .run(Command::new("offspring-test-no-such-program").env("PATH", manifest_dir()))
        .unwrap_err();

    assert_eq!(error.kind(), ErrorKind::ProgramNotFound);
}

#[test]
fn missing_working_directory_is_reported() {
    let error = Launcher::new()
        .run(child("exit").current_dir(manifest_dir().join("no-such-directory")))
        .unwrap_err();

    assert_eq!(error.kind(), ErrorKind::WorkingDirectoryNotFound);
}

const FLOOD_LEN: u64 = 16 * 1024 * 1024;

/// The child side of the tests above. It does nothing unless a test started
/// this executable with a role.
#[test]
#[ignore = "child process helper, started by the other tests in this file"]
fn helper() {
    let Some(role) = std::env::var_os(ROLE) else {
        return;
    };
    // A child blocked on a pipe, such as a read of stdin or a write of a full
    // output pipe, still exits.
    std::thread::spawn(|| {
        std::thread::sleep(LIFETIME);
        std::process::exit(101);
    });
    match role.to_str().expect("roles are ASCII") {
        "echo" => {
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input).unwrap();
            println!("stdin={input}");
            eprint!("to stderr");
            std::process::exit(7);
        }
        "describe" => {
            println!("value={}", std::env::var("OFFSPRING_TEST_VALUE").unwrap());
            println!("dir={}", std::env::current_dir().unwrap().display());
        }
        "hang" => hang(),
        "orphan" => {
            start_grandchild();
        }
        "orphan-and-hang" => {
            start_grandchild();
            hang();
        }
        "flood" => {
            let chunk = vec![b'x'; 64 * 1024];
            let mut stderr = std::io::stderr().lock();
            for _ in 0..FLOOD_LEN / chunk.len() as u64 {
                stderr.write_all(&chunk).unwrap();
            }
        }
        "exit" => {}
        #[cfg(unix)]
        "leave-group" => {
            use nix::unistd::{Pid, getpgid, getppid, setpgid};

            let parent_group = getpgid(Some(getppid())).expect("the parent has a process group");
            setpgid(Pid::from_raw(0), parent_group).expect("a child can join the group of its parent");
            std::process::exit(3);
        }
        other => panic!("unknown role {other}"),
    }
}

fn hang() {
    println!("hanging");
    std::io::stdout().flush().expect("the parent reads stdout");
    std::thread::sleep(LIFETIME);
}

/// Starts a grandchild that hangs and shares this child's stdout.
#[expect(
    clippy::zombie_processes,
    reason = "the grandchild must outlive this child, which never waits for it; its container kills it"
)]
fn start_grandchild() {
    let exe: PathBuf = std::env::current_exe().expect("the test executable has a path");
    let _grandchild = std::process::Command::new(exe)
        .args(HELPER_ARGS)
        .env(ROLE, "hang")
        .stdin(std::process::Stdio::null())
        .spawn()
        .expect("the grandchild starts");
    println!("grandchild started");
    std::io::stdout().flush().expect("the parent reads stdout");
}
