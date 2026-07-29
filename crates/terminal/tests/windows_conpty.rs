#![cfg(windows)]

use std::{
    ffi::OsString,
    thread,
    time::{Duration, Instant},
};

use aardvark_terminal::{
    PtyTerminalSession, SessionEvent, ShellConfig, ShutdownStatus, TerminalSession, TerminalSize,
};

fn collect_until_exit(
    session: &mut impl TerminalSession<Error = aardvark_terminal::SessionError>,
) -> (Vec<u8>, u32) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut output = Vec::new();
    loop {
        match session.poll_event().unwrap() {
            Some(SessionEvent::Output(bytes)) => output.extend(bytes),
            Some(SessionEvent::Exited(status)) => return (output, status.exit_code()),
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            None => panic!(
                "PTY/ConPTY layer did not report PowerShell exit before deadline; output={:?}",
                String::from_utf8_lossy(&output)
            ),
        }
    }
}

#[test]
fn configured_powershell_supports_input_environment_cwd_resize_and_shutdown() {
    let directory = tempfile::tempdir().unwrap();
    let config = ShellConfig {
        executable: OsString::from("powershell.exe"),
        args: vec![
            OsString::from("-NoLogo"),
            OsString::from("-NoProfile"),
            OsString::from("-NonInteractive"),
            OsString::from("-Command"),
            OsString::from(
                "$line = [Console]::ReadLine(); Write-Output \"$line|$env:AARDVARK_TEST|$(Get-Location)\"",
            ),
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
    session.resize(TerminalSize::new(100, 40)).unwrap();
    session.try_send_input(b"aardvark-conpty\r\n").unwrap();

    let (output, exit_code) = collect_until_exit(&mut session);
    assert_eq!(exit_code, 0);
    let output = String::from_utf8_lossy(&output);
    assert!(output.contains("aardvark-conpty|configured|"));
    assert!(output.contains(&directory.path().display().to_string()));
    session.shutdown().unwrap();
    session.shutdown().unwrap();
}

#[test]
fn powershell_shutdown_is_initiated_without_waiting_for_process_cleanup() {
    let config = ShellConfig {
        executable: OsString::from("powershell.exe"),
        args: vec![
            OsString::from("-NoLogo"),
            OsString::from("-NoProfile"),
            OsString::from("-NonInteractive"),
            OsString::from("-Command"),
            OsString::from("Start-Sleep -Seconds 30"),
        ],
        ..ShellConfig::default()
    };
    let mut session = PtyTerminalSession::spawn(config, TerminalSize::new(80, 24)).unwrap();

    let started = Instant::now();
    session.shutdown().unwrap();
    assert!(started.elapsed() < Duration::from_millis(250));

    let (_, exit_code) = collect_until_exit(&mut session);
    assert_ne!(exit_code, 0);
}

#[test]
fn repeated_powershell_creation_releases_each_conpty_lifecycle() {
    for iteration in 0..8 {
        let marker = format!("conpty-{iteration}");
        let config = ShellConfig {
            executable: OsString::from("powershell.exe"),
            args: vec![
                OsString::from("-NoLogo"),
                OsString::from("-NoProfile"),
                OsString::from("-NonInteractive"),
                OsString::from("-Command"),
                OsString::from(format!("[Console]::Write('{marker}')")),
            ],
            ..ShellConfig::default()
        };
        let mut session = PtyTerminalSession::spawn(config, TerminalSize::new(40, 8))
            .unwrap_or_else(|error| {
                panic!("PTY/ConPTY layer failed to create shell iteration {iteration}: {error}")
            });

        let (output, exit_code) = collect_until_exit(&mut session);
        assert_eq!(
            exit_code,
            0,
            "PTY/ConPTY layer returned a failing status at iteration {iteration}; output={:?}",
            String::from_utf8_lossy(&output)
        );
        assert!(
            String::from_utf8_lossy(&output).contains(&marker),
            "PTY/ConPTY layer lost output at iteration {iteration}; output={:?}",
            String::from_utf8_lossy(&output)
        );
        assert_eq!(
            session
                .shutdown_timeout(Duration::from_secs(5))
                .unwrap_or_else(|error| panic!(
                    "PTY/ConPTY cleanup failed at iteration {iteration}: {error}"
                )),
            ShutdownStatus::Complete,
            "PTY/ConPTY cleanup timed out at iteration {iteration}"
        );
    }
}
