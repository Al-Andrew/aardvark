#![cfg(unix)]

use std::{
    error::Error,
    ffi::OsString,
    thread,
    time::{Duration, Instant},
};

use aardvark_terminal::{
    InputError, MAX_INPUT_CHUNK_BYTES, PtyTerminalSession, SessionEvent, ShellConfig,
    ShutdownStatus, TerminalSession, TerminalSize,
};

fn collect_until_exit(
    session: &mut impl TerminalSession<Error = aardvark_terminal::SessionError>,
) -> (Vec<u8>, u32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut output = Vec::new();
    loop {
        match session.poll_event().unwrap_or_else(|error| {
            panic!(
                "PTY layer failed while polling for child exit; output={:?}, error={error}",
                String::from_utf8_lossy(&output)
            )
        }) {
            Some(SessionEvent::Output(bytes)) => output.extend(bytes),
            Some(SessionEvent::Exited(status)) => return (output, status.exit_code()),
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            None => panic!(
                "PTY layer did not report child exit before deadline; output={:?}",
                String::from_utf8_lossy(&output)
            ),
        }
    }
}

fn collect_until_output(
    session: &mut impl TerminalSession<Error = aardvark_terminal::SessionError>,
    expected: &str,
) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut output = Vec::new();
    loop {
        match session.poll_event().unwrap_or_else(|error| {
            panic!(
                "PTY layer failed while polling for {expected:?} at the configured-shell \
                 boundary; output={:?}, error={error}",
                String::from_utf8_lossy(&output)
            )
        }) {
            Some(SessionEvent::Output(bytes)) => {
                output.extend(bytes);
                if String::from_utf8_lossy(&output).contains(expected) {
                    return output;
                }
            }
            Some(SessionEvent::Exited(status)) => panic!(
                "configured shell exited with status {} before producing {expected:?}; output={:?}",
                status.exit_code(),
                String::from_utf8_lossy(&output)
            ),
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            None => panic!(
                "PTY layer did not produce {expected:?} before deadline; output={:?}",
                String::from_utf8_lossy(&output)
            ),
        }
    }
}

#[test]
fn failed_child_command_keeps_the_same_configured_shell_usable() {
    let config = ShellConfig {
        executable: OsString::from("/bin/sh"),
        environment: [(OsString::from("LC_ALL"), OsString::from("C"))]
            .into_iter()
            .collect(),
        ..ShellConfig::default()
    };
    let mut session = PtyTerminalSession::spawn(config, TerminalSize::new(80, 24))
        .expect("PTY layer failed to spawn configured shell");

    session
        .try_send_input(b"printf '%s%s:%s\\n' shell -before \"$$\"\r")
        .expect("PTY layer rejected initial PID command at size 80x24");
    let before = collect_until_output(&mut session, "shell-before:");

    session
        .try_send_input(b"git tatu; printf '%s%s:%s\\n' child -status \"$?\"\r")
        .expect("PTY layer rejected Git failure command at size 80x24");
    let failure = collect_until_output(&mut session, "child-status:");
    let failure_text = String::from_utf8_lossy(&failure);
    assert!(
        failure_text.contains("git: 'tatu' is not a git command"),
        "PTY layer did not capture Git's invalid-subcommand failure at size 80x24; output={:?}",
        failure_text
    );
    let child_status = failure_text
        .split("child-status:")
        .nth(1)
        .and_then(|text| text.lines().next())
        .map(str::trim)
        .unwrap_or_else(|| {
            panic!(
                "PTY layer did not expose the failed child status at size 80x24; \
                 output={failure_text:?}"
            )
        });
    assert_ne!(
        child_status, "0",
        "PTY layer reported the invalid Git child as successful at size 80x24; \
         child_status={child_status:?}, output={failure_text:?}"
    );

    session
        .try_send_input(b"printf '%s%s:%s\\n' shell -after \"$$\"\r")
        .expect("PTY layer rejected follow-up PID command at size 80x24");
    let after = collect_until_output(&mut session, "shell-after:");

    let before = String::from_utf8_lossy(&before);
    let after = String::from_utf8_lossy(&after);
    let before_pid = before
        .split("shell-before:")
        .nth(1)
        .and_then(|text| text.lines().next())
        .map(str::trim)
        .unwrap_or_else(|| {
            panic!(
                "PTY layer did not expose the initial configured-shell PID at size 80x24; \
                 output={before:?}"
            )
        });
    let after_pid = after
        .split("shell-after:")
        .nth(1)
        .and_then(|text| text.lines().next())
        .map(str::trim)
        .unwrap_or_else(|| {
            panic!(
                "PTY layer did not expose the follow-up configured-shell PID at size 80x24; \
                 output={after:?}"
            )
        });
    assert_eq!(
        after_pid, before_pid,
        "PTY layer replaced the configured shell after a failed child at size 80x24; \
         before_pid={before_pid:?}, after_pid={after_pid:?}, \
         before_output={before:?}, after_output={after:?}"
    );
}

