// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public behavior of `Launcher::run`, driven by `FakeLauncher`.

use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::time::Duration;

use offspring::{CancelToken, CaptureLimit, Command, ErrorKind, FakeLauncher, FakeResponse, FakeSignal, Launcher, Stdin, Stdio};
use ohno::ErrorExt;

fn args(values: &[&str]) -> Vec<OsString> {
    values.iter().map(OsString::from).collect()
}

/// Runs `command` and returns the fake time that the run used.
fn timed_run(fake: &FakeLauncher, command: &Command) -> (Result<offspring::Output, offspring::Error>, Duration) {
    let clock = fake.clock_control().to_simple_clock();
    let start = clock.instant();
    let result = Launcher::fake(fake).run(command);
    (result, clock.instant() - start)
}

#[test]
fn captures_output_and_records_invocation() {
    let fake = FakeLauncher::new();
    fake.respond("git", FakeResponse::new().stdout("clean\n").stderr("note\n"));

    let output = Launcher::fake(&fake).run(Command::new("git").args(["status", "--short"])).unwrap();

    assert!(output.status().success());
    assert_eq!(output.stdout().to_string_lossy(), "clean\n");
    assert_eq!(output.stderr().to_string_lossy(), "note\n");
    assert_eq!(output.command_line(), "git status --short");

    let invocations = fake.invocations();
    assert_eq!(invocations.len(), 1);
    let invocation = &invocations[0];
    assert_eq!(invocation.program(), "git");
    assert_eq!(invocation.resolved_program(), Path::new("/fake/bin/git"));
    assert_eq!(invocation.args(), args(&["status", "--short"]));
    assert_eq!(invocation.env_var("PATH").unwrap(), "/fake/bin");
    // The fake uses the Unix rules, so variable names are case sensitive.
    assert!(invocation.env_var("path").is_none());
    assert_eq!(invocation.current_dir(), None);
    // The tree is always killed after the main child exits.
    assert_eq!(invocation.signals(), [FakeSignal::Kill]);
}

#[test]
fn bound_command_runs_on_its_launcher() {
    let fake = FakeLauncher::new();
    fake.respond("git", FakeResponse::new().stdout("clean\n"));
    let launcher = Launcher::fake(&fake);

    let output = launcher.cmd("git").args(["status", "--short"]).run().unwrap();
    assert_eq!(output.stdout().to_string_lossy(), "clean\n");

    // An owned command and a bound command also run with `Launcher::run`.
    launcher.run(Command::new("git").arg("fetch")).unwrap();
    launcher.run(launcher.cmd("git").arg("pull")).unwrap();

    let invocations = fake.invocations();
    let all_args: Vec<_> = invocations.iter().map(offspring::FakeInvocation::args).collect();
    assert_eq!(all_args, [args(&["status", "--short"]), args(&["fetch"]), args(&["pull"])]);
}

#[test]
fn non_zero_exit_is_output_until_ensure_success() {
    let fake = FakeLauncher::new();
    fake.respond("cargo", FakeResponse::new().exit_code(101).stderr("error: could not compile\n"));

    let output = Launcher::fake(&fake).run(Command::new("cargo").arg("build")).unwrap();
    assert_eq!(output.status().code(), Some(101));

    let error = output.ensure_success().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Failed);
    assert_eq!(error.message(), "`cargo build` failed with exit code 101: error: could not compile");
    assert_eq!(error.into_output().unwrap().status().code(), Some(101));
}

#[test]
fn signal_exit_is_reported() {
    let fake = FakeLauncher::new();
    fake.respond("worker", FakeResponse::new().exit_signal(11));

    let output = Launcher::fake(&fake).run(Command::new("worker")).unwrap();
    assert_eq!(output.status().signal(), Some(11));
    assert!(!output.status().success());
}

#[test]
fn missing_program_fails_before_spawn() {
    let fake = FakeLauncher::new();
    fake.respond("az", FakeResponse::new());
    fake.remove_program("az");

    let error = Launcher::fake(&fake).run(Command::new("az").arg("login")).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ProgramNotFound);
    assert_eq!(error.message(), "`az login`: the program `az` was not found");
    assert!(fake.invocations().is_empty());
}

#[test]
fn empty_path_finds_no_bare_program() {
    let fake = FakeLauncher::new();
    fake.respond("git", FakeResponse::new());
    fake.set_parent_env([("HOME", "/home/user")]);

    let error = Launcher::fake(&fake).run(Command::new("git")).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ProgramNotFound);
}

