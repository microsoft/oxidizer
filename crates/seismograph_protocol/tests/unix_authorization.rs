// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Cross-user authorization using isolated Linux subprocess identities.

#![cfg(all(target_os = "linux", feature = "test-util"))]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]

#[cfg(test)]
mod tests {

    use std::fs;
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::process::CommandExt as _;
    use std::path::PathBuf;
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::time::Duration;

    use seismograph_protocol::message::{Request, Response};
    use seismograph_protocol::monitor::{InstanceId, MonitorDescriptor, MonitorEndpoint, MonitorOwner};
    use seismograph_protocol::transport::{Connection, Listener};
    use seismograph_protocol::{read_request, read_response, write_request, write_response};

    const OWNER: u32 = 60_001;
    const OTHER: u32 = 60_002;

    /// Owns the authorization fixture process until its explicit completion.
    struct ServerGuard {
        child: Option<Child>,
    }

    impl ServerGuard {
        fn new(child: Child) -> Self {
            Self { child: Some(child) }
        }

        fn child_mut(&mut self) -> &mut Child {
            self.child.as_mut().unwrap()
        }

        fn complete(mut self) -> std::io::Result<ExitStatus> {
            let status = self.child_mut().wait()?;
            self.child = None;
            Ok(status)
        }

        fn kill_and_reap(child: &mut Child) {
            _ = child.kill();
            _ = child.wait();
        }
    }

    impl Drop for ServerGuard {
        fn drop(&mut self) {
            if let Some(child) = &mut self.child {
                Self::kill_and_reap(child);
            }
        }
    }

