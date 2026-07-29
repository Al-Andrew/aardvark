# FTP and explicit FTPS locations

The `org.aardvark.ftp` native plugin provides browse, upload, download,
rename, and delete operations. `ftp` is unencrypted. `ftps` means explicit
FTPS: the client sends `AUTH TLS`, validates the certificate and requested host
name, and protects both control and data connections. Implicit FTPS is not
supported.

## Connection and security

Passive mode uses EPSV and derives the data address from the authenticated
control connection; a server cannot redirect a transfer with a PASV address.
Active mode advertises the local address of the control connection and rejects
a data connection whose peer address differs from the control peer.

Usernames, passwords, and remote paths containing NUL, CR, or LF are rejected
before an FTP command is formatted. Request and credential copies are zeroized
after use. The narrowly patched `suppaftp` dependency redacts credential
logging at its source. ABI errors contain a safe operation summary while the
Rust error chain retains the underlying I/O, FTP, or TLS cause.

Remote FTP names are UTF-8 in the location v0 payload. Some FTP servers expose
legacy encodings, but they are not supported by this interface. Local paths
use native bytes on Unix and little-endian native UTF-16 code units on Windows,
so Unix destinations do not need to be Unicode.

## Resource limits and timeouts

Defaults are a 10-second connection/active-accept timeout, a 1-second socket
I/O timeout, a 1 MiB control-reply limit, and an 8 MiB listing limit:

| Environment variable | Meaning | Allowed range |
| --- | --- | --- |
| `AARDVARK_FTP_CONNECT_TIMEOUT_MS` | TCP connect and active accept deadline | 50–300000 ms |
| `AARDVARK_FTP_IO_TIMEOUT_MS` | Greeting, TLS, auth, command, and transfer I/O deadline | 50–300000 ms |
| `AARDVARK_FTP_MAX_LIST_BYTES` | Maximum bytes read from one listing | 1–268435456 |

In-flight socket work wakes at the I/O timeout, observes cooperative
cancellation, closes its streams, and completes as cancelled.

## Retry and cleanup

Only TCP establishment is retried, at most once. TLS, authentication, and FTP
commands are not retried because their server-side effects may be ambiguous.

Downloads use a same-directory unique partial. Publication is atomic and
no-replace, so a concurrently created destination is never overwritten.
Failures and cancellation remove the partial. Uploads use a unique remote
partial and rename only after transfer completion. Cleanup reconnects because
an aborted transfer can leave its control channel out of sync. If cleanup
itself fails, the uniquely named remote partial may require operator removal;
it is never exposed under the requested destination.
