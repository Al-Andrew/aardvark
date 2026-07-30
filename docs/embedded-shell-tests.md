# Embedded-shell integration tests

Aardvark exercises the embedded shell on both Linux PTYs and Windows ConPTY in
the normal CI matrix. The scenarios use real child processes; they do not
require an interactive desktop or a network service.

## Scenario matrix

| Behavior | Linux | Windows | Test layer |
| --- | --- | --- | --- |
| Resize and terminal reflow | `/bin/sh` pipeline fixture | PowerShell pipeline fixture | PTY/ConPTY + emulator |
| Alternate screen | `/bin/sh` pipeline fixture | PowerShell pipeline fixture | Emulator |
| Wide Unicode cells | `界` and its spacer cell | `界` and its spacer cell | Emulator |
| Bracketed paste | Production keymap encoding | Production keymap encoding | Input + emulator modes |
| Cursor visibility and shape | Visible bar cursor | Visible bar cursor | Emulator + renderer |
| Failed child/session continuity | Git failure and successful follow-up routed through `/bin/sh`; shell PID remains stable | Git failure and successful follow-up routed through PowerShell; shell PID remains stable | Native PTY/ConPTY + composition + emulator + production input + application state + renderer |
| Configured-shell exit | Status `23` reaches composition and renderer without a panic | Status `23` reaches composition and renderer without a panic | Native PTY/ConPTY + composition + application renderer |
| Clean child exit | Status `0` reaches the composition | Status `0` reaches the composition | PTY/ConPTY + composition |
| Forced child exit | Child terminates itself with `SIGKILL` | A sleeping child is terminated during shutdown | PTY/ConPTY lifecycle |
| Repeated shell creation | Eight PTY lifecycles | Eight ConPTY lifecycles | PTY/ConPTY lifecycle |
| Nonblocking shutdown | Fake blocking lifecycle | Sleeping PowerShell child | Lifecycle + ConPTY regression |

The Windows shutdown scenario specifically protects against ConPTY cleanup
regressions: initiating shutdown must return promptly even when closing ConPTY
handles and waiting for the child take longer. A bounded cleanup assertion then
verifies that the lifecycle eventually completes.

## Running the scenarios

Run the platform-native suite:

```sh
cargo test -p aardvark-terminal --test pty_session
cargo test -p aardvark-terminal --test windows_conpty
cargo test -p aardvark --test terminal_pipeline
```

`pty_session` is compiled and run on Unix, while `windows_conpty` is compiled
and run on Windows. `terminal_pipeline` selects the native `/bin/sh` or
PowerShell fixture. The workspace CI runs all applicable tests on
`ubuntu-latest` and `windows-latest`.

The platform session tests verify the native adapter boundary directly,
including the stable configured-shell PID around a failed Git child. The
application pipeline repeats the failure through `ShellComposition`,
`TerminalStateEngine`, production `Keymap` routing, `ApplicationState`, and the
Ratatui renderer. It then exercises panel focus, shell-management commands,
quit routing, and a successful follow-up command. Configured-shell exit is a
separate lifecycle scenario at both layers; it is not treated as child-command
failure recovery.

## Reading failures

Assertions identify the boundary under test:

- **terminal layer** means child bytes reached the terminal-state engine, but
  parsing, mode tracking, Unicode width, input encoding, or rendering differed;
- **PTY layer** or **PTY/ConPTY layer** means the child could not be created,
  resized, read, written, terminated, or reaped;
- failure messages include the scenario, shell status, dimensions, terminal
  modes, cursor state, captured output, and loop iteration where applicable.

Set `RUST_BACKTRACE=1` when reproducing CI failures. Start with the named layer,
then run its focused test before the full workspace suite.
