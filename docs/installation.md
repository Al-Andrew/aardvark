# Installing packaged Aardvark builds

Release-candidate artifacts are self-contained: they include the `aardvark`
executable, the archive, FTP, and experimental SMB native providers, their
manifests, and the plugin C header. Rust and Cargo are not required on the
target machine.

## Linux

1. Verify the adjacent `.sha256` file with `sha256sum -c`.
2. Extract the `.tar.gz` into a new, versioned directory.
3. Run `./aardvark --package-smoke-test` from that directory.
4. Run `./aardvark` in a terminal.

The Linux package targets x86-64 glibc systems. It is not a distribution
package and does not install desktop entries or shell completions.

## Windows

1. Verify the adjacent `.sha256` file with
   `Get-FileHash -Algorithm SHA256`.
2. Extract the ZIP into a new, versioned directory.
3. Run `.\aardvark.exe --package-smoke-test` from PowerShell.
4. Run `.\aardvark.exe` in Windows Terminal.

The Windows package targets 64-bit Windows with the MSVC runtime.

The package smoke test loads and negotiates every bundled dynamic library. It
reports the plugin ID when a manifest, library, entry point, ABI range, runtime
ID, or capability declaration is incompatible.

## Upgrades and user data

Do not extract a new version over an old installation. Extract it into a new
directory, run the package smoke test, and then switch launchers or shortcuts.
This makes rollback a directory switch and prevents old bundled libraries from
being mixed with new manifests.

User configuration is not stored in the installation:

- Linux: `$XDG_CONFIG_HOME/aardvark/config.toml`, or
  `$HOME/.config/aardvark/config.toml`;
- Windows: `%APPDATA%\aardvark\config.toml`.

Consequently, installing or removing a package does not replace configuration
or configured Lua scripts. Paths in `config.toml` must continue to point to
files that exist after the upgrade.

Custom native plugins can live outside the package. Set
`AARDVARK_PLUGIN_DIR` to that directory before launching Aardvark. The override
replaces, rather than augments, bundled discovery; copy every provider you need
into the override directory. Run `--package-smoke-test` with the same
environment before launching interactively. Only plugins accepted by the
compatibility policy in [Native plugins](native-plugins.md) are expected to
survive an upgrade.

Release operators can reproduce the Linux upgrade check with
`scripts/rehearse-linux-upgrade.sh`: it launches distinct old and new package
directories in old, new, old order against one compatible external-plugin
directory and verifies the isolated configuration file remains byte-for-byte
unchanged. It validates generated release metadata and rejects byte-identical
old/new executables. The repository test covers the harness behavior only; a
real prior-release → proposed-release → prior-release run and a Windows
equivalent are still required before a stable release.

## Release status

These artifacts are package candidates, not a declaration that native ABI v1
is stable. Stable v1 remains blocked on the bundled-provider and real-platform
qualification listed in [Release process and evidence](releasing.md).