#[test]
fn configured_shell_exit_is_reported_as_a_lifecycle_event() {
    let config = ShellConfig {
        executable: OsString::from("/bin/sh"),
        ..ShellConfig::default()
    };
    let mut session = PtyTerminalSession::spawn(config, TerminalSize::new(80, 24))
        .expect("PTY layer failed to spawn configured shell");

    session
        .try_send_input(b"exit 23\r")
        .expect("PTY layer rejected configured-shell exit command at size 80x24");
    let (output, exit_code) = collect_until_exit(&mut session);

    assert_eq!(
        exit_code,
        23,
        "PTY layer reported the wrong configured-shell lifecycle status at size 80x24; \
         actual_status={exit_code}, output={:?}",
        String::from_utf8_lossy(&output)
    );
}

#[test]
fn forced_child_exit_is_reported_without_hanging_the_pty_layer() {
    let config = ShellConfig {
        executable: OsString::from("/bin/sh"),
        args: vec![
            OsString::from("-c"),
            OsString::from("printf 'before-signal'; kill -KILL $$"),
        ],
        ..ShellConfig::default()
    };
    let mut session = PtyTerminalSession::spawn(config, TerminalSize::new(80, 24))
        .expect("PTY layer failed to spawn forced-exit fixture");

    let (output, exit_code) = collect_until_exit(&mut session);

    assert!(
        String::from_utf8_lossy(&output).contains("before-signal"),
        "PTY layer lost output emitted before forced child exit: {:?}",
        String::from_utf8_lossy(&output)
    );
    assert_ne!(exit_code, 0, "PTY layer reported forced exit as success");
}

#[test]
fn repeated_shell_creation_releases_each_pty_lifecycle() {
    for iteration in 0..8 {
        let marker = format!("shell-{iteration}");
        let config = ShellConfig {
            executable: OsString::from("/bin/sh"),
            args: vec![
                OsString::from("-c"),
                OsString::from(format!("printf '{marker}'")),
            ],
            ..ShellConfig::default()
        };
        let mut session = PtyTerminalSession::spawn(config, TerminalSize::new(40, 8))
            .unwrap_or_else(|error| {
                panic!("PTY layer failed to create shell iteration {iteration}: {error}")
            });

        let (output, exit_code) = collect_until_exit(&mut session);
        assert_eq!(
            exit_code,
            0,
            "PTY layer returned a failing status at iteration {iteration}; output={:?}",
            String::from_utf8_lossy(&output)
        );
        assert!(
            String::from_utf8_lossy(&output).contains(&marker),
            "PTY layer lost output at iteration {iteration}; output={:?}",
            String::from_utf8_lossy(&output)
        );
        assert_eq!(
            session
                .shutdown_timeout(Duration::from_secs(2))
                .unwrap_or_else(|error| panic!(
                    "PTY layer cleanup failed at iteration {iteration}: {error}"
                )),
            ShutdownStatus::Complete,
            "PTY layer cleanup timed out at iteration {iteration}"
        );
    }
}