#[test]
fn missing_working_directory_is_its_own_error() {
    let fake = FakeLauncher::new();
    fake.respond("git", FakeResponse::new());
    fake.remove_dir("/gone");

    let error = Launcher::fake(&fake).run(Command::new("git").current_dir("/gone")).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::WorkingDirectoryNotFound);
    assert!(error.message().contains("/gone"));
}

#[test]
fn spawn_failure_keeps_os_error() {
    let fake = FakeLauncher::new();
    fake.respond("tool", FakeResponse::new().fails_to_spawn(io::ErrorKind::PermissionDenied));

    let error = Launcher::fake(&fake).run(Command::new("tool")).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Spawn);
    // Intentional implementation-detail check: public spawn failures must retain the operating-system cause.
    let source = std::iter::successors(Some(&error as &(dyn std::error::Error + 'static)), |error| {
        std::error::Error::source(*error)
    })
    .find_map(|error| error.downcast_ref::<io::Error>())
    .expect("the operating-system spawn error is retained");
    assert_eq!(source.kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn program_without_response_fails_to_spawn() {
    let fake = FakeLauncher::new();
    let error = Launcher::fake(&fake).run(Command::new("unknown")).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Spawn);
}

#[test]
fn exact_arguments_take_precedence() {
    let fake = FakeLauncher::new();
    fake.respond("git", FakeResponse::new().stdout("any"));
    fake.respond_to("git", ["rev-parse", "HEAD"], FakeResponse::new().stdout("abc123"));
    let launcher = Launcher::fake(&fake);

    let head = launcher.run(Command::new("git").args(["rev-parse", "HEAD"])).unwrap();
    let other = launcher.run(Command::new("git").arg("status")).unwrap();
    assert_eq!(head.stdout().to_string_lossy(), "abc123");
    assert_eq!(other.stdout().to_string_lossy(), "any");
}

#[test]
fn exact_arguments_match_only_their_program() {
    let fake = FakeLauncher::new();
    fake.respond("cargo", FakeResponse::new().stdout("cargo"));
    fake.respond_to("git", ["build"], FakeResponse::new().stdout("git"));

    let output = Launcher::fake(&fake).run(Command::new("cargo").arg("build")).unwrap();
    assert_eq!(output.stdout().to_string_lossy(), "cargo");
}

#[test]
fn relative_program_path_defaults_to_fake_working_directory() {
    let fake = FakeLauncher::new();
    fake.respond("./tool", FakeResponse::new());

    Launcher::fake(&fake).run(Command::new("./tool")).unwrap();
    assert_eq!(fake.invocations()[0].resolved_program(), Path::new("/fake/cwd/./tool"));
}

#[test]
fn timeout_terminates_then_returns_partial_output() {
    let fake = FakeLauncher::new();
    fake.respond("server", FakeResponse::new().stdout("starting\n").runs_for(Duration::from_mins(1)));

    let command = Command::new("server").timeout(Duration::from_secs(5));
    let (result, elapsed) = timed_run(&fake, &command);

    let error = result.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    assert_eq!(error.message(), "`server` timed out after 5s");
    let output = error.output().unwrap();
    assert_eq!(output.stdout().to_string_lossy(), "starting\n");
    assert_eq!(output.status().signal(), Some(15));
    assert_eq!(fake.invocations()[0].signals(), [FakeSignal::Terminate, FakeSignal::Kill]);
    assert!(elapsed >= Duration::from_secs(5));
    assert!(elapsed < Duration::from_secs(6));
}

#[test]
fn timeout_kills_tree_that_ignores_terminate_after_grace_period() {
    let fake = FakeLauncher::new();
    fake.respond("stubborn", FakeResponse::new().runs_for(Duration::from_mins(1)).ignores_terminate());

    let command = Command::new("stubborn")
        .timeout(Duration::from_secs(5))
        .grace_period(Duration::from_secs(3));
    let (result, elapsed) = timed_run(&fake, &command);

    let error = result.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    assert_eq!(error.output().unwrap().status().signal(), Some(9));
    assert_eq!(
        fake.invocations()[0].signals(),
        [FakeSignal::Terminate, FakeSignal::Kill, FakeSignal::Kill]
    );
    assert!(elapsed >= Duration::from_secs(8));
    assert!(elapsed < Duration::from_secs(9));
}

#[test]
fn child_that_exits_before_timeout_succeeds() {
    let fake = FakeLauncher::new();
    fake.respond("build", FakeResponse::new().runs_for(Duration::from_secs(2)));

    let command = Command::new("build").timeout(Duration::from_secs(5));
    let (result, elapsed) = timed_run(&fake, &command);

    assert!(result.unwrap().status().success());
    assert!(elapsed >= Duration::from_secs(2));
    assert!(elapsed < Duration::from_secs(3));
}

#[test]
fn cancellation_stops_running_tree() {
    let fake = FakeLauncher::new();
    let token = CancelToken::new();
    fake.respond(
        "watch",
        FakeResponse::new()
            .runs_for(Duration::from_mins(1))
            .cancels(&token, Duration::from_secs(3)),
    );

    let (result, elapsed) = timed_run(&fake, &Command::new("watch").cancel_token(&token));

    let error = result.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Cancelled);
    assert_eq!(error.message(), "`watch` was cancelled");
    assert!(error.output().is_some());
    assert!(elapsed >= Duration::from_secs(3));
    assert!(elapsed < Duration::from_secs(4));
}

