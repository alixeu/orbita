# Repository agent guidelines

## Deliver complete capabilities

- Use [CONTEXT.md](CONTEXT.md) for terminology and [the workflow guide](docs/agent-workflow/README.md) for session and delivery rules.
- Trace user-facing changes from a desktop control through the Rust runtime and Pi where applicable. Show the result or rejection in the desktop. For durable changes, verify the saved state after a restart.
- The runtime owns authorization, scheduling and persisted state. Recheck project and task ownership, the frozen definition and current permissions at execution. UI visibility, model output and identifiers grant no authority.
- Use Pi’s `sessionId` as `thread_id` for chat and started workflow sessions. A pending workflow may expose a task or node ID as a temporary handle. Refresh `thread_list` after startup and use `task_id` for queue operations.
- Keep evidence tied to the source and revision. Review, user approval, publication and merge each require their own receipts.
- Keep `orbita` and `orbita-app` in one Cargo workspace with the root `Cargo.lock`. Do not add a separate product release version.

## Desktop runtime access

- Route desktop access to project runtime state, task storage, workflow files, Git review and Pi execution through `app/src/engine.rs` and its submodules. Keep authorization, scheduling and durable task changes in the core runtime.
- Desktop code may reuse shared domain types, pure helpers and in-memory stream controls directly. Keep view state, local preferences and drafts with their desktop owners. Preserve read-only review paths and execution receipts when moving code.

## Trust internal contracts

- Before adding a guard, identify the concrete failure it prevents and check what Rust types and callers already guarantee. Prefer a type that rules out invalid states over flags that must stay in sync.
- Validate external input and persisted data at the boundary. Reuse validated values within the same operation. Recheck ownership, permissions and revisions when execution resumes or state may have changed.
- Propagate errors through the existing error path. Do not turn corrupt data into missing data or silently substitute a different command. Add fallbacks, retries or compatibility paths only for a documented requirement or observed failure.
- Before removing a safeguard, verify its redundancy against the call path, contract or a reproducer. Preserve security, data integrity and recovery guarantees.

## Pi tools and Code Mode

- Keep native Code Mode (`codemode`) available alongside direct calls in every tool-enabled Pi session. Do not add a role toggle. Structured probes without tools stay tool-free.
- Pass Pi’s native `ctx` through `assets/pi-tools.ts`. Use the same session tools and runtime checks for direct and nested calls. Preserve cancellation, mandatory waits and the host’s decision to end a turn even if a script ignores a result.
- Treat tool-enabled agents, including reviewers and agent Hooks, as processes with the current OS user’s file and shell access. A working directory, Git worktree or JavaScript sandbox does not contain that access. Use trusted inputs and isolate credentials and test data.
- Preserve Pi’s `nestedCalls` and associate each child `toolCallId` with its `parentToolCallId`. Charge the script and nested attempts to the same session budget. Verify business actions against host receipts independently of the script’s return value.

## English for model-facing text

Write all repository-authored text sent to LLMs in English. Translate existing non-English strings when touching them. Preserve user-authored task inputs, operator messages and repository contents verbatim in any language.

- Check system prompts, `<addendum>` fragments, role policies, phase instructions and role cards in `src/pi.rs`, `src/pi/contract.rs`, `src/pi/contract/review.rs`, `src/pi/role_session.rs`, `src/pi/research.rs`, `src/brainstorming.rs` and `assets/brainstorming/*.md`.
- Check tool names, descriptions, parameter schemas and `promptSnippet` labels in `src/brainstorming/actions.rs`, `src/brainstorming/review.rs`, `src/orchestration/delegation.rs`, `src/pi/candidates/preflight.rs`, `src/orchestration/tools.rs`, `src/interaction.rs` and `assets/pi-tools.ts`.
- Include default templates in `src/pi/prompt.rs`, runtime guidance, validation errors and tool receipts.

## Test distinct failure modes

- Before adding a test, identify the regression it would catch and why existing tests would miss it. Reuse or extend the closest test first. For behavior-preserving refactors, run existing checks unless you find a concrete gap.
- Test observable outcomes at the smallest level that can reproduce the failure. Repeat a scenario across layers only when each catches a different fault, such as hiding a tool in Pi versus rejecting an unauthorized call in Rust.
- Keep fixtures minimal. Mock only the external dependency, never the behavior under test. Avoid assertions about private structure, framework behavior, exact wording or pixels unless those are part of the contract. Coverage numbers alone do not justify a test.
- Remove obsolete tests and unused fixtures with the code they served. When consolidating tests, verify that distinct risks remain covered. Never relax assertions, timeouts or required receipts just to get a pass.

## Verification

For documentation-only edits, check paths, links and commands against the checkout. Product runs are unnecessary.

- For runtime bugs, reproduce the failure with a focused test and rerun it after the fix. Verify new runtime behavior with `cargo test --locked -p orbita --lib <filter>`.
- For prompt or tool changes, update only the assertions and fixtures affected by the changed contract. Check `tests/workflow-pi-offline.py`, `tests/fixtures/pi.sh`, `tests/workflow-tools.cjs` and `tests/codemode.mjs` as applicable.
- Do not add automated desktop tests in `app/src` or elsewhere. Verify desktop changes manually using authorized, isolated background Computer Use as described below. Check the affected workflow library, menus and layout. After saving, restart and compare the reopened result with the stored data.

Run applicable checks from the repository root.

| Command | Coverage |
| --- | --- |
| `sh check.sh` | All workspace targets on macOS, including integration tests. Other platforms default to `sh check.sh core` for runtime tests. |
| `sh check.sh prepare` | Install pinned Pi dependencies and compile workspace tests before offline and package checks. |
| `sh check.sh offline` | Node, Python and pinned Pi integrations. |
| `sh check.sh package` | On Apple silicon macOS, run workspace and offline checks, verify the signed app and disk image and check headless startup. |
| `sh check.sh accept` | Run the package checks with an isolated home and save the source manifest, report and log under `target/qa`. |

## Native verification and release evidence

- The packaged `--check-startup` probe checks empty and saved project startup without opening a window. Use a temporary `HOME`, `ORBITA_APP_HOME` and project because initialization can write metadata. This does not verify native rendering.
- For explicitly authorized local checks, follow the [isolated fixture procedure](app/qa/business.md#manual-window-checks) in a WindowServer session. Use the complete packaged app with bundled Node and Pi, never a copied debug binary. Use `ORBITA_BACKGROUND=1` and background-only Computer Use. Verify the bundle, PID, window ID and inactive state throughout. Confirm each action from the visible result and relevant business records.
- If a background action fails or the target, isolation, focus or result cannot be verified, stop native interaction and report the failure and unverified steps. Never switch to the foreground, send keystrokes or use the user’s mouse, keyboard or clipboard.
- Keep regression checks and explicit success receipts in `.github/workflows/orbita.yml` and `check.sh`. Before release, verify Linux, repository automation, offline and macOS product jobs on the same revision, including both startup receipts and normal and compact native window receipts. Report failures and skipped checks.
