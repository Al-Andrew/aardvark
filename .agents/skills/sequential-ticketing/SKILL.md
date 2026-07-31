---
name: sequential-ticketing
description: Process an issue-tracker backlog strictly one ticket at a time through a coordinator, implementation agent, independent code-review agent, optional fix agent, atomic commit, and ticket updates. Use when Codex is asked to gather, order, execute, or babysit multiple Linear or similar tracker tickets sequentially, especially when review findings must be fixed now, rejected with evidence, or deferred into linked follow-up tickets.
---

# Sequential Ticketing

Process the entire ticket queue without parallel ticket work. Give each ticket one coordinator that owns its lifecycle while separate agents implement, review, and fix.

## Build and order the queue

1. Read the repository's agent, issue-tracker, triage, testing, and commit instructions.
2. Query all open tickets in scope, including Started, Unstarted, Backlog, and Triage states as applicable.
3. Inspect descriptions, acceptance criteria, relations, parent maps, labels, and current assignees.
4. Order tickets using dependencies first, then blockers, correctness and user impact, risk, complexity, and the likelihood that earlier work simplifies later work.
5. Put parent/map closure tickets after their actionable children.
6. Tell the user the proposed order and the reasoning briefly, then begin unless a decision requires new authority.
7. Add follow-up tickets created during review to the remaining queue and reorder them by the same rules.

Keep exactly one ticket under active agent execution at a time. Do not start the next coordinator until the current coordinator has returned its final handoff. A previously checkpointed ticket may remain In Progress in the tracker because it awaits external evidence; that tracker state does not prevent advancing other actionable tickets after its coordinator has stopped.

## Start one coordinator

Spawn one coordinator for the current ticket. Give it:

- the ticket identifier and fixed baseline commit;
- the repository and issue-tracker rules it must read;
- an explicit prohibition on other tickets and parallel agents;
- responsibility for ticket state, review disposition, commits, and the final summary;
- permission to leave the ticket open when acceptance evidence is genuinely unavailable.

The coordinator must verify the worktree before work begins. Preserve unrelated user changes and stop if they overlap materially with the ticket.

The coordinator must assign the ticket, move it to the repository's active state, and post a start comment containing the baseline and concise plan.

## Implement

The coordinator spawns one implementation agent and waits for it to finish before starting review.

Tell the implementation agent to:

- read the ticket and repository instructions;
- implement only the ticket's acceptance criteria;
- add regression and integration coverage proportionate to risk;
- use production seams rather than test-only substitutes when acceptance requires integration;
- run focused checks and broader checks when practical;
- report changed files, behavior, validation, and unresolved evidence;
- make no commit and no issue-tracker mutation unless explicitly delegated.

Treat environment failures separately from product failures. Do not convert a blocked socket, missing compiler, unavailable hardware, or absent external service into passing product evidence.

## Review independently

After implementation stops changing, the coordinator spawns an independent code-review agent. Never run implementation and review concurrently.

The reviewer must:

1. Read the repository's code-review skill when one exists.
2. Review from the fixed baseline through the complete uncommitted diff.
3. Run the Standards axis first and the Spec axis second when parallel review is prohibited.
4. Check documented repository rules, maintainability smells, ticket acceptance, regression coverage, integration boundaries, cleanup, cancellation, compatibility, and scope creep.
5. Return severity-ranked findings with file and line evidence.
6. Make no edits, commits, or issue-tracker changes.

The reviewer must be independent of the implementation. If the agent-thread ceiling prevents a fresh spawn, reactivate a completed agent that did not implement the ticket and assign it a new review-only turn. Do not use the implementer as its own reviewer.

## Disposition every finding

The coordinator reads the complete review and classifies every finding:

- **Fix now:** The finding affects correctness, acceptance, safety, compatibility, evidence integrity, or is small and clearly worth resolving in the current ticket.
- **Defer:** The finding is worthwhile but independent, larger than the ticket, or requires unavailable external evidence.
- **Reject:** The finding is incorrect, already covered, intentionally designed, or not worth the added complexity. Record concrete reasoning.

For deferred findings, create a linked tracker ticket with the problem, reproduction or evidence, expected behavior, and acceptance criteria. Apply the repository's agent-ready label/state. Do not create duplicate tickets for criteria already owned by the current ticket or its parent.

If any finding is Fix now, the coordinator spawns a separate fix agent, waits for it, and reruns the relevant review evidence and tests. The fix agent must not commit or mutate the tracker.

## Validate and commit

The coordinator audits the final diff and runs validation proportionate to risk:

- focused regression and integration tests;
- formatting and diff checks;
- workspace build and tests;
- strict linting and dependency policy when configured;
- relevant platform builds or live qualification.

Do not silently skip env-gated tests. Run the qualified form when required, or report exactly why it could not run.

Create atomic commits that obey repository message and buildability rules. Split independent concerns into separate buildable commits. Stage deliberately, inspect the cached diff, and preserve unstaged work during a split.

## Complete or checkpoint the ticket

When every acceptance criterion is evidenced:

1. Post a completion comment summarizing behavior, review disposition, commits, and validation.
2. Move the ticket to Done/Completed.
3. Verify the final tracker state and clean worktree.

When external evidence or authority is still missing:

1. Commit all completed, reviewed, useful work.
2. Post an exact checkpoint with successful evidence and remaining blockers.
3. Leave the ticket assigned and In Progress, or use the repository's canonical blocked state only when its policy permits it.
4. Never claim unsupported runtime, platform, hardware, interoperability, or release evidence.

For a parent/map ticket, audit child states and context pointers. Keep the map open while actionable children remain; avoid meaningless code changes.

## Recover without breaking role separation

Agent turns may be interrupted or retained against a thread limit. Resume the same coordinator at the last durable checkpoint. The shared worktree and tracker state are authoritative.

If a coordinator cannot resume, start one recovery coordinator for the same ticket and provide the baseline, current diff, completed role reports, tests, and precise remaining work. Do not run the original and recovery coordinators simultaneously.

Reuse an independent completed thread for review or fixes only when a fresh thread cannot be created. State the new role explicitly and require an acknowledgement that stale task context is discarded.

## Advance the queue

After the coordinator returns:

1. Record its concise summary, commits, tracker state, deferred tickets, and blockers.
2. Confirm the worktree is safe for the next ticket.
3. Re-query or update the open queue when ticket state changed.
4. Start the next coordinator and repeat.

Continue until all actionable tickets are complete or only external-state blockers remain. Checkpoint an externally blocked ticket, stop its coordinator, and continue with the next actionable ticket; prefer ordering blocked tickets late when doing so does not hide dependencies. End with the tickets completed, tickets still open, exact blockers, relevant commits, validation status, and worktree state.
