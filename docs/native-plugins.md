# Native plugin ABI v0

Aardvark native plugins are trusted, in-process code. They are not a sandbox
and can crash or compromise the host process. Libraries stay loaded until
process exit; hot unloading is not supported.

## Packaging and negotiation

Each plugin directory contains `plugin.toml`. The manifest declares a stable
plugin ID, plugin version, relative library name, supported ABI range,
interfaces, and capabilities. An extensionless library name is resolved to
`<name>.dll` on Windows, `lib<name>.dylib` on macOS, and `lib<name>.so` on
Linux. The host ABI revision must fall inside the manifest's inclusive
`abi.min..=abi.max` range. The runtime table may not claim capabilities absent
from the manifest.

ABI v0 exports `aardvark_plugin_entry_v0`. The canonical declarations are in
`sdk/include/aardvark_plugin_v0.h`. All structures begin with a byte size and
ABI revision. Tables are append-only: consumers read only fields covered by the
advertised size. Byte spans are borrowed for one call or callback, opaque
operation handles are plugin-owned, and no allocator ownership, Rust value,
future, exception, or panic crosses the ABI.

An accepted asynchronous operation gets a nonzero handle and produces zero or
more progress callbacks followed by exactly one completion callback. Callbacks
for one operation are serialized; progress may not begin after completion
begins. The host owns callback context through the return of completion, and
the context must be usable from the plugin's worker thread. Cancellation is
cooperative. The safe Rust SDK copies request data before returning, catches
panics at exported operation boundaries, gates retained reporters at
completion, and owns the cancellation/completion state.

Required callback and function-pointer slots use nullable C representations.
Consumers reject null required slots before calling them.

The v0 host table contains its header and zeroed reserved append-only space. It
grants no private filesystem, archive, UI, allocation, or operation-engine
access. Safe host calls into a plugin context are serialized, so plugins need
not make that context reentrant; plugins remain responsible for their own
worker-thread state and for obeying callback ordering.

## Archive plugin

The bundled archive plugin is loaded through the same ABI and manifest as any
third-party plugin. It browses, extracts, and creates ZIP, TAR, TAR.GZ, and 7z
archives. It does not mutate archives in place.

Archive extraction rejects absolute and parent-relative names, links, existing
symlink ancestors, unsupported entry types, corrupt streams, duplicate output
paths, excessive path depth, too many entries, oversized entries, excessive
total output, and extreme compression ratios where the container reports
compressed sizes. Creation rejects input symlinks and writes a temporary file
before publishing a new archive.

Encrypted archives are not supported in v0. ZIP and 7z names must be
representable as Unicode by their format libraries; creation reports
non-Unicode native names instead of silently changing them. Links are
intentionally rejected rather than materialized. Resource defaults are
defensive policy, not a sandbox against a malicious native plugin.
