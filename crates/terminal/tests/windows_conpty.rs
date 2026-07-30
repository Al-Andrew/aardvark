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
        match session.poll_event().unwrap_or_else(|error| {
            panic!(
                "PTY/ConPTY layer failed while polling for PowerShell exit; output={:?}, \
                 error={error}",
                String::from_utf8_lossy(&output)
            )
        }) {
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

fn collect_until_output(
    session: &mut impl TerminalSession<Error = aardvark_terminal::SessionError>,
    expected: &str,
) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut output = Vec::new();
    loop {
        match session.poll_event().unwrap_or_else(|error| {
            panic!(
                "PTY/ConPTY layer failed while polling for {expected:?} at the configured \
                 PowerShell boundary; output={:?}, error={error}",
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
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            None => panic!(
                "PTY/ConPTY layer did not produce {expected:?} before deadline; output={:?}",
                String::from_utf8_lossy(&output)
            ),
        }
    }
}

#[test]
fn failed_child_command_keeps_the_same_configured_powershell_usable() {
    let config = ShellConfig {
        executable: OsString::from("powershell.exe"),
        args: vec![
            OsString::from("-NoLogo"),
            OsString::from("-NoProfile"),
            OsString::from("-NonInteractive"),
        ],
        environment: [(OsString::from("LC_ALL"), OsString::from("C"))]
            .into_iter()
            .collect(),
        ..ShellConfig::default()
    };
    let mut session = PtyTerminalSession::spawn(config, TerminalSize::new(100, 30))
        .expect("PTY/ConPTY layer failed to spawn configured PowerShell");

    session
        .try_send_input(b"Write-Output (\"shell-\" + \"before:\" + $PID)\r\n")
        .expect("PTY/ConPTY layer rejected initial PowerShell PID command at size 100x30");
    let before = collect_until_output(&mut session, "shell-before:");

    session
        .try_send_input(b"git tatu; Write-Output (\"child-\" + \"status:\" + $LASTEXITCODE)\r\n")
        .expect("PTY/ConPTY layer rejected Git failure command at size 100x30");
    let failure = collect_until_output(&mut session, "child-status:");
    let failure_text = String::from_utf8_lossy(&failure);
    assert!(
        failure_text.contains("git: 'tatu' is not a git command"),
        "PTY/ConPTY layer did not capture Git's invalid-subcommand failure at size 100x30; \
         output={:?}",
        failure_text
    );
    let child_status = failure_text
        .split("child-status:")
        .nth(1)
        .and_then(|text| text.lines().next())
        .map(str::trim)
        .unwrap_or_else(|| {
            panic!(
                "PTY/ConPTY layer did not expose the failed child status at size 100x30; \
                 output={failure_text:?}"
            )
        });
    assert_ne!(
        child_status, "0",
        "PTY/ConPTY layer reported the invalid Git child as successful at size 100x30; \
         child_status={child_status:?}, output={failure_text:?}"
    );

    session
        .try_send_input(b"Write-Output (\"shell-\" + \"after:\" + $PID)\r\n")
        .expect("PTY/ConPTY layer rejected follow-up PowerShell PID command at size 100x30");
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
                "PTY/ConPTY layer did not expose the initial PowerShell PID at size 100x30; \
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
                "PTY/ConPTY layer did not expose the follow-up PowerShell PID at size 100x30; \
                 output={after:?}"
            )
        });
    assert_eq!(
        after_pid, before_pid,
        "PTY/ConPTY layer replaced configured PowerShell after a failed child at size 100x30; \
         before_pid={before_pid:?}, after_pid={after_pid:?}, \
         before_output={before:?}, after_output={after:?}"
    );
}

#[test]
fn configured_powershell_exit_is_reported_as_a_lifecycle_event() {
    let config = ShellConfig {
        executable: OsString::from("powershell.exe"),
        args: vec![
            OsString::from("-NoLogo"),
            OsString::from("-NoProfile"),
            OsString::from("-NonInteractive"),
        ],
        ..ShellConfig::default()
    };
    let mut session = PtyTerminalSession::spawn(config, TerminalSize::new(80, 24))
        .expect("PTY/ConPTY layer failed to spawn configured PowerShell");

    session
        .try_send_input(b"exit 23\r\n")
        .expect("PTY/ConPTY layer rejected configured PowerShell exit command at size 80x24");
    let (output, exit_code) = collect_until_exit(&mut session);

    assert_eq!(
        exit_code,
        23,
        "PTY/ConPTY layer reported the wrong configured PowerShell lifecycle status at size \
         80x24; actual_status={exit_code}, output={:?}",
        String::from_utf8_lossy(&output)
    );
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