    fn worker(mode: &str, directory: &std::path::Path, uid: u32) -> Command {
        let mut command =
            Command::new(std::env::current_exe().expect("the integration test executable is available for its subprocess fixtures"));
        command.args(["--ignored", "--exact", "tests::identity_worker", "--nocapture"]);
        command
            .env("SEISMOGRAPH_TEST_MODE", mode)
            .env("SEISMOGRAPH_TEST_DIRECTORY", directory)
            .env("XDG_RUNTIME_DIR", directory);
        command.uid(uid).gid(uid);
        command
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "cross-user authorization switches native process UIDs and uses kernel Unix sockets; native and cargo careful retain authorization coverage"
    )]
    fn owner_and_root_connect_but_another_user_cannot() {
        verify_authorization(true);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "cross-user authorization switches native process UIDs and uses filesystem permissions and Unix sockets; native and cargo careful retain setup-independent authorization coverage"
    )]
    fn private_temporary_registry_allows_owner_and_root_without_runtime_setup() {
        verify_authorization(false);
    }

    fn verify_authorization(with_runtime: bool) {
        if MonitorOwner::current().unwrap() != MonitorOwner::UnixUser(0) {
            eprintln!("cross-user case requires root; ordinary-user native cases run separately");
            return;
        }
        let temporary = tempfile::tempdir().unwrap();
        fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let directory = temporary.path().join(OWNER.to_string());
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let file = fs::File::open(&directory).unwrap();
        // SAFETY: the fixture directory descriptor is live; identities are isolated
        // numeric test IDs, not host accounts, and no parent process UID is changed.
        assert_eq!(unsafe { libc::fchown(file.as_raw_fd(), OWNER, OWNER) }, 0);
        let mut command = worker("server", &directory, OWNER);
        if !with_runtime {
            command.env_remove("XDG_RUNTIME_DIR");
        }
        let mut server = ServerGuard::new(command.stdout(Stdio::piped()).spawn().unwrap());
        let mut output = BufReader::new(server.child_mut().stdout.take().unwrap());
        let mut line = String::new();
        let path = loop {
            line.clear();
            assert_ne!(output.read_line(&mut line).unwrap(), 0, "server failed before publishing");
            if let Some(path) = readiness_path(&line) {
                break path;
            }
        };
        let directory = path.parent().unwrap();
        let descriptor = MonitorDescriptor::read_file(&seismograph_protocol::io::MonitorIo::new_native(), &path).unwrap();
        assert_eq!(descriptor.owner, MonitorOwner::UnixUser(OWNER));
        let discovered = seismograph_protocol::discovery::directories(&seismograph_protocol::io::MonitorIo::new_native())
            .unwrap()
            .filter_map(Result::ok)
            .find(|candidate| candidate.path() == directory)
            .unwrap();
        assert!(
            discovered
                .descriptors()
                .unwrap()
                .any(|entry| entry.as_ref().is_ok_and(|entry| *entry == descriptor))
        );
        let mut root = Connection::connect(
            &seismograph_protocol::io::MonitorIo::new_native(),
            &descriptor,
            Duration::from_secs(1),
        )
        .unwrap();
        write_request(&mut root, 1, &Request::Hello).unwrap();
        assert_eq!(read_response(&mut root).unwrap(), (1, Response::Acknowledged));
        assert!(worker("owner", directory, OWNER).status().unwrap().success());
        let status = worker("other", directory, OTHER)
            .env("SEISMOGRAPH_TEST_ENDPOINT", descriptor.endpoint.path())
            .status()
            .unwrap();
        assert!(status.success());
        let mut finish = Connection::connect(
            &seismograph_protocol::io::MonitorIo::new_native(),
            &descriptor,
            Duration::from_secs(1),
        )
        .unwrap();
        write_request(&mut finish, 1, &Request::Hello).unwrap();
        assert_eq!(read_response(&mut finish).unwrap(), (1, Response::Acknowledged));
        assert!(server.complete().unwrap().success());
    }

    fn readiness_path(line: &str) -> Option<PathBuf> {
        let (_, path) = line.split_once("READY ")?;
        Some(PathBuf::from(path.trim_end_matches(['\r', '\n'])))
    }

    #[test]
    fn readiness_accepts_libtest_prefixes_without_trimming_path_spaces() {
        for prefix in ["", "test tests::identity_worker ... "] {
            assert_eq!(
                readiness_path(&format!("{prefix}READY /path with spaces/monitor \n")),
                Some(PathBuf::from("/path with spaces/monitor "))
            );
        }
        assert_eq!(readiness_path("unrelated output"), None);
    }

    #[test]
    #[ignore = "subprocess helper, invoked with an isolated UID by the authorization test"]
    fn identity_worker() {
        let directory = PathBuf::from(std::env::var_os("SEISMOGRAPH_TEST_DIRECTORY").unwrap());
        match std::env::var("SEISMOGRAPH_TEST_MODE").unwrap().as_str() {
            "server" => {
                let io = seismograph_protocol::io::MonitorIo::new_native();
                let registry = seismograph_protocol::discovery::Directory::current(&io).unwrap();
                let directory = registry.path();
                let owner = MonitorOwner::current().unwrap();
                let process_id = std::process::id();
                let instance_id = InstanceId::from_bytes([7; 16]);
                let descriptor = MonitorDescriptor {
                    name: "worker".into(),
                    instance: None,
                    process_id,
                    instance_id,
                    endpoint: MonitorEndpoint::for_instance(directory, &owner, process_id, instance_id),
                    owner,
                };
                let listener = Listener::bind(&seismograph_protocol::io::MonitorIo::new_native(), &descriptor).unwrap();
                let path = directory.join(descriptor.file_name());
                descriptor
                    .write_file(&seismograph_protocol::io::MonitorIo::new_native(), &path)
                    .unwrap();
                println!("READY {}", path.display());
                std::io::stdout().flush().unwrap();
                testing::execute_or_terminate_process(|| {
                    let mut accepted = 0;
                    // Keep the registry alive until the unauthorized peer has tried,
                    // then answer root's final Hello with an acknowledgement before
                    // shutting down.
                    while accepted != 3 {
                        let mut connection = listener.accept().unwrap();
                        connection.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                        assert_eq!(read_request(&mut connection).unwrap(), (1, Request::Hello));
                        write_response(&mut connection, 1, &Response::Acknowledged).unwrap();
                        accepted += 1;
                    }
                });
                drop(listener);
                io.remove_descriptor(&path).unwrap();
            }
            "owner" => {
                let entry = fs::read_dir(directory)
                    .unwrap()
                    .map(Result::unwrap)
                    .find(|entry| entry.path().extension().is_some_and(|extension| extension == "monitor"))
                    .unwrap();
                let descriptor = MonitorDescriptor::read_file(&seismograph_protocol::io::MonitorIo::new_native(), entry.path()).unwrap();
                let mut connection = Connection::connect(
                    &seismograph_protocol::io::MonitorIo::new_native(),
                    &descriptor,
                    Duration::from_secs(1),
                )
                .unwrap();
                write_request(&mut connection, 1, &Request::Hello).unwrap();
                assert_eq!(read_response(&mut connection).unwrap(), (1, Response::Acknowledged));
            }
            "other" => {
                let path = PathBuf::from(std::env::var_os("SEISMOGRAPH_TEST_ENDPOINT").unwrap());
                let error = std::os::unix::net::UnixStream::connect(path).unwrap_err();
                assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
                assert_eq!(fs::read_dir(directory).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
            }
            mode => panic!("unexpected fixture mode {mode}"),
        }
    }
}
