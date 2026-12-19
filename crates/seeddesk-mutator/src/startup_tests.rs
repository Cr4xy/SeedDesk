//! Machine-helper replies and genuine application startup share a silent sink.
use crate::tests_prelude::*;
use std::io::Read;
use std::os::fd::{OwnedFd, RawFd};

struct RestoredOutput([(RawFd, OwnedFd); 2]);

impl Drop for RestoredOutput {
    fn drop(&mut self) {
        for (destination, saved) in &self.0 {
            // SAFETY: each saved descriptor is owned until after restoration.
            let result = unsafe { libc::dup2(saved.as_raw_fd(), *destination) };
            assert_eq!(result, *destination);
        }
    }
}

fn captured_output(action: impl FnOnce()) -> (Vec<u8>, Vec<u8>) {
    let directory = TempDir::new().unwrap();
    let stdout = directory.path().join("stdout");
    let stderr = directory.path().join("stderr");
    let save = |descriptor| {
        // SAFETY: dup returns a fresh descriptor owned by this guard.
        let saved = unsafe { libc::dup(descriptor) };
        assert!(saved >= 0);
        unsafe { OwnedFd::from_raw_fd(saved) }
    };
    let guard = RestoredOutput([
        (libc::STDOUT_FILENO, save(libc::STDOUT_FILENO)),
        (libc::STDERR_FILENO, save(libc::STDERR_FILENO)),
    ]);
    for (destination, path) in [
        (libc::STDOUT_FILENO, &stdout),
        (libc::STDERR_FILENO, &stderr),
    ] {
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt captures a child's output, read after it exits
        let file = File::create(path).unwrap();
        // SAFETY: file stays live for dup2, whose destination owns its copy.
        assert_eq!(
            unsafe { libc::dup2(file.as_raw_fd(), destination) },
            destination
        );
    }
    action();
    // Returning from the real main flushes stdout; this in-process dispatch
    // must do that before restoring its redirected descriptor.
    io::stdout().flush().unwrap();
    assert!(flush_diagnostics(test_budget(Duration::from_secs(30))));
    drop(guard);
    (fs::read(stdout).unwrap(), fs::read(stderr).unwrap())
}

#[test]
fn machine_helpers_keep_the_approved_reply_bytes_and_empty_stderr() {
    seeddesk_test_seal::seal_test!();
    // Exercise the real early dispatch, including sink and panic setup.
    run_command_line(vec!["--seeddesk-build-id".to_owned()]);
    assert_eq!(DIAGNOSTICS_QUEUED.load(Ordering::Acquire), 0);
    assert!(recorded_diagnostics().is_empty());
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("diagnostics.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let credential = "a".repeat(32);
    std::env::set_var(DIAGNOSTIC_PORTAL_SOCKET_ENV, &path);
    std::env::set_var(DIAGNOSTIC_PORTAL_CREDENTIAL_ENV, &credential);
    let request = parse_diagnostic_client_arguments(&["safe".to_owned()]).unwrap();
    let expected_request = diagnostic_portal_request(&credential, &request).unwrap();
    let approved = "approved\r\nexact\rbytes\nλ";
    let response = serde_json::to_vec(&DiagnosticClientWireResponse::Ok {
        content: approved.to_owned(),
    })
    .unwrap();
    let (stdout, stderr) = thread::scope(|scope| {
        let server = scope.spawn(move || {
            let deadline = test_deadline(Duration::from_secs(30));
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        assert!(seeddesk_wait::ready(
                            &listener,
                            seeddesk_wait::Interest::Readable,
                            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                        )
                        .unwrap());
                    }
                    Err(error) => panic!("accept controlled diagnostic call: {error}"),
                }
            };
            stream
                .set_read_timeout(Some(test_budget(Duration::from_secs(30))))
                .unwrap();
            stream
                .set_write_timeout(Some(test_budget(Duration::from_secs(30))))
                .unwrap();
            let mut received = Vec::new();
            stream.read_to_end(&mut received).unwrap();
            assert_eq!(received, expected_request);
            stream.write_all(&response).unwrap();
        });
        let output = captured_output(|| {
            run_command_line(vec![
                DIAGNOSTIC_PORTAL_CLIENT_ARGUMENT.to_owned(),
                "safe".to_owned(),
            ])
        });
        server.join().unwrap();
        output
    });
    assert_eq!(stdout, approved.as_bytes());
    assert!(
        stderr.is_empty(),
        "machine reply had unexpected stderr: {stderr:?}"
    );
    assert!(recorded_diagnostics().is_empty());
    assert_eq!(DIAGNOSTICS_QUEUED.load(Ordering::Acquire), 0);
}

#[test]
fn application_role_start_keeps_its_marker_and_original_result() {
    seeddesk_test_seal::seal_test!();
    let mut calls = 0;
    let (stdout, stderr) = captured_output(|| {
        let error = run_application_role(|| {
            calls += 1;
            Err(anyhow::anyhow!("original role failure"))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "original role failure");
    });
    let expected = format!("mutator_process_started pid={}\n", std::process::id());
    assert_eq!(calls, 1);
    assert!(stdout.is_empty());
    assert_eq!(stderr, expected.as_bytes());
    assert_eq!(recorded_diagnostics(), vec![expected]);
}

#[test]
fn quiet_helper_initialization_keeps_real_panic_diagnostics() {
    seeddesk_test_seal::seal_test!();
    run_command_line(vec!["--seeddesk-build-id".to_owned()]);
    let (_, stderr) = captured_output(|| {
        let result = std::panic::catch_unwind(|| panic!("controlled helper panic"));
        assert!(result.is_err());
    });
    let stderr = String::from_utf8(stderr).unwrap();
    assert!(stderr.contains("mutator_panic "));
    assert!(stderr.contains("controlled helper panic"));
    assert!(!stderr.contains("mutator_process_started"));
}
