# Git commits

How agents should commit in this repo.

## When to commit

Only when the user explicitly asks. Never commit proactively.

## Atomicity

Each commit should be **as small as possible while still leaving the repo in a good state**:

- One logical change per commit — not one giant "everything" commit, not one commit per file unless each file is truly independent.
- After every commit, the project should **build** (or, while there is no build yet, the repo should remain coherent — no half-finished refactors, broken references, or commits that only make sense together with uncommitted work).
- Split work across commits at natural seams: setup vs feature, config vs implementation, refactor vs behaviour change.

If a change cannot be split without breaking the build, keep it in one commit.

## Message format

```
<component>: <work done>

<short description if needed>
```

- **Subject line**: `<component>: <work done>` — imperative, lowercase after the colon, no trailing period. Keep it on one line; aim for ~72 characters.
- **Body** (optional): blank line, then one or two sentences only when the subject line isn't enough — *why* or non-obvious context, not a file list.

### Component

The area of the repo the change touches. Examples from this project so far:

| Component | Use for |
| --------- | ------- |
| `repo`    | Root config, agent setup, issue-tracker docs, `.linear.toml`, `AGENTS.md` |
| `skills`  | Changes under `.agents/skills/` |
| `docs`    | General documentation outside agent config |

Prefer an existing component name when one fits. Add a new component name when a distinct area of the codebase appears (e.g. a package or service name).

### Examples (from this repo)

```
repo: setup agent skills
```

```
repo: config git, issue-tracker and agents
```

With a body when useful:

```
api: add health check endpoint

Expose /health for load balancers; returns 200 when the process is up.
```

## Workflow

1. Review `git status` and `git diff` — stage only what belongs in this commit.
2. Verify build/tests if they exist.
3. Commit with the format above (HEREDOC for multi-line messages).
4. Repeat for the next logical slice; do not amend unless the user asks and the safety rules allow it.

## Do not

- Commit secrets (`.env`, credentials, tokens).
- Mix unrelated changes in one commit.
- Use vague subjects (`fix stuff`, `updates`, `wip`).
- Commit unless the user asked.
