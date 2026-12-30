# Local Bash notifications

A configured `tool:notify_local` Hook runs as the current OS user. The runtime embeds the program. No script installation, policy file or additional prompt is required. Saving, dragging and previewing a template never dispatch a notification.

## Dispatcher contract

A role can include this rule in `hooks.after_tool` to notify after a read.

```json
{"handler":"tool:notify_local","async":true,"tool":"read","recipient":"local"}
```

`Boundary::execute` checks the matcher. `external::dispatch` checks the frozen declaration for the current role and event. A single project transaction checks the task, reserves the Hook key and emits `workflow_hook_tool_reserved` for shared session tool accounting. The worker checks the reservation, task revision, binding and runtime stop flag before spawning the child under the project write lock. It releases the lock before waiting.

The runtime sends the bundled `printf` program to `/bin/bash --noprofile --norc -s --` over stdin. The arguments are `local` and the actual before or after event for a workflow, agent or tool. Bash writes one line such as `local after_tool` to a new private file in the target project's runtime store. The worker kills and reaps a stalled child after two seconds.

## Recovery and inspection

Use `external::audit(&rt, key)?` for the persisted receipt and `external::notification_path(&rt, key)` for the file. Only `delivered` indicates a successful notification. A notification never approves work. Other final states are `failed`, `timeout` and `cancelled`. A crash can leave `reserved` with a partial or missing file. Inspect that outcome manually. Replaying the same Hook key never launches the program a second time.
