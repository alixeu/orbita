# Desktop acceptance

## One-command acceptance on Apple silicon

From the repository root on macOS with Node.js 22.22.3, Python 3.12, Git, Rust and Xcode command line tools, run

```sh
sh check.sh accept
```

The command checks the pinned Pi install against the npm lock, runs `npm ci` in `tests/offline` when needed and lets locked Cargo builds populate missing dependencies. A cold cache needs network access. Avoid concurrent installs in this checkout. Acceptance uses a fresh home and keeps the Cargo, rustup and npm caches. It runs the workspace tests, offline tools and Pi integrations before building the release. Both release gates run `sh app/packaging/verify-install.sh "$dmg"` on the newly built image. The verifier mounts it read-only, copies the app into a disposable installation directory and detaches the image before testing the copy. Require all five receipts covering copy and detach, signatures and notices, bundled Node and offline Pi RPC, and both empty and saved project startup. Check the install log for a mount path if detach fails.

After comparing the binaries, both `accept` and `package` check the packaged executable for the headless startup marker before running it with `--check-startup`. Each run has a separate temporary home, app library, working directory and isolated Git configuration. A fresh profile must print exactly `PASS orbita startup project=none`. A saved library pointing to a local Git project with a committed `.loop.toml` must print exactly `PASS orbita startup project=loaded`. Each process must exit successfully without opening a window.

Both `accept` and `package` hash the working tree before verification, immediately before assembly and after package verification. This includes untracked files under `app`, `assets`, `src` and `tests`, the root Cargo files, `check.sh` and optional build inputs. Generated `target`, `node_modules`, `__pycache__` and hidden entries are skipped apart from project Cargo configuration. Acceptance saves `sources.sha256` and records its SHA-256 digest in `report.txt`. A change between snapshots fails the gate. Discard any artifacts from a failed run. Use a stable checkout because edits reverted between snapshots can escape detection.

Each run prints its own `target/qa/accept.*/` directory. Read `report.txt` for completed stages and `check.log` for test names, receipts, and failures. Successful runs leave `macos/orbita.app` and `macos/orbita.dmg` there, preserving previous runs and `target/macos`. The gate checks the files, arm64 executable, signing identifiers and disk image integrity. It installs Cargo’s release binary into a disposable copy of the app, signs the copy with the same ad hoc settings used during packaging and verifies the copy’s signing identifier in strict mode. The resulting signed executable must match the packaged executable byte for byte before startup checks run. A missing artifact, failed check or mismatch returns a nonzero status.

For a prepared checkout, `sh check.sh prepare` installs the pinned Pi dependencies and compiles workspace tests. Run `sh check.sh offline` for the Node, Python and Pi integrations or `sh check.sh package` for workspace and offline checks followed by packaging under `target/macos` by default. None of these commands exercises desktop controls.

## Packaged smoke in hosted macOS CI

After verifying the release bundle and disk image, the product job runs `app/qa/smoke.swift` against `target/macos/orbita.app/Contents/MacOS/orbita-app`. The normal (1280×800) and compact (1000×650) launches each use a fresh temporary home and `ORBITA_BACKGROUND=1`. Quartz must report a visible window owned by the launched process at the requested size in points for at least one second. Missing WindowServer access fails the job. This check covers startup and window geometry only. Keep the native smoke step on the GitHub-hosted runner.

## Manual window checks

Verify desktop changes manually. Do not write automated desktop tests. Proceed only with explicit authorization in a WindowServer session. Before and after each action, verify the isolated bundle, PID, window ID and inactive state. If an action fails or the target, isolation, focus or result is uncertain, stop and report unverified steps. Never use the user's mouse, keyboard or clipboard.

Use a complete `orbita.app` from `package` or `accept` with its bundled Node and Pi. Never substitute a copied debug executable. Use only trusted fixtures and disposable files: tool-enabled agents have the current OS user’s shell and file access. Keep real credentials and untrusted content out of the fixture.

From the repository root, start the loopback provider as a background job and retain its process handle. The driver uses Node and the pinned `tests/offline/node_modules` install and downloads nothing.

```sh
python3 -B app/qa/business.py --fresh --fail-once
```

