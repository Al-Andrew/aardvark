#![cfg(unix)]

use std::{
    error::Error,
    ffi::OsString,
    thread,
    time::{Duration, Instant},
};

use aardvark_terminal::{
    InputError, MAX_INPUT_CHUNK_BYTES, PtyTerminalSession, SessionEvent, ShellConfig,
    TerminalSession, TerminalSize,
};

fn collect_until_exit(
    session: &mut impl TerminalSession<Error = aardvark_terminal::SessionError>,
) -> (Vec<u8>, u32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut output = Vec::new();
    loop {
        match session.poll_event().expect("session event") {
            Some(SessionEvent::Output(bytes)) => output.extend(bytes),
            Some(SessionEvent::Exited(status)) => return (output, status.exit_code()),
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            None => panic!("shell did not exit before deadline"),
        }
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
