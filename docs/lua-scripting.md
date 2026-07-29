# Lua scripting

Aardvark embeds Lua 5.4 for automation. Each script runs in its own isolated
state. Scripts can inspect immutable panel snapshots and ask the host to perform
operations, but cannot access provider handles or mutate application state.

## Configuration and lifecycle

List script files and bind their commands in `config.toml`:

```toml
scripts = ["/home/me/.config/aardvark/copy-selected.lua"]

[[keymap.bindings]]
key = "ctrl+l"
command = "script.copy-selected"
```

The composition root loads each configured script once and accepts `script.*`
commands in the ordinary keymap. A malformed, unreadable, colliding, or
oversized configured script is disabled with a diagnostic while the remaining
scripts and application startup continue.
Invoking a command queues a coroutine. Call `tick()` from the application loop;
each call resumes at most one coroutine and returns typed `HostRequest` values.
Validate a file operation's source and destination generations against the
current panels before turning its one-based entry indices into host-owned entry
IDs. A mismatch is a stale request and must be rejected.

Send application events with `emit`. `cancel(TaskId)` deterministically removes
a queued, yielded, or prompt-waiting callback. Reloading a script cancels all
of its old tasks and prompts before installing the new state. Runtime errors,
instruction/time exhaustion, memory
exhaustion, queue overflow, and excessive host requests disable only the
offending script. Diagnostics are available from `take_diagnostics()`.

## Interface

- `aardvark.register_command(name, callback)` registers a globally unique command;
  names must use the reserved `script.` prefix and cannot collide with host commands.
- `aardvark.on(event_name, callback)` registers an ordered event callback.
- `aardvark.module(name)` loads a host-reviewed module registered before any
  scripts. Modules are cached separately inside each isolated script state.
- `aardvark.panel("left" | "right")` returns a read-only snapshot with
  `generation`, `location`, `cursor`, and `entries`. Entries contain `name`,
  `kind`, and `selected`.
- `aardvark.start_operation("copy" | "move", source, destination, indices)`
  emits a validated file-operation request. Indices refer to the snapshot and
  cannot spoof provider identities.
- `aardvark.prompt(message)` emits a host-owned prompt correlated with its
  request, task, and script, then yields until the host supplies a typed
  response. The TUI supports bounded yes/no responses and cancellation.
- `aardvark.progress(label, completed, total)` emits a progress update.
- `aardvark.yield()` yields until a later host tick.

See `crates/scripting/examples/copy-selected.lua`.

## Default sandbox

No general-purpose Lua standard libraries are exposed. In particular, scripts
cannot construct or resume nested coroutines, compile dynamic source, or call
uninterruptible string/table helpers. The host supplies only its hooked
`aardvark.yield()` primitive and may add bounded, source-only modules with
`Runtime::add_module`.
`package`, `require`, `package.loadlib`, `io`, `os`, `debug`, process execution,
filesystem access, network access, and native module loading are absent. The
sandbox also removes `print` and `warn`; scripts report through host-owned
progress and diagnostics so they cannot write escape sequences into the TUI.
The sandbox is defense in depth against accidental scripts, not a security boundary
against hostile native code or defects in Lua itself.

The default per-script Lua memory limit is 8 MiB. Script and module source,
snapshot entries and bytes, operation entries, labels, prompts, callback
instruction/time, registrations, pending callbacks, and emitted request counts
are also bounded. Snapshot data is shared by queued handlers rather than
deep-cloned per task. Hosts may select tighter limits using `Limits`.