#[test]
fn cancelled_token_prevents_spawn() {
    let fake = FakeLauncher::new();
    fake.respond("tool", FakeResponse::new());
    let token = CancelToken::new();
    token.cancel();

    let error = Launcher::fake(&fake).run(Command::new("tool").cancel_token(&token)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Cancelled);
    assert!(error.output().is_none());
    assert!(fake.invocations().is_empty());
}

#[test]
fn capture_limit_keeps_head_and_tail() {
    let fake = FakeLauncher::new();
    fake.respond("noisy", FakeResponse::new().stdout("0123456789"));

    let command = Command::new("noisy").stdout(Stdio::capture_with(CaptureLimit::new(3, 2)));
    let output = Launcher::fake(&fake).run(&command).unwrap();

    let stdout = output.stdout();
    assert_eq!(stdout.head(), b"012");
    assert_eq!(stdout.tail(), b"89");
    assert_eq!(stdout.total_len(), 10);
    assert_eq!(stdout.omitted_len(), 5);
    assert_eq!(stdout.to_string_lossy(), "012\n[... 5 bytes omitted ...]\n89");
}

#[test]
fn output_held_open_is_incomplete_after_grace_period() {
    let fake = FakeLauncher::new();
    fake.respond("daemonizer", FakeResponse::new().stdout("forked\n").keeps_output_open());

    let command = Command::new("daemonizer").grace_period(Duration::from_secs(1));
    let (result, elapsed) = timed_run(&fake, &command);

    let output = result.unwrap();
    assert!(output.status().success());
    assert!(!output.stdout().is_complete());
    assert_eq!(output.stdout().to_string_lossy(), "forked\n");
    assert!(elapsed >= Duration::from_secs(1));
    assert!(elapsed < Duration::from_secs(2));
}

#[test]
fn null_and_inherited_streams_are_not_captured() {
    let fake = FakeLauncher::new();
    fake.respond("tool", FakeResponse::new().stdout("out").stderr("err"));

    let command = Command::new("tool").stdout(Stdio::null()).stderr(Stdio::inherit());
    let output = Launcher::fake(&fake).run(&command).unwrap();

    assert!(output.stdout().is_empty());
    assert!(output.stderr().is_empty());
    assert!(output.stdout().is_complete());
}

#[test]
fn stdin_bytes_reach_child() {
    let fake = FakeLauncher::new();
    fake.respond("cargo", FakeResponse::new());

    let command = Command::new("cargo").arg("login").stdin(Stdin::bytes("secret-token"));
    Launcher::fake(&fake).run(&command).unwrap();

    assert_eq!(fake.invocations()[0].stdin(), b"secret-token");
    assert_eq!(fake.invocations()[0].stdin_mode(), Stdin::bytes("secret-token"));
}

#[test]
fn inherited_stdin_sends_no_bytes() {
    let fake = FakeLauncher::new();
    fake.respond("tool", FakeResponse::new());
    let launcher = Launcher::fake(&fake);

    let output = launcher.run(Command::new("tool").stdin(Stdin::inherit())).unwrap();
    launcher.run(Command::new("tool")).unwrap();

    assert!(output.status().success());
    let invocations = fake.invocations();
    assert!(invocations[0].stdin().is_empty());
    // The mode tells an inherited stdin from the default null stdin.
    assert_eq!(invocations[0].stdin_mode(), Stdin::inherit());
    assert_eq!(invocations[1].stdin_mode(), Stdin::null());
}

