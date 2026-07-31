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

The application discovers packaged plugins in a `plugins` directory beside
the executable. `AARDVARK_PLUGIN_DIR` overrides that root for development and
custom packaging.

## Compatibility policy

ABI v0 is frozen for development and bundled-provider qualification. It is not
the promised stable ABI v1. The host and plugin compatibility matrix is:

| Host package | Plugin manifest range | Result |
| --- | --- | --- |
| Aardvark 0.1.x (ABI 0) | `min = 0`, `max >= 0` | Negotiated when the runtime table and declared capabilities also validate |
| Aardvark 0.1.x (ABI 0) | Range excludes ABI 0 | Rejected before the entry point is called |
| Future ABI 1 host | v0-only plugin (`min = 0`, `max = 0`) | Not promised; the host must explicitly retain a v0 loader for this to work |
| Future ABI 1 host | v1 plugin | Not defined until ABI v1 is frozen |

The bundled archive, FTP, and SMB plugin manifests currently declare exactly
`min = 0`, `max = 0`. Their package version is kept in step with the 0.1.0
host, but compatibility is decided by the ABI range and negotiated tables, not
by comparing semantic versions. A plugin must not widen its ABI range unless
it has actually been tested against every claimed revision.

Function tables are append-only within a frozen ABI revision. Existing fields,
numeric values, payload schemas, ownership rules, and symbols in
`abi-v0.schema` must not be changed. A breaking contract requires a new entry
point and ABI revision. ABI v1 will be assigned only after the release gates in
[Release process and evidence](releasing.md) are complete.

ABI v0 exports `aardvark_plugin_entry_v0`. The stable C declarations are in
`sdk/include/aardvark_plugin_v0.h`. That header and the Rust ABI metadata are
generated from the frozen `crates/plugin-api/abi-v0.schema`; a parity test
rejects hand-edited or stale artifacts. The same schema declares table fields
and slots in order; generated assertions verify every Rust field offset, size,
and alignment against the layouts used to emit C. All structures begin with a
byte size and ABI revision. Tables are append-only: consumers read only fields
covered by the advertised size. Byte spans are borrowed for one call or
callback, opaque operation handles are plugin-owned, and no allocator
ownership, Rust value, future, exception, or panic crosses the ABI.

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

## Trust and crash implications

Install native plugins only from publishers you trust as fully as Aardvark
itself. Loading a library can execute arbitrary code before ABI negotiation.
The manifest cannot restrict filesystem, network, process, credential, or
memory access.

Manifest, dynamic-library, entry-point, ABI, runtime-ID, and capability
failures are ordinary errors. Package verification and startup diagnostics
attribute them to the manifest plugin ID. Operation failures retain the
provider and operation in their error chain. A native access violation,
segmentation fault, abort, or foreign exception can terminate the whole
process before Rust can report an error or restore the terminal. Aardvark
cannot safely continue after memory corruption and does not sandbox or
automatically restart a native provider. See
[Release process and evidence](releasing.md) for the crash evidence required
before a stable release.

Before each native library-load, entry-point, cancellation, or shutdown call,
the host durably records the manifest plugin ID and exact boundary. Accepted
asynchronous work retains an `operation-active` context until its completion
callback. A normal return or completion clears that record before host-side
cleanup. If the process dies while a context is active, the next host start
reports the stale record and acknowledges it only after emitting the
diagnostic. `operation-active` is correlation, not proof of plugin fault,
because an unrelated host failure can occur while plugin work is pending.
Operating-system session locks keep concurrently running hosts from diagnosing
one another, and a startup death outside a native context names no plugin.

## Typed Rust translation

`aardvark-plugin-sdk::typed` is the Rust authoring interface. It provides owned
Location requests (connect, browse, download, upload, rename, and delete) and
archive requests (browse, extract, and create), with matching typed results.
Location implementations implement `TypedLocationPlugin` and export through
`AbiAdapter::export_typed_location`; archive implementations use
`TypedArchivePlugin` and `AbiAdapter::export_typed_archive`.

The stable ABI adapter translates before invoking implementation code.
Operation numbers, payload versions, positional fields, validation, and
native-path encoding stay inside that deep module; plugin implementations do
not receive them. The SDK intentionally exposes no raw Rust authoring
interface or field codec. Authors needing another systems language implement
the stable C header directly.

The schema-driven translation validates each declared field type before
constructing typed requests and preserves all frozen v0 bytes. Built-in payloads
are limited to 16 MiB. Malformed data returns `INVALID_ARGUMENT`, unknown
operations and payload versions return `UNSUPPORTED`, and oversized payloads
return `RESOURCE_LIMIT`, with stable diagnostics from the translation error.
Golden round-trip and malformed-payload tests cover every frozen v0 operation.

Typed paths are `PathBuf` values. Translation uses native path bytes on Unix
and little-endian native UTF-16 code units on Windows, so it never requires a
local path to be UTF-8. Remote FTP paths and protocol fields remain UTF-8 and
retain the command-delimiter validation described below.

The bundled FTP plugin's security model, timeouts, retry rules, cleanup, and
path encoding are documented in [FTP and explicit FTPS locations](ftp-ftps.md).
The bundled SMB plugin's evidence-gated security and interoperability status is
documented in [SMB2/3 qualification](smb-qualification.md).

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

## FTP location plugin

The bundled FTP plugin is another ordinary Location ABI consumer and
receives no privileged host services. It supports FTP and explicit FTPS
(`AUTH TLS`), passive and active data connections, browsing, streaming upload
and download, rename, and file or directory deletion. Its implementation
receives typed Location requests and returns typed Location results; it does
not interpret ABI operation numbers, payload versions, positional fields, or
native-path bytes.

Plain FTP is reported as **UNENCRYPTED** because its credentials and content
are visible to the network. FTPS validates the server certificate and hostname
against the platform-independent Mozilla root set by default. There is no
certificate-validation bypass.

Location payload v0 uses length-prefixed fields. Every request begins with
`host`, decimal `port`, `ftp` or `ftps`, `passive` or `active`, `username`,
`password`, and an optional DER-encoded additional trust root (empty for the
default roots). Connect has no further fields; browse adds a remote path; download
adds a remote path and native local path; upload adds a native local path and
remote path; rename adds old and new remote paths; delete adds a remote path
and `file` or `directory`. Remote paths reject NUL, carriage return, and line
feed to prevent command injection. Credentials are zeroed when a request
finishes and are never included in errors or debug output.

`location.v0` is frozen: its browse result remains a list of raw server lines,
and its request and result bytes are covered by fixtures. `location.v1` is an
additive interface over the same C ABI and operation number. Only browse uses
payload version 1; its result is a sequence of `(UTF-8 name, kind byte, u64
size)` triples. Kind values are file, directory, symlink, and other. Plugins
may advertise both versions, and the host prefers v1 while retaining the v0
decoder for existing compiled plugins. The bundled FTP provider uses MLSD
facts when the server advertises MLST/MLSD through FEAT, otherwise it parses
the server's LIST dialect. A malformed entry fails the whole browse with
`CORRUPT_DATA`; it is never silently omitted.

Transfers use a fixed 64 KiB buffer. Downloads are written to a unique sibling
partial file, synced, and renamed into place; the destination must not already
exist. Uploads use a unique remote sibling name and are published with FTP
rename. Cancellation or an interrupted transfer aborts the data command and
best-effort deletes the partial. Retrying the operation starts from byte zero.
TCP establishment is retried once, but authentication, TLS negotiation, and
mutations are never automatically replayed. Each operation establishes a new
session, so retrying after a dropped session has explicit reconnect semantics.