Omit `--fail-once` for an uninterrupted run. The driver prints its temporary workspace, a launch command and a goal. Start a separate background job using the printed script with the absolute path of the executable inside the verified bundle, for example

```sh
sh /path/from/driver/launch.sh "$PWD/target/macos/orbita.app/Contents/MacOS/orbita-app"
```

The launcher explicitly sets `ORBITA_BACKGROUND=1` and `ORBITA_WINDOW_SIZE=1280x800` for a visible window without activation. Use a build supporting both flags. Target that window with **Computer Use in background mode only**. Never activate, raise or focus a window, send keystrokes, use shortcuts or manipulate the foreground. Stop if a step requires focus or keyboard input. Use the executable directly so the process inherits the isolated environment. The script clears inherited credentials, uses a fresh Git project without remotes, and points Pi 1.12.0 at `fixture/parent` on IPv4 loopback. By default the driver seeds only a project, settings and a saved workflow. The app creates all chat and task records.

For UI checks, open the workflow library and verify the saved template, open and dismiss the affected menus, and check that labels and actions remain visible and usable. For persistence changes, use a click-only edit, save and inspect the isolated library files. Restart with the same launch script and reopen the template to compare the displayed values with the saved record. Use a separate fresh fixture for the delivery sequence below.

### Optional ordinary chat team

Use a separate workspace under the same authorization, isolation and background-only rules. Start the provider and launch the verified bundle with the printed `launch.sh` command as above.

```sh
python3 -B app/qa/business.py --fresh --team
```

The only extra input is an unsent draft in `app/chat-drafts` under the temporary home. The driver never selects members, sends messages or creates receipts. Each assistant has the current OS user’s local file and shell access. Selecting a role adds no permissions.

1. In the empty ordinary chat, verify the draft reads `Ask the reviewer to check 17 + 25 in this chat.` Click **会话信息与操作** beside the chat title, open **会话团队** and confirm only the generic assistant is available. Select **Local sum**, deselect **Author** (`host`) and keep **Independent reviewer** (`reviewer`). Click **应用团队 · 1 人**. Check that the draft is intact and no assistant has started.
2. Record the thread ID and compare the selected member with the saved chat record. Close the window by background click and wait for exit. Relaunch with the same script, recheck the bundle, new PID, window ID and inactive state, then reopen that thread. Check the applied team and recipient options above the composer, **团队 · 1 人** in **会话信息与操作**, and the unsent draft. Dismiss the popover. Applying and reopening must make no model request.
3. Click **发送** once. Expect `delegate_task`, `Independent check confirmed 17 + 25 = 42.` and `The reviewer confirmed 17 + 25 = 42.` in the provider log. The root receives only `reviewer` in the role enum and no template prompt. The child receives the original reviewer system prompt without a named role enum. Both use `fixture/parent`.
4. Expand the work receipt above the final answer. Match the answer, tool status, host receipt and **会话信息与操作** → **会话关系** to the runtime records. Record the build revision, source and child thread IDs, assistant task ID and completed `delegate_task` receipt with `role=reviewer`, `mode=wait` in the call and the child result. Check that no workflow task, Hook, approval or `proposal.md` appeared. Provider output alone cannot establish execution.
5. While idle, open **会话信息与操作** → **团队 · 1 人** and click **清空当前团队**. Repeat the restart checks in step 2. Confirm the same chat now offers only the generic assistant and **会话信息与操作** → **会话关系** still identifies the original reviewer and result. Verify no duplicate dispatch or restored unsent message.

To restart the provider between launches, stop its own job after the app exits and run `python3 -B app/qa/business.py --resume /path/from/driver --team`. Resume preserves the draft state without seeding another message. After verification, close the isolated app and stop the provider before removing the temporary workspace.

### Returning from a chat task

Use an isolated chat with a recorded `update_plan` and a saved draft. The ordinary team fixture alone does not supply a plan. Record the source thread, step, plan position and boundary, task ID and attempt revision. Use the same background-only checks and stop conditions as above.

