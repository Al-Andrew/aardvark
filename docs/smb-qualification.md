# SMB2/3 qualification

The bundled `org.aardvark.smb` location plugin is **experimental**. It uses the
pure-Rust `smb2` 0.13 client and has no native-library or external-command
runtime dependency. The provider remains evidence-gated while that young stack
completes the interoperability matrix below.

## Connection contract

The native `location.v0` connection fields predate the SMB provider:

- `host` is `server/share` (UNC `\\server\share` is accepted).
- `port` is normally 445.
- username may be `DOMAIN/user`; credentials remain inside the process and are
  redacted from provider diagnostics.
- `Security::Plain` means **SMB signing required**, not an unprotected session.
- `Security::ExplicitTls` means **SMB encryption required**. SMB does not use
  TLS; this slot is retained solely for ABI v0 compatibility.
- `DataMode::Passive` is the ABI v0 placeholder accepted by SMB.
  `DataMode::Active` is FTP-specific and is rejected as unsupported.
- custom TLS trust roots and Kerberos credential-cache selection are rejected
  as unsupported.

Every operation establishes a new authenticated session. A failed initial
connection/share handshake is retried once before any operation is issued.
Established operations are never replayed because a mutation's remote outcome
may be ambiguous after transport loss. The `smb2` crate's currently inert
`auto_reconnect` switch is explicitly disabled. Uploads and downloads use
uniquely named partial files and publish only after the transfer succeeds. Cancellation is
checked between streaming chunks and attempts to remove the known local or
remote partial file. Signing and encryption are verified from the client's
combined negotiated session and share diagnostics; a server that cannot meet
the selected policy is reported as unsupported. Authentication failures are
classified without echoing credentials.

The application connects this provider through
`load_native_smb_location_runtime`, the same manifest discovery and
`LocationRuntime` registration seam used by the bundled FTP provider.

## Qualification matrix

| Environment | Linux host | Windows host | Result |
| --- | --- | --- | --- |
| Samba 4.24 | Passed live on 4.24.4 | Cross-compiles; runtime pending | Signing-required fixture; positive encryption still pending |
| Windows Server | Pending | Pending | No endpoint available |
| Synology/QNAP representative NAS | Pending | Pending | No endpoint available |
| AD domain / Kerberos | Pending | Pending | NTLM-style credential path only |

Stable support requires the following matrix to pass on Linux and Windows:

1. browse, upload, download, rename, file and directory delete;
2. disconnect/reconnect and authentication failure;
3. cancellation during upload and download with no `.aardvark-*.partial`
   artifact;
4. files larger than 4 GiB and paths containing spaces/non-ASCII characters;
5. signing-required and encryption-required servers, plus a server that cannot
   meet each policy;
6. current Windows Server, two Samba releases, representative Synology/QNAP
   firmware, and both local-account and AD-domain authentication.

## Known gaps

- ABI v0 cannot express Kerberos, a domain separate from the username, signing
  as optional, or encryption as merely preferred.
- Directory creation, recursive deletion, DFS referrals, durable handles,
  leases and server-side copy are outside the current location interface.
- The compatibility `location.v0` path string-encodes browse-entry `kind`,
  `size`, and `name`. The production manifest advertises `location.v1`, so
  normal host discovery selects its typed browse entries instead.
- Streaming transfers are bounded to 64 KiB application buffers, but the
  cancellation interval still depends on a server response completing.
- Cleanup after a transport loss is best-effort because the disconnected
  session may be unable to delete its remote partial; this must be exercised
  against each server family before stable support.
- External Windows Server, NAS, AD-domain, multi-version Samba, interruption,
  and >4 GiB evidence has not been collected. Do not call SMB support stable
  until the matrix above is recorded.

## Local Samba qualification harness

`crates/aardvark/tests/native_smb_live.rs` provides a reproducible, opt-in
Samba fixture. It launches isolated `smbd` processes as the current user on
random loopback ports with temporary configuration, state, logs, and share
directories. The test builds and packages the exported SMB dynamic library,
discovers it from `plugin.toml`, and invokes it exclusively through
`load_native_smb_location_runtime` and the production `LocationRuntime` seam.
It does not call plugin implementation functions directly.

The harness covers:

- browse, upload, download, rename, file delete, and directory delete;
- a fresh runtime/session reconnect and rejected credentials with diagnostic
  redaction;
- spaces and non-ASCII names in both directions;
- cancellation during a 32 MiB upload and download, including checks that no
  destination or `.partial` artifact remains;
- mandatory signing and rejection when an encryption-required client connects
  to a fixture with encryption disabled.

It is skipped in ordinary CI because it requires installed `smbd` and
`smbclient` commands and permission to bind loopback sockets. The harness
preflights both commands before starting a fixture. Run it explicitly with:

```console
AARDVARK_SMB_LIVE=1 cargo test -p aardvark --test native_smb_live --locked -- --nocapture
```

This command passed all three live tests against Samba 4.24.4 on Linux on
2026-07-31. In particular, the 32 MiB cancellation fixture does not qualify the
required >4 GiB completed-transfer boundary. Positive encryption-required
interoperability also remains pending; Samba's required-encryption fixture
rejected this client during session setup, so the harness records only the
negative policy case without claiming encryption support.

The SMB plugin and the host-side live-test target both compile for Windows GNU
with the repository's local MinGW toolchain:

```console
PATH=/tmp/aardvark-mingw-toolchain/root/usr/bin:$PATH \
  cargo check -p aardvark-smb-plugin --all-targets --locked \
  --target x86_64-pc-windows-gnu
PATH=/tmp/aardvark-mingw-toolchain/root/usr/bin:$PATH \
  cargo check -p aardvark --test native_smb_live --locked \
  --target x86_64-pc-windows-gnu
```

Both checks passed on 2026-07-31. This is compilation evidence only; no Windows
SMB runtime, Windows Server, NAS, or AD-domain behavior is claimed.

The provider suite invokes unsupported connection variants through the exported
ABI and exercises parsing, policy mapping, and error redaction in-process. It
does not by itself claim live SMB interoperability.
