# Aardvark Product and Architecture Plan

## Product shape

Aardvark is a native Rust TUI for Linux and Windows. It combines two file panels with a collapsible, resizable shell pane. Local directories, remote locations, and archives use the same navigation and file-operation model.

### Initial goals

- Ship as a native binary for Linux and Windows.
- Keep two independently navigable panels visible during normal use.
- Run the user's configured shell in an embedded terminal beside the panels.
- Support local files, FTP/FTPS, SMB2/3, and common archive formats.
- Configure shortcuts, colors, shell, and behavior in TOML.
- Extend commands and host behavior with Lua 5.4.
- Extend locations, archives, previews, and commands through a versioned DLL/SO interface.
- Keep long-running work cancellable and keep the TUI responsive.

### Initial non-goals

- macOS packaging, while avoiding design choices that prevent it later.
- Arbitrary plugin-defined widgets or layout.
- Treating native plugins as sandboxed or untrusted code.
- Editing entries in place inside archives.
- Automatically synchronizing shell and panel working directories.
- Implementing a shell language.
- A plugin marketplace, hot unloading, or dependency resolver.

## Architecture

```mermaid
flowchart TD
    Input[TerminalInput] --> App[Application]
    App --> Panels[PanelModel]
    App --> Operations[OperationEngine]
    App --> Shell[TerminalSession]
    App --> Commands[CommandRegistry]
    App --> Tui[TuiRenderer]
    Panels --> Locations[LocationEngine]
    Operations --> Locations
    Locations --> Local[LocalAdapter]
    Locations --> Plugins[NativePluginHost]
    Plugins --> Ftp[FtpPlugin]
    Plugins --> Smb[SmbPlugin]
    Plugins --> Archive[ArchivePlugin]
    Commands --> Lua[LuaRuntime]
    Shell --> Pty[PtyOrConPty]
    Pty --> Emulator[TerminalStateEngine]
    Emulator --> Tui
```

The application owns navigation, focus, command dispatch, job state, and rendering. Complicated behavior sits behind a few deliberate seams so the same interfaces serve production adapters and tests.

## Module seams

### Application

The application accepts input and completion events, updates state, and requests effects from other modules. It does not perform network, filesystem, plugin, or PTY I/O directly. Tests drive the same event interface used by the TUI.

### Location engine

The location engine is the only interface through which panels and file operations browse or mutate content. A location session exposes:

- Canonical identity and display metadata.
- Listing, metadata lookup, and bounded or streaming reads.
- Optional write, create, rename, delete, and server-side copy capabilities.
- Opaque entry identifiers in addition to display names.
- Structured errors, cancellation, progress, and credential requests.

Capabilities are negotiated per session rather than assumed from the provider type. Paths and entry identities must not be modeled as UTF-8 strings alone: Unix permits arbitrary path bytes, while Windows has native path and UNC semantics.

Local files are implemented inside the core. FTP, SMB, and archives are adapters loaded through the native plugin interface. An archive adapter opens a host-provided stream and exposes its contents as a location. The first archive release supports browsing, extraction, and archive creation, but not in-place mutation.

### Operation engine

The operation engine owns cross-location copy, move, rename, create, delete, extraction, and archive creation. It hides:

- Streaming and bounded buffering.
- Cancellation and progress aggregation.
- Conflict policy and user prompts.
- Temporary files and atomic replacement where supported.
- Provider capability differences.
- Cleanup after partial failure.

Cross-provider move is copy followed by deletion only after the copy completes successfully. Destructive behavior and retry semantics require explicit integration tests.

### Panel model

The panel model owns location history, cursor and selection, sorting, filtering, and pending navigation state. It depends on the location engine but not on concrete providers or terminal rendering.

### Terminal session

The terminal session starts the configured shell under a Unix PTY or Windows ConPTY and feeds its output into a terminal-state engine. The TUI renders the resulting cell grid. The shell and active panel keep independent working directories; an explicit command can open or synchronize a shell to a local panel location.