1. Open **会话信息与操作** → **任务**. Compare the completed count and individual steps with the current plan. Expand the matching work receipt in the transcript and compare its original plan with the tool record.
2. Choose **转为任务** for an unfinished step. Check the source and workflow in preflight. Confirm once and use **查看任务** to reopen it. Verify the same task ID and one dispatch.
3. Restart with the isolated home. Open the task from history before opening the chat. In the run menu click **返回来源会话**. Verify the source and highlighted step against the saved identity. Repeat with another chat open first and confirm both drafts survive.
4. For completed, failed and stopped attempts compare the latest status and reason with the project record. Require a new confirmation for **重新派单**. Inspect older attempts without changing which attempt the current step opens. A removed and reintroduced step must never inherit the earlier task.

### Optional collaboration library

Use a fresh workspace under the same background-only rules. Start the provider from the repository root and retain its stdout and process handle.

```sh
python3 -B app/qa/business.py --fresh --library
```

Use the printed `Workspace` path as `$home` below. The driver creates a temporary local Git project, Pi profile and desktop data directory. It prints `launch.sh` for the separately authorized launch of a verified bundle. It never launches the app. The default **Local sum** workflow and brief remain available. Choose either `--team` for the original template reviewer scenario or `--library` for the following extra files.

- `app/collection.json` contains **需求编辑** (`editor`), **原话核对员** (`auditor`), **查阅原文** (`read`), **撰写报告** (`write`), the enabled **精简需求** composer action, a **核对数量与限制** `after_agent` sample check attached to the editor and **访谈小组**. The sample applies to workflows only.
- `project/interviews.txt` holds five fictional, numbered interview excerpts. The report scenario reads this committed input in the task worktree.
- `app/chat-drafts/` contains one unsent draft for an empty chat. No thread, task or receipt is seeded.
- `requests.jsonl` appears on the first provider callback and appends one line per callback, including the full model messages, tool names and scripted reply or error. Keep this file private and use only fixture data. Check provider stdout for HTTP errors rejected before the callback. No external model is contacted.

For a click-only run, use the printed launch command under the manual window rules above. Check the file before and after each action. A missing file initially means zero calls. To inspect all calls including separate predictions or ordinary chat (`other`), run

```sh
python3 -B - "$home/requests.jsonl" <<'PY'
from collections import Counter
import json, sys
counts = Counter()
with open(sys.argv[1]) as log:
    for index, line in enumerate(log, 1):
        row = json.loads(line)
        counts[row['kind']] += 1
        print(index, row['kind'], row['tools'], row.get('reply', row.get('error')))
        if not row['tools']:
            print(json.dumps(row['messages'], ensure_ascii=False, indent=2))
print(counts)
PY
```

