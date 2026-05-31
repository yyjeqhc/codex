# private-drop desktop worker adapter

`codex-exec private-drop-desktop-worker` is an experimental bridge from Codex to a private-drop desktop task queue.

The adapter is intentionally small and confirmation-gated. It claims tasks from private-drop, records worker events, and optionally delegates real desktop automation to an external handler process.

## Why this exists

This adapter lets private-drop remain the authority for:

- task queueing
- bearer-token authentication
- event history
- screenshot URLs
- operator confirmation gates
- audit logs

Codex only provides the worker process wrapper. The actual GUI automation can be implemented independently in Python, PowerShell, Playwright, pywinauto, pyautogui, or another local tool.

## Command

```bash
codex-exec private-drop-desktop-worker \
  --base-url https://PRIVATE_DROP_HOST/api \
  --token "$PRIVATE_DROP_TOKEN" \
  --worker win-wechat-1 \
  --handler "python C:\\workers\\wechat_worker.py" \
  --once
```

Options:

- `--base-url`: private-drop API base URL. Defaults to `PRIVATE_DROP_URL` or `http://127.0.0.1:8080/api`.
- `--token`: private-drop bearer token. Defaults to `PRIVATE_DROP_TOKEN` or `DROP_TOKEN`.
- `--worker`: worker id recorded in task events.
- `--once`: claim at most one task and exit.
- `--poll-interval-ms`: polling interval when running continuously.
- `--handler`: external command that handles the claimed task.
- `--handler-timeout-secs`: timeout for each handler invocation.
- `--allow-handler-completed`: allow handler output to mark the task as `completed`. Without this flag, handler `completed` events are converted to `needs_input`.
- `--interactive`: after the first handler pass, keep polling task events for `desktop_command:` JSON and pass matching commands back to the handler.
- `--command-poll-interval-ms`: polling interval for interactive commands.

## Handler protocol

The handler receives one JSON object on stdin. For the first pass, `command` is `null`:

```json
{
  "task": {
    "id": "...",
    "title": "...",
    "instructions": "..."
  },
  "worker": "win-wechat-1",
  "command": null,
  "protocol": {
    "event_format": "jsonl",
    "command_event_prefix": "desktop_command:",
    "statuses": ["pending", "running", "completed", "failed", "needs_input", "cancelled"],
    "default_confirmation_required": true
  }
}
```

The handler writes JSONL events to stdout:

```jsonl
{"status":"running","message":"Opened WeChat and searched for Alice"}
{"status":"needs_input","message":"Draft is ready. Confirm before sending.","screenshot_url":"file:///C:/workers/screenshots/task-1.png"}
```

Supported event fields:

- `status`: one of `pending`, `running`, `completed`, `failed`, `needs_input`, `cancelled`; defaults to `running` if omitted.
- `message`: human-readable event text.
- `screenshot_url`: optional URL or file URL that private-drop can display.

By default, if a handler emits:

```jsonl
{"status":"completed","message":"Message sent"}
```

Codex converts it to:

```jsonl
{"status":"needs_input","message":"Handler reported completion; confirmation is required. Message sent"}
```

Use `--allow-handler-completed` only for low-risk flows where no human confirmation is required.

## Interactive screenshot/command loop

When started with `--interactive`, the worker continues polling the task detail endpoint after the first handler pass. It looks for task event messages that start with `desktop_command:` and contain JSON.

Example operator event message:

```text
desktop_command: {"op":"press","key":"esc"}
```

The next handler invocation receives:

```json
{
  "task": {"id":"...","title":"...","instructions":"..."},
  "worker": "win-wechat-1",
  "command": {"op":"press","key":"esc"},
  "protocol": {"event_format":"jsonl","command_event_prefix":"desktop_command:"}
}
```

Suggested command set for a Windows GUI handler:

```jsonl
{"op":"click","x":143,"y":350}
{"op":"double_click","x":143,"y":350}
{"op":"type","text":"文件传输助手"}
{"op":"paste","text":"这是一条草稿"}
{"op":"hotkey","keys":["ctrl","a"]}
{"op":"press","key":"esc"}
{"op":"wait","ms":500}
{"op":"screenshot"}
{"op":"stop"}
```

The handler should execute one command, capture a fresh screenshot, and emit a new `needs_input` event with `screenshot_url`. This creates a remote computer-use loop: screenshot → operator command → local execution → screenshot.

## Windows WeChat MVP shape

For a WeChat worker, the recommended MVP is:

1. Claim a task from private-drop.
2. Handler opens WeChat.
3. Handler finds the requested contact.
4. Handler types the message into the input box, but does not send.
5. Handler captures a screenshot and emits `needs_input`.
6. A separate confirm step sends the message after operator approval.

Do not make the first MVP send messages without confirmation.

## Minimal Python handler example

```python
import json
import sys

payload = json.load(sys.stdin)
task = payload["task"]

# TODO: open WeChat, find contact, type draft, capture screenshot.

print(json.dumps({
    "status": "running",
    "message": f"Received task {task['id']}: {task['title']}"
}), flush=True)

print(json.dumps({
    "status": "needs_input",
    "message": "Draft is ready. Confirm before sending.",
    "screenshot_url": "file:///C:/workers/screenshots/draft.png"
}), flush=True)
```

## Notes

This adapter currently uses `curl` as a minimal HTTP transport. Token and JSON payload are passed to `curl` through stdin config, not process arguments.

Future work:

- use a native Rust HTTP client
- add an explicit confirm task operation
- support artifact upload for screenshots
- add heartbeat and task lease renewal
- add handler capability discovery