The host owns focus and reserves configurable global commands. Other keyboard, mouse, paste, and resize events are encoded for the child shell.

### Native plugin host

Native plugins are trusted in-process code. The public contract is a small C ABI, not Rust's ABI:

- One versioned entry symbol and append-only function tables.
- Fixed-width integers, explicit-length byte spans, opaque handles, and stable status codes.
- No Rust or C++ objects, futures, exceptions, unwinding, or allocator ownership crossing the interface.
- Asynchronous operations represented by handles, cooperative cancellation, and exactly one completion callback.
- Libraries remain loaded until process exit.
- `plugin.toml` declares identity, compatibility range, interfaces, and capabilities before loading.

The first interfaces cover commands, locations, archives, previews, events, and host-owned prompts and progress. Bundled FTP, SMB, and archive plugins use exactly the same ABI and loader as third-party plugins. A safe Rust SDK wraps the C contract and catches panics at every exported boundary.

The ABI stays pre-1.0 until all bundled plugins exercise listing, streaming, mutation, cancellation, authentication, progress, and error reporting in realistic interoperability tests.

### Lua runtime

Lua 5.4 supports commands, events, configuration helpers, and host file operations through safe userdata and coroutines. Scripts do not implement location providers initially. The runtime supplies controlled modules, protected calls, cancellation hooks, and memory/instruction limits. Removing standard libraries reduces accidents but is not presented as a security boundary.

### Configuration

Serde-backed TOML stores user settings, keymaps, and themes in platform-appropriate configuration directories. Commands use stable names so defaults, user overrides, and plugin commands share one keymap mechanism. Parsing produces actionable diagnostics and rejects ambiguous duplicate bindings.

## Proposed workspace

```text
/
├── Cargo.toml
├── CONTEXT.md
├── crates/
│   ├── aardvark/          # executable and composition root
│   ├── core/              # application, panels, locations, operations
│   ├── tui/               # input translation and Ratatui rendering
│   ├── terminal/          # PTY/ConPTY and terminal-state adapter
│   ├── plugin-api/        # C ABI declarations and generated header checks
│   ├── plugin-host/       # discovery, loading, negotiation, and dispatch
│   ├── plugin-sdk/        # safe Rust plugin authoring interface
│   ├── scripting/         # Lua host interface
│   └── config/            # TOML schema, loading, and diagnostics
├── plugins/
│   ├── archive/
│   ├── ftp/
│   └── smb/
├── sdk/
│   ├── include/           # canonical C header
│   └── examples/
└── docs/
    └── adr/
```

Crate boundaries may be combined until their seams carry real variation. The public C ABI remains isolated even if internal crates are reorganized.

## Initial technology choices

These are dependency candidates, not additions to the compatibility contract:

- Ratatui and Crossterm for TUI rendering and input.
- `portable-pty` for Unix PTY and Windows ConPTY.
- `alacritty_terminal` behind an internal adapter for terminal state.
- Tokio for asynchronous orchestration, with blocking I/O isolated from the render loop.
- `suppaftp` with Rustls for FTP and FTPS.
- `smb2` for portable SMB2/3, subject to extensive interoperability testing because the crate is young.
- `compress-tools` and libarchive for broad archive support.
- `libloading` for native plugin discovery.
- `mlua` with vendored Lua 5.4.
- Serde, TOML, and `directories` for configuration.

`libghostty-vt` can be reconsidered after its public interface is versioned. The full Ghostty embedding and graphical rendering layers are not required by a TUI.

## Delivery milestones

### M0 — Workspace and quality gates

- Establish the Cargo workspace, formatting, linting, unit-test, and Linux/Windows CI jobs.
- Define error-reporting and logging conventions.
- Add small fake location and terminal adapters for deterministic tests.

Acceptance:

- A minimal native binary builds and tests on Linux and Windows.
- CI checks formatting, Clippy, tests, and dependency licenses.
- Core tests do not require a real terminal or network service.

### M1 — Local dual-panel navigator

- Implement application state, two panels, local locations, navigation, selection, sorting, and command dispatch.
- Add TOML configuration, themes, and configurable shortcuts.

Acceptance:

- Both panels navigate independently without blocking input.
- Unicode names and platform-native path edge cases have tests.
- Invalid configuration reports the file and offending setting.
- Every built-in interaction is addressable by a named command.

### M2 — Embedded shell

- Add the resizable shell pane, PTY/ConPTY process lifecycle, terminal-state adapter, and focus routing.
- Support shell selection, environment, initial directory, resize, clipboard, paste, and clean shutdown.

Acceptance:

- Bash or another configured POSIX shell works on Linux; PowerShell works on Windows.
- Full-screen child TUIs, resize, alternate screen, Unicode, paste, and cursor rendering pass integration scenarios.
- Maximizing or collapsing the shell does not lose the session.
- A local panel can explicitly open or synchronize a shell to its directory.

### M3 — File-operation engine

- Add streaming copy, move, rename, create, delete, conflict prompts, progress, and cancellation.
- Exercise operations first with local and fake locations.

Acceptance:

- Large transfers use bounded memory and leave the TUI responsive.
- Cancellation and partial failures have deterministic cleanup tests.
- Cross-location moves never delete the source before a verified copy.
- Destructive operations require clear confirmation according to configuration.

### M4 — Native ABI and archive plugin

- Define ABI v0, manifest discovery, capability negotiation, asynchronous operations, and the safe Rust SDK.
- Ship archive browsing, extraction, and creation through the plugin interface.
- Add ABI layout snapshots, malformed-plugin tests, and a conformance host.

Acceptance:

- The archive plugin has no privileged internal interface.
- ZIP, TAR, TAR.GZ, and 7z scenarios cover normal and hostile archives.
- Traversal, symlink escape, decompression-bomb limits, cancellation, and corrupt input are tested.
- An older sample plugin loads under a newer compatible host.

### M5 — FTP plugin

- Add FTP and explicit FTPS locations, credentials, passive/active behavior, mutations, and transfers.

Acceptance:

- Browse, upload, download, rename, delete, reconnect, cancel, and credential-failure scenarios pass against at least two server implementations.
- Plain FTP is clearly identified as unencrypted.
- Interrupted transfers have defined cleanup and retry behavior.

### M6 — SMB plugin

- Add SMB2/3 locations, authentication, share browsing, mutations, and transfers.
- Build an interoperability matrix for Windows Server, Samba, representative NAS devices, and domain environments.

Acceptance:

- Browse, upload, download, rename, delete, reconnect, cancel, and large-file scenarios pass on Linux and Windows.
- Signing, encryption, authentication failure, and unsupported server capabilities are surfaced accurately.
- Gaps in the young Rust SMB implementation are documented before calling support stable.

### M7 — Lua scripting

- Add script loading, commands, events, coroutines, host operations, resource limits, and diagnostics.
- Publish examples and script interface documentation.

Acceptance:

- Scripts can register commands, inspect panels, start cancellable file operations, prompt through the host, and report progress.
- A failing or resource-exhausting script is disabled without corrupting application state.
- Native library loading and unrestricted standard-library access are unavailable by default.

### M8 — Compatibility and first release

- Freeze native ABI v1 only after bundled providers validate it.
- Complete crash attribution, diagnostics bundles, packaging, upgrade tests, and user/plugin documentation.

Acceptance:

- Supported Linux packages and Windows installers run without a development toolchain.
- Configuration and compatible plugins survive upgrades.
- Old-host/new-plugin and new-host/old-plugin compatibility matrices match the documented policy.
- Known native-plugin trust and crash implications are explicit to users.
