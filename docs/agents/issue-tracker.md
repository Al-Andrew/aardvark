# Issue tracker: Linear

Issues for this repo live in Linear on the **aardvark** team (`AAR`). Use the [`linear`](https://github.com/schpet/linear-cli) CLI (schpet/linear-cli) for all operations.

Run `linear config` once in this repo clone to write `.linear.toml` with team `AAR` as the default.

## Conventions

- **Issue identifiers**: `AAR-<number>` (e.g. `AAR-42`), not GitHub-style `#42`.
- **Create an issue**: `linear issue create --team AAR -t "..." --description-file /path/to/body.md --no-interactive`. Prefer `--description-file` for markdown bodies.
- **Read an issue**: `linear issue view AAR-123` (includes comments by default). Add `-j` for JSON.
- **List issues**: `linear issue query --team AAR --label needs-triage -j` with appropriate `--label`, `--state`, and `--assignee` filters. Use `--all-teams` only when cross-team search is intentional.
- **Comment on an issue**: `linear issue comment add AAR-123 --body-file /path/to/comment.md`
- **Apply labels**: `linear issue update AAR-123 -l needs-triage -l ready-for-agent` (repeat `-l` for multiple labels). Create missing labels with `linear label create -n "..."`.
- **Close / cancel**: `linear issue update AAR-123 --state completed` to resolve; `--state canceled` for `wontfix`.
- **GitHub PRs from an issue**: `linear issue pull-request AAR-123` (uses `gh` against `origin`).

This repo's Git remote is `https://github.com/Al-Andrew/aardvark.git`. Linear holds issues; GitHub holds code and pull requests.

## Pull requests as a triage surface

**PRs as a request surface: no.** _(Set to `yes` if this repo treats external GitHub PRs as feature requests; `/triage` reads this flag.)_

When set to `yes`, external PRs run through the same triage labels and states as Linear issues. Use `gh pr view`, `gh pr list`, `gh pr comment`, and `gh pr edit --add-label` / `--remove-label` for PR operations. Resolve a bare reference by trying `gh pr view` first, then falling back to `linear issue view`.

## When a skill says "publish to the issue tracker"

Create a Linear issue on team `AAR`.

## When a skill says "fetch the relevant ticket"

Run `linear issue view <AAR-id>` (or the id the user passed).

## Wayfinding operations

Used by `/wayfinder`. The **map** is a single issue with **child** issues as tickets.

- **Map**: a single issue labelled `wayfinder:map`, holding the Notes / Decisions-so-far / Fog body. `linear issue create --team AAR -t "..." --description-file ... -l wayfinder:map --no-interactive`.
- **Child ticket**: a sub-issue of the map via `--parent AAR-<map>` on create/update, labelled `wayfinder:<type>` (`research` / `prototype` / `grilling` / `task`). Once claimed, assign to the driving dev.
- **Blocking**: Linear's **native blocked-by relation** — the canonical representation. `linear issue relation add AAR-<child> blocked-by AAR-<blocker>`. Fall back to a `Blocked by: AAR-<n>, AAR-<n>` line at the top of the description when relations aren't available. A ticket is unblocked when every blocker is `completed` or `canceled`.
- **Frontier query**: `linear issue query --team AAR --label wayfinder:task` (and sibling type labels as needed), scoped to the map's children (`--parent` filter via query or by listing sub-issues in JSON), drop any with an open blocker (`linear issue relation list AAR-<id>`) or an assignee; first in map order wins.
- **Claim**: `linear issue update AAR-<id> --assignee self` — the session's first write.
- **Resolve**: `linear issue comment add AAR-<id> --body-file ...` with the answer, then `linear issue update AAR-<id> --state completed`, then append a context pointer (gist + link) to the map's Decisions-so-far.
