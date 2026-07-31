# Release process and evidence

The `Release package candidates` workflow builds and tests the workspace on
Linux and Windows, compiles the host and all bundled providers in release mode,
assembles a platform-native archive, loads every packaged provider through the
real dynamic-library boundary, and emits a SHA-256 checksum. It is intentionally
manual while the first stable release remains evidence-gated.

The package scripts are also reproducible locally after a release build:

```sh
cargo build --release --locked \
  -p aardvark \
  -p aardvark-archive-plugin \
  -p aardvark-ftp-plugin \
  -p aardvark-smb-plugin
scripts/package-release.sh dist
```

On Windows, use
`scripts/package-release.ps1 -OutputDirectory dist` after the
equivalent Cargo build.

## Stable-release gate

Do not publish these candidates as a stable release or rename the ABI to v1
until all of the following evidence is attached to the release ticket:

- the full locked workspace gates pass on Linux and Windows;
- `aardvark --package-smoke-test` passes from cleanly extracted Linux and
  Windows packages on machines without a Rust development toolchain;
- archive, FTP/FTPS, and SMB bundled-provider matrices are complete on the
  supported targets;
- Linux PTY and Windows ConPTY native lifecycle scenarios pass;
- an upgrade rehearsal proves configuration and an ABI-compatible external
  plugin survive, and a rollback to the prior version still starts;
- installation, trust, crash, security, and compatibility documentation
  matches the bytes in the candidate.

At present the repository freezes ABI v0 for development and compatibility
testing. ABI v1 has not been assigned or declared stable. In particular, the
real SMB qualification gaps documented in
[SMB2/3 qualification](smb-qualification.md) and any outstanding Windows
ConPTY evidence are stable-release blockers, not documentation exceptions.

## Crash evidence

Package verification attributes load and negotiation failures to a plugin ID.
Normal provider operation failures retain the provider and operation in their
error chain. Native code still executes in-process: an access violation,
segmentation fault, abort, or process-terminating foreign exception can bypass
Rust error handling and the terminal restore guard. Capture the operating
system crash record (Windows Error Reporting/Event Viewer, or a Linux core
dump/journal entry), the package checksum, platform version, and installed
plugin manifests.

The host cannot safely recover from such a native crash. It durably records
each exact library-load, entry-point, cancellation, and shutdown boundary
before entering foreign code, and keeps an `operation-active` context for an
accepted asynchronous operation until completion. On the next start it
discovers only sessions whose operating-system lock was released by process
death and reports the manifest plugin ID plus active context. A report is
acknowledged only after its diagnostic is emitted, so a restart at the recovery
edge may repeat a diagnostic but cannot silently consume it.

An `operation-active` report is correlation, not proof that the plugin caused
the process death: unrelated host failure while an operation is pending
produces the same context. Failed or malformed operation acceptance clears the
context. Marker-free sessions (for example a host that died elsewhere during
startup) do not name a plugin.

Linux subprocess crash injection proves entry-point attribution across restart,
asynchronous worker correlation, recovery-before-ack durability, and both
unrelated-startup and unrelated-host-death controls. Equivalent crash injection
and diagnostic validation on Windows remains a stable-release gate. Until that
evidence and the other gates are satisfied, third-party native plugins remain
trusted experimental extensions.