1. Open **协作库** and check the seed entries. In each of the role, team, Hook and workflow tabs, click **填入示例** and then the corresponding **起草** action once. Expect one tool-free request per action. Inspect **访谈原话核对员**, **访谈复查组** (two existing roles plus a new **反例研究员**), **标出推断** (an inactive composer note by **需求编辑**) and **访谈报告复核** (editor with an independent auditor). Compare the JSON input with the requested example and catalog summaries. It must exclude role prompts, tool guidance and the unsent draft. The provider gives fixed replies for these examples. Save the generated **访谈报告复核** unchanged for the delivery check below. Discard other drafts between checks or explicitly save and verify the saved entries after restart. Generating a proposal must never dispatch it.
2. In empty ordinary chat, check `请帮我整理 5 份试用访谈，列出 3 个待核实的问题。不要把愿意试用写成愿意付费，也不要外发。` Open **会话信息与操作** → **会话团队**, choose **访谈小组**, apply both members and click both recipient names. Verify the draft and both recipients without starting any assistant or calling the provider.
3. With the entire original draft intact, click **Hook** and **精简需求**. Verify the displayed shortcut without pressing it. Expect one `rewrite` with `tools=[]`, a system message and one user JSON object containing exactly `role` (the editor prompt), `instruction` (the action prompt) and `selection` (the original draft). Check the preview reads `请根据 5 份试用访谈列出 3 个待核实的问题。请勿将试用意愿等同于付费意愿，也不要对外发送。` Click **采用**. Confirm both recipients remain selected and no message was sent. To check the optional generated note, enable it separately and run it on the original draft before rewriting. Expect one additional `note` call and no replacement.
4. Send once to both selected recipients. Expect one `editor` reply requesting three questions from five interviews and one `auditor` reply about evidence of payment intent. Each gets only its own role prompt, Code Mode and no delegation. The editor has exactly `read` and `write` as native tools. The auditor has only `read`. Check both results against the app's saved thread and distinct assistant records. The provider makes no tool call for these replies. Confirm no workflow dispatch, approval or delivery. The four designs, one rewrite and two invitations account for seven calls, excluding optional actions and any separately logged predictions.
5. On the full **需求编辑** reply click **交给工作流**. Select **访谈报告复核**. Match `# Quoted reply · <thread ID> · <message ID>` to the source and verify the following line reads `请根据 5 份试用访谈整理 3 个待核实的问题（仅限内部使用，不要把试用意愿当作付费承诺）。` Keep publication off. Preflight must leave task count unchanged. Confirm dispatch once and advance when idle until **done**.
6. Match the frozen workflow, source, task and candidate IDs with the app records. Expect four `workflow-editor` calls (`read` on `interviews.txt`, `write` to `proposal.md`, `request_review`, then text), one `sample` with `tools=[]` and four `workflow-auditor` calls (`read` on the frozen `proposal.md`, `check_document`, `approve_review`, then text). Native tool sets must match step 4. The sample receives the frozen author transcript including the write and the check instruction. Its JSON reply must be backed by a successful Hook receipt. Verify the independent review receipt, `brainstorm_review.status=verified`, `g2` assessed as met and the delivered `proposal.md` containing all five numbered quotes, three open questions and the internal-use restriction. The provider requests actions and cannot establish approval or delivery. Keep the original brief, file contents and workflow name for this scripted scenario.
7. After the isolated app exits, reuse the printed launch script for persistence checks. If the provider also stopped, run `python3 -B app/qa/business.py --resume "$home" --library` and use the updated script. Existing edits, log and draft state are preserved. Compare the reopened collection and conversation with their records. Use a fresh home for the **Local sum** delivery sequence below.

### Workflow delivery

For changes to the workflow editor or dispatch, check the affected behavior in the same isolated background session.

- Switch roles and confirm each delegation starts at the selected role. Check that the inspector remains readable and can be dismissed in the compact layout when available.
- Count project tasks before and after preflight. The count must stay unchanged. Toggle the publication requirement and confirm dispatch requires a new preflight. Stop before dispatch.
- For an existing task, record its ID and role portraits. Reopen the task from history and compare the graph and evidence panel with the original mapping.

1. In task history use a background click on New task and select **Local sum**. The saved copy supplies the brief automatically. Skip ordinary chat for this click-only run.
2. Verify the brief reads `Add the values in left.txt and right.txt and deliver the equation in proposal.md.` Keep GitHub publication off. Run preflight and confirm dispatch.
3. Advance one round when idle. With `--fail-once`, the provider rejects the first author request with HTTP 400. Retry that round from the selected task. Chat and review do not consume the failure.
4. Advance as needed until done. Check the trace for author `codemode` with two nested `read` calls, then direct `write` and `request_review`. The independent reviewer should call `read`, `check_document` and `approve_review`. Verify `17 + 25 = 42` in the delivered `proposal.md`. Record the build revision, task ID, visible outcome, runtime tool and review receipts, and delivered file path and contents. Provider logs show requests, not proof of execution or delivery.

After the task settles, close the test window with a background click and wait for the app process to exit. Rerun the same launch command and verify the new PID, window ID and inactive state. Reopen the same task from history. Match its ID, status, review and delivery to the saved records and confirm no new model request or dispatch. To restart the provider too, stop only its background job using its process handle, then choose one of these commands.

- `python3 -B app/qa/business.py --fresh` creates a new home, Pi profile, library and Git project. Use the newly printed launch script. Prior workspaces stay untouched.
- `python3 -B app/qa/business.py --resume /path/from/driver` rebinds the saved profile to a fresh port and retains prior history. Older workspaces without a prefilled brief require a fresh run for click-only acceptance.

Pass `--fail-once` again only to rearm the failure. Remove the temporary workspace after both processes exit and you have saved any evidence.
