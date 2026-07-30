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

The host cannot safely recover from such a native crash and currently cannot
guarantee the responsible plugin ID when multiple native plugins are loaded.
A stable release therefore requires crash-injection evidence and an
attribution design validated on both supported operating systems. Until that
gate is satisfied, third-party native plugins remain trusted experimental
extensions.
