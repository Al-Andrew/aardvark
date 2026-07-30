# Quality gates and diagnostics

## Local checks

CI runs these checks on every push and pull request:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo deny check licenses
cargo build --workspace --all-targets --locked
cargo test --workspace --all-targets --locked
```

Builds and tests run on Linux and Windows. Core tests must use injected fake
adapters for terminal, filesystem, and network boundaries; they must not depend
on a real terminal or network service.

The native embedded-shell scenarios and their terminal-versus-PTY diagnostics
are documented in [embedded-shell-tests.md](embedded-shell-tests.md).

Release candidates have an additional artifact boundary:

```sh
aardvark --package-smoke-test
```

Run it from the extracted artifact. Unlike the non-interactive application
smoke test, it discovers and loads every packaged native provider and verifies
its manifest, dynamic library, entry point, ABI range, runtime ID, and
capability declaration. Packaging and stable-release evidence are documented
in [releasing.md](releasing.md).

## Errors

- Return typed errors from library boundaries. Preserve the source error and
  add the operation and relevant resource as context.
- Treat invalid user input, unavailable providers, and I/O failures as normal
  errors, not panics. Reserve panics for violated internal invariants.
- Render an actionable summary once at the application boundary. Keep the full
  error chain available for diagnostics instead of logging the same failure at
  every layer.
- Never include credentials, tokens, or file contents in errors.

## Logging

- Use structured `tracing` events when logging is introduced; libraries emit
  events but do not install a subscriber.
- Use `error` for failures requiring attention, `warn` for recovered or
  degraded behavior, `info` for concise lifecycle events, and `debug` or
  `trace` for diagnostic detail.
- Prefer stable fields such as `operation`, `provider`, and `path` over values
  embedded in prose. Do not log secrets or high-volume per-item events at
  `info`.
- The binary owns log formatting and destination. User-facing messages remain
  separate from diagnostic logs.