#[test]
fn environment_policy_builds_complete_environment() {
    let fake = FakeLauncher::new();
    fake.respond("rustc", FakeResponse::new());
    fake.set_parent_env([("PATH", "/bin"), ("RUSTFLAGS", "-Dwarnings"), ("HOME", "/home/user")]);

    let command = Command::new("rustc")
        .env_clear()
        .env_inherit("PATH")
        .env_inherit("NOT_SET")
        .env("LANG", "C")
        .env("CARGO_TERM_COLOR", "never")
        .env_remove("CARGO_TERM_COLOR");
    Launcher::fake(&fake).run(&command).unwrap();

    let invocation = &fake.invocations()[0];
    assert_eq!(
        invocation.env(),
        [
            (OsString::from("PATH"), OsString::from("/bin")),
            (OsString::from("LANG"), OsString::from("C"))
        ]
    );
    assert_eq!(invocation.resolved_program(), Path::new("/bin/rustc"));
}

#[test]
fn inherited_environment_keeps_parent_variables() {
    let fake = FakeLauncher::new();
    fake.respond("tool", FakeResponse::new());
    fake.set_parent_env([("PATH", "/bin"), ("RUSTFLAGS", "-Dwarnings")]);

    Launcher::fake(&fake)
        .run(Command::new("tool").env_remove("RUSTFLAGS").env("CI", "1"))
        .unwrap();

    let invocation = &fake.invocations()[0];
    assert_eq!(invocation.env_var("PATH").unwrap(), "/bin");
    assert_eq!(invocation.env_var("CI").unwrap(), "1");
    assert!(invocation.env_var("RUSTFLAGS").is_none());
}

#[test]
fn relative_program_path_follows_working_directory() {
    let fake = FakeLauncher::new();
    fake.respond("./build.sh", FakeResponse::new());
    fake.set_current_dir("/parent");
    let launcher = Launcher::fake(&fake);

    launcher.run(Command::new("./build.sh").current_dir("/repo")).unwrap();
    launcher.run(Command::new("./build.sh")).unwrap();
    launcher.run(Command::new("./build.sh").current_dir("sub")).unwrap();

    let resolved: Vec<_> = fake
        .invocations()
        .iter()
        .map(|invocation| invocation.resolved_program().to_owned())
        .collect();
    assert_eq!(resolved[0], Path::new("/repo/./build.sh"));
    assert_eq!(resolved[1], Path::new("/parent/./build.sh"));
    assert_eq!(resolved[2], Path::new("/parent/sub/./build.sh"));
    assert_eq!(fake.invocations()[0].current_dir(), Some(Path::new("/repo")));
}

#[test]
fn secret_arguments_stay_out_of_messages() {
    let fake = FakeLauncher::new();
    fake.respond("tool", FakeResponse::new().exit_code(1));

    let command = Command::new("tool").arg("--token").secret_arg("hunter2");
    let output = Launcher::fake(&fake).run(&command).unwrap();
    let error = output.ensure_success().unwrap_err();

    assert!(!error.to_string().contains("hunter2"));
    assert!(!format!("{error:?}").contains("hunter2"));
    assert!(error.message().starts_with("`tool --token ***` failed"));
    assert_eq!(fake.invocations()[0].args(), args(&["--token", "hunter2"]));
}

#[test]
fn fake_debug_output_hides_values() {
    let fake = FakeLauncher::new();
    fake.set_parent_env([("PATH", "/bin"), ("PARENT_TOKEN", "hunter1")]);
    fake.respond_to("tool", ["hunter2"], FakeResponse::new());

    let command = Command::new("tool")
        .secret_arg("hunter2")
        .env("CHILD_TOKEN", "hunter3")
        .stdin(Stdin::bytes("hunter4"));
    Launcher::fake(&fake).run(&command).unwrap();

    let invocation = format!("{:?}", fake.invocations()[0]);
    let launcher = format!("{fake:?}");
    for debug in [&invocation, &launcher] {
        assert!(!debug.contains("hunter"), "{debug}");
    }
    assert!(invocation.contains("CHILD_TOKEN"));
    assert!(invocation.contains("<1 arguments>"));
    assert!(invocation.contains("<7 bytes>"));
    assert!(launcher.contains("PARENT_TOKEN"));
}

#[test]
fn clones_share_one_fake() {
    let fake = FakeLauncher::default();
    let other = fake.clone();
    other.respond("tool", FakeResponse::new());
    let launcher = Launcher::fake(&fake);
    let shared = launcher.clone();

    shared.run(Command::new("tool")).unwrap();
    launcher.run(Command::new("tool")).unwrap();
    assert_eq!(other.invocations().len(), 2);
}
