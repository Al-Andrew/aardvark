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
| Samba 4.24 | Pending live fixture | Pending | Loopback bind blocked in current sandbox |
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
- Browse results encode `kind`, `size`, and `name` into strings because ABI v0
  does not yet return typed directory entries.
- Streaming transfers are bounded to 64 KiB application buffers, but the
  cancellation interval still depends on a server response completing.
- Cleanup after a transport loss is best-effort because the disconnected
  session may be unable to delete its remote partial; this must be exercised
  against each server family before stable support.
- External Windows Server, NAS, AD-domain, multi-version Samba, interruption,
  and >4 GiB evidence has not been collected. Do not call SMB support stable
  until the matrix above is recorded.

The provider suite invokes unsupported connection variants through the exported
ABI and exercises parsing, policy mapping, and error redaction in-process. It
does not claim live SMB interoperability. The current
`x86_64-pc-windows-gnu` check is evidence-gated too: this environment lacks
`x86_64-w64-mingw32-gcc`, so neither Windows compilation nor runtime behavior is
claimed here.
