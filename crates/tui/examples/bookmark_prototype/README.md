# Panel-local Bookmark prototype

> **PROTOTYPE ONLY:** disposable, in-memory interaction model for AAR-38. This is
> not production UI and deliberately has no persistence, integration, or tests.

## Question and assumption

This prototype asks which concrete keyboard interaction and state model makes
Bookmarks a fast picker while keeping management, provider settings,
credentials, and failed navigation coherent. It assumes Bookmarks temporarily
replaces exactly one target Panel. Switching targets restores the old target's
prior Location and replaces the other Panel; a successful open changes only the
locked target and then closes Bookmarks. The human should use this prototype to
accept or reject that assumption and choose the final key bindings.

## Run

From the repository root:

```sh
cargo run -p aardvark-tui --example bookmark_prototype
```

Input is line-based: type a displayed key and press Enter. For the displayed
`enter` shortcut, submit an empty line (or type `enter`). Every input clears and
re-renders the complete relevant state. Try the credential-less Lab SMB entry,
the progress failure key, and the management create/edit/delete flows.

Use fake credentials only. This disposable line-input shell echoes typed text;
it masks secrets in subsequent state renders but is not a production secret
entry control.