#[test]
fn configured_shell_receives_arguments_environment_and_initial_directory() {
    let directory = tempfile::tempdir().unwrap();
    let config = ShellConfig {
        executable: OsString::from("/bin/sh"),
        args: vec![
            OsString::from("-c"),
            OsString::from("printf '%s|%s' \"$AARDVARK_TEST\" \"$PWD\""),
        ],
        environment: [(
            OsString::from("AARDVARK_TEST"),
            OsString::from("configured"),
        )]
        .into_iter()
        .collect(),
        initial_directory: Some(directory.path().to_owned()),
    };
    let mut session = PtyTerminalSession::spawn(config, TerminalSize::new(80, 24)).unwrap();

    let (output, exit_code) = collect_until_exit(&mut session);

    assert_eq!(exit_code, 0);
    let output = String::from_utf8_lossy(&output);
    assert!(output.contains("configured|"));
    assert!(output.contains(&directory.path().display().to_string()));
}

#[test]
fn shell_input_and_resize_are_available_without_blocking_calls() {
    let config = ShellConfig {
        executable: OsString::from("/bin/sh"),
        args: vec![
            OsString::from("-c"),
            OsString::from("read value; printf 'received:%s' \"$value\""),
        ],
        ..ShellConfig::default()
    };
    let mut session = PtyTerminalSession::spawn(config, TerminalSize::new(80, 24)).unwrap();

    session
        .resize(TerminalSize::new(100, 40))
        .expect("resize succeeds");
    session.try_send_input(b"hello\r").expect("input is queued");

    let (output, exit_code) = collect_until_exit(&mut session);
    assert_eq!(exit_code, 0);
    assert!(String::from_utf8_lossy(&output).contains("received:hello"));
    session.shutdown().unwrap();
    session.shutdown().unwrap();
}

#[test]
fn input_backpressure_is_bounded_and_reported_without_waiting() {
    let config = ShellConfig {
        executable: OsString::from("/bin/sh"),
        args: vec![OsString::from("-c"), OsString::from("sleep 30")],
        ..ShellConfig::default()
    };
    let mut session = PtyTerminalSession::spawn(config, TerminalSize::new(80, 24)).unwrap();
    let oversized_paste = vec![b'x'; MAX_INPUT_CHUNK_BYTES + 1];

    let result = session.try_send_input(&oversized_paste);

    assert_eq!(
        result,
        Err(InputError::ChunkTooLarge {
            bytes: MAX_INPUT_CHUNK_BYTES + 1,
            maximum: MAX_INPUT_CHUNK_BYTES,
        })
    );
    session.shutdown().unwrap();
}

#[test]
fn invalid_initial_directory_names_shell_and_directory_without_spawning() {
    let missing = std::env::temp_dir().join(format!(
        "aardvark-missing-shell-directory-{}",
        std::process::id()
    ));
    let config = ShellConfig {
        executable: OsString::from("/bin/sh"),
        initial_directory: Some(missing.clone()),
        ..ShellConfig::default()
    };

    let error = match PtyTerminalSession::spawn(config, TerminalSize::new(80, 24)) {
        Ok(_) => panic!("missing initial directory was accepted"),
        Err(error) => error,
    };

    let message = error.to_string();
    assert!(message.contains("/bin/sh"));
    assert!(message.contains(&missing.display().to_string()));
    assert!(error.source().is_some());
}

#[test]
fn invalid_spawn_names_executable_and_inherited_directory_with_source() {
    let executable = OsString::from("/aardvark/does/not/exist/shell");
    let config = ShellConfig {
        executable: executable.clone(),
        ..ShellConfig::default()
    };

    let error = match PtyTerminalSession::spawn(config, TerminalSize::new(80, 24)) {
        Ok(_) => panic!("missing executable was spawned"),
        Err(error) => error,
    };

    let message = error.to_string();
    assert!(message.contains(&executable.to_string_lossy().to_string()));
    assert!(message.contains("<inherited>"));
    assert!(error.source().is_some());
}

#[test]
fn invalid_spawn_size_is_a_typed_error_before_pty_creation() {
    let config = ShellConfig {
        executable: OsString::from("/aardvark/does/not/exist/shell"),
        ..ShellConfig::default()
    };

    let error = match PtyTerminalSession::spawn(config, TerminalSize::new(0, 24)) {
        Ok(_) => panic!("zero-width terminal was accepted"),
        Err(error) => error,
    };

    assert_eq!(
        error.terminal_size_error(),
        Some(&aardvark_terminal::TerminalSizeError::ZeroColumns)
    );
    assert!(error.to_string().contains("/aardvark/does/not/exist/shell"));
    assert!(error.to_string().contains("<inherited>"));
}
