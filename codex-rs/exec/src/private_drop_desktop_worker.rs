use crate::cli::PrivateDropDesktopWorkerArgs;
use anyhow::Context;
use anyhow::Result;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;
use std::io::Write;
use std::process::Command;
use std::process::Stdio;
use std::time::Duration;
use std::time::Instant;

const DESKTOP_COMMAND_PREFIX: &str = "desktop_command:";

const VALID_STATUSES: &[&str] = &[
    "pending",
    "running",
    "completed",
    "failed",
    "needs_input",
    "cancelled",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct DesktopTask {
    id: String,
    title: String,
    instructions: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DesktopTaskEvent {
    id: String,
    status: String,
    worker: Option<String>,
    message: Option<String>,
    created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkerConfig {
    handler: Option<String>,
    handler_timeout_secs: u64,
    allow_handler_completed: bool,
    interactive: bool,
    command_poll_interval_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HandlerEvent {
    status: String,
    message: String,
    screenshot_url: Option<String>,
}

pub(crate) fn run_private_drop_desktop_worker(args: PrivateDropDesktopWorkerArgs) -> Result<()> {
    let worker_config = WorkerConfig {
        handler: args.handler.clone(),
        handler_timeout_secs: args.handler_timeout_secs,
        allow_handler_completed: args.allow_handler_completed,
        interactive: args.interactive,
        command_poll_interval_ms: args.command_poll_interval_ms,
    };
    let client = PrivateDropDesktopClient::from_args(args)?;
    loop {
        match client.claim_next()? {
            Some(task) => {
                process_task(&client, &worker_config, task)?;
            }
            None if client.once => {
                write_status("no pending desktop task")?;
                return Ok(());
            }
            None => std::thread::sleep(Duration::from_millis(client.poll_interval_ms)),
        }

        if client.once {
            return Ok(());
        }
    }
}

fn process_task(
    client: &PrivateDropDesktopClient,
    worker_config: &WorkerConfig,
    task: DesktopTask,
) -> Result<()> {
    client.append_event(
        &task.id,
        "running",
        &format!(
            "Codex desktop worker claimed task '{}' and is preparing a confirmation-gated handoff.",
            task.title
        ),
        None,
    )?;

    if let Some(handler) = worker_config.handler.as_deref() {
        run_handler_and_append(client, worker_config, handler, &task, None)?;
        if worker_config.interactive {
            run_interactive_loop(client, worker_config, handler, &task)?;
        }
    } else {
        client.append_event(
            &task.id,
            "needs_input",
            &format!(
                "Task requires a real computer-use executor before any irreversible UI action. Instructions: {}",
                task.instructions
            ),
            None,
        )?;
    }

    write_status(&format!(
        "claimed desktop task {} ({})",
        task.id, task.title
    ))?;
    Ok(())
}

struct PrivateDropDesktopClient {
    base_url: String,
    token: String,
    worker: String,
    once: bool,
    poll_interval_ms: u64,
}

impl PrivateDropDesktopClient {
    fn from_args(args: PrivateDropDesktopWorkerArgs) -> Result<Self> {
        let base_url = args
            .base_url
            .or_else(|| std::env::var("PRIVATE_DROP_URL").ok())
            .unwrap_or_else(|| "http://127.0.0.1:8080/api".to_string());
        let token = args
            .token
            .or_else(|| std::env::var("PRIVATE_DROP_TOKEN").ok())
            .or_else(|| std::env::var("DROP_TOKEN").ok())
            .context("missing token: pass --token or set PRIVATE_DROP_TOKEN/DROP_TOKEN")?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            token,
            worker: args.worker,
            once: args.once,
            poll_interval_ms: args.poll_interval_ms,
        })
    }

    fn claim_next(&self) -> Result<Option<DesktopTask>> {
        let response = self.post_json(
            "desktop/tasks/claim_next",
            &serde_json::json!({ "worker": self.worker }),
        )?;
        if !response
            .get("success")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err(anyhow::anyhow!(
                "claim_next failed: {}",
                response
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
            ));
        }
        let Some(task) = response.get("task").filter(|value| !value.is_null()) else {
            return Ok(None);
        };
        Ok(Some(DesktopTask {
            id: required_string(task, "id")?,
            title: required_string(task, "title")?,
            instructions: required_string(task, "instructions")?,
        }))
    }

    fn get_task_detail(&self, task_id: &str) -> Result<Vec<DesktopTaskEvent>> {
        let response = self.get_json(&format!("desktop/tasks/{task_id}"))?;
        if !response
            .get("success")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err(anyhow::anyhow!(
                "get task detail failed: {}",
                response
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
            ));
        }
        let events = response
            .get("events")
            .and_then(Value::as_array)
            .map(|events| {
                events
                    .iter()
                    .map(parse_desktop_task_event)
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?
            .unwrap_or_default();
        Ok(events)
    }

    fn append_event(
        &self,
        task_id: &str,
        status: &str,
        message: &str,
        screenshot_url: Option<&str>,
    ) -> Result<()> {
        let path = format!("desktop/tasks/{task_id}/event");
        let response = self.post_json(
            &path,
            &serde_json::json!({
                "worker": self.worker,
                "status": status,
                "message": message,
                "screenshot_url": screenshot_url,
            }),
        )?;
        if response
            .get("success")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Ok(());
        }
        Err(anyhow::anyhow!(
            "append event failed: {}",
            response
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown error")
        ))
    }

    fn get_json(&self, path: &str) -> Result<Value> {
        let url = format!("{}/{}", self.base_url, path.trim_start_matches('/'));
        let curl_config = curl_config_get(&self.token);
        run_curl_json(&url, &curl_config)
    }

    fn post_json(&self, path: &str, body: &Value) -> Result<Value> {
        let url = format!("{}/{}", self.base_url, path.trim_start_matches('/'));
        let curl_config = curl_config(&self.token, body);
        run_curl_json(&url, &curl_config)
    }
}

fn run_handler_and_append(
    client: &PrivateDropDesktopClient,
    config: &WorkerConfig,
    handler: &str,
    task: &DesktopTask,
    command: Option<&Value>,
) -> Result<()> {
    let events = run_handler(handler, config, client, task, command)?;
    for event in events {
        client.append_event(
            &task.id,
            &event.status,
            &event.message,
            event.screenshot_url.as_deref(),
        )?;
    }
    Ok(())
}

fn run_interactive_loop(
    client: &PrivateDropDesktopClient,
    config: &WorkerConfig,
    handler: &str,
    task: &DesktopTask,
) -> Result<()> {
    client.append_event(
        &task.id,
        "needs_input",
        &format!(
            "Interactive desktop worker is waiting for commands. Add an event message like: {} {{\"op\":\"press\",\"key\":\"esc\"}}",
            DESKTOP_COMMAND_PREFIX
        ),
        None,
    )?;
    let mut seen = HashSet::new();
    loop {
        let events = client.get_task_detail(&task.id)?;
        for event in events {
            if seen.contains(&event.id) {
                continue;
            }
            seen.insert(event.id.clone());
            if event.worker.as_deref() == Some(client.worker.as_str()) {
                continue;
            }
            let Some(command) = event.message.as_deref().and_then(parse_desktop_command) else {
                continue;
            };
            run_handler_and_append(client, config, handler, task, Some(&command))?;
            if command.get("op").and_then(Value::as_str) == Some("stop") {
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(
            config.command_poll_interval_ms.max(100),
        ));
    }
}

fn run_handler(
    handler: &str,
    config: &WorkerConfig,
    client: &PrivateDropDesktopClient,
    task: &DesktopTask,
    command: Option<&Value>,
) -> Result<Vec<HandlerEvent>> {
    let payload = serde_json::json!({
        "task": task,
        "worker": client.worker,
        "command": command,
        "protocol": {
            "event_format": "jsonl",
            "command_event_prefix": DESKTOP_COMMAND_PREFIX,
            "statuses": VALID_STATUSES,
            "default_confirmation_required": !config.allow_handler_completed,
        }
    });
    let mut child = handler_command(handler)
        .env("PRIVATE_DROP_DESKTOP_TASK_ID", &task.id)
        .env("PRIVATE_DROP_DESKTOP_WORKER", &client.worker)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to start handler command: {handler}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(payload.to_string().as_bytes())
            .context("failed to write task payload to handler stdin")?;
    }

    let start = Instant::now();
    let timeout = Duration::from_secs(config.handler_timeout_secs.max(1));
    let output = loop {
        if let Some(_status) = child.try_wait().context("failed to poll handler")? {
            break child
                .wait_with_output()
                .context("failed to collect handler output")?;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(vec![HandlerEvent {
                status: "failed".to_string(),
                message: format!(
                    "Desktop handler timed out after {} seconds",
                    config.handler_timeout_secs
                ),
                screenshot_url: None,
            }]);
        }
        std::thread::sleep(Duration::from_millis(100));
    };

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let mut events = parse_handler_events(&stdout, config)?;
    if !output.status.success() {
        events.push(HandlerEvent {
            status: "failed".to_string(),
            message: format!(
                "Desktop handler exited with {:?}: {}",
                output.status.code(),
                stderr.trim()
            ),
            screenshot_url: None,
        });
    } else if !stderr.trim().is_empty() {
        events.push(HandlerEvent {
            status: "running".to_string(),
            message: format!("Desktop handler stderr: {}", stderr.trim()),
            screenshot_url: None,
        });
    }

    if events.is_empty() {
        events.push(HandlerEvent {
            status: "needs_input".to_string(),
            message: "Desktop handler produced no events; waiting for operator input.".to_string(),
            screenshot_url: None,
        });
    }
    Ok(events)
}

#[cfg(unix)]
fn handler_command(handler: &str) -> Command {
    let mut command = Command::new("sh");
    command.arg("-lc").arg(handler);
    command
}

#[cfg(windows)]
fn handler_command(handler: &str) -> Command {
    let mut command = Command::new("cmd");
    command.arg("/C").arg(handler);
    command
}

fn parse_handler_events(stdout: &str, config: &WorkerConfig) -> Result<Vec<HandlerEvent>> {
    let mut events = Vec::new();
    for (idx, line) in stdout.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line)
            .with_context(|| format!("handler stdout line {} is not valid JSON", idx + 1))?;
        let status = value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("running");
        let message = value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let screenshot_url = value
            .get("screenshot_url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(ToOwned::to_owned);
        events.push(normalize_handler_event(
            status,
            message,
            screenshot_url,
            config.allow_handler_completed,
        )?);
    }
    Ok(events)
}

fn normalize_handler_event(
    status: &str,
    message: &str,
    screenshot_url: Option<String>,
    allow_completed: bool,
) -> Result<HandlerEvent> {
    if !VALID_STATUSES.contains(&status) {
        return Err(anyhow::anyhow!("handler emitted invalid status: {status}"));
    }
    if status == "completed" && !allow_completed {
        return Ok(HandlerEvent {
            status: "needs_input".to_string(),
            message: if message.is_empty() {
                "Handler reported completion; confirmation is required before finalizing."
                    .to_string()
            } else {
                format!("Handler reported completion; confirmation is required. {message}")
            },
            screenshot_url,
        });
    }
    Ok(HandlerEvent {
        status: status.to_string(),
        message: message.to_string(),
        screenshot_url,
    })
}

fn parse_desktop_task_event(value: &Value) -> Result<DesktopTaskEvent> {
    Ok(DesktopTaskEvent {
        id: required_string(value, "id")?,
        status: required_string(value, "status")?,
        worker: value
            .get("worker")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        message: value
            .get("message")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        created_at: value
            .get("created_at")
            .and_then(Value::as_i64)
            .unwrap_or_default(),
    })
}

fn parse_desktop_command(message: &str) -> Option<Value> {
    let payload = message.trim().strip_prefix(DESKTOP_COMMAND_PREFIX)?.trim();
    serde_json::from_str(payload).ok()
}

fn run_curl_json(url: &str, curl_config: &str) -> Result<Value> {
    let mut child = Command::new("curl")
        .arg("-sS")
        .arg("--config")
        .arg("-")
        .arg(url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to start curl for {url}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(curl_config.as_bytes())
            .with_context(|| format!("failed to write curl config for {url}"))?;
    }
    let output = child
        .wait_with_output()
        .with_context(|| format!("failed to run curl for {url}"))?;
    if !output.status.success() {
        return Err(anyhow::anyhow!(
            "curl failed for {}: exit {:?}: {}",
            url,
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    serde_json::from_slice(&output.stdout)
        .with_context(|| format!("failed to parse private-drop response from {url}"))
}

fn curl_config_get(token: &str) -> String {
    format!(
        "request = \"GET\"\nheader = \"{}\"\n",
        curl_config_escape(&format!("Authorization: Bearer {token}")),
    )
}

fn curl_config(token: &str, body: &Value) -> String {
    format!(
        "request = \"POST\"\nheader = \"{}\"\nheader = \"Content-Type: application/json\"\ndata = \"{}\"\n",
        curl_config_escape(&format!("Authorization: Bearer {token}")),
        curl_config_escape(&body.to_string())
    )
}

fn curl_config_escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn required_string(value: &Value, field: &str) -> Result<String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .with_context(|| format!("desktop task response missing string field '{field}'"))
}

fn write_status(message: &str) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{message}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::WorkerConfig;
    use super::curl_config;
    use super::normalize_handler_event;
    use super::parse_desktop_command;
    use super::parse_desktop_task_event;
    use super::parse_handler_events;
    use super::required_string;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn test_config() -> WorkerConfig {
        WorkerConfig {
            handler: Some("handler".to_string()),
            handler_timeout_secs: 1,
            allow_handler_completed: false,
            interactive: false,
            command_poll_interval_ms: 1000,
        }
    }

    #[test]
    fn required_string_reads_existing_value() {
        let value = json!({ "id": "task-1" });
        assert_eq!(required_string(&value, "id").unwrap(), "task-1");
    }

    #[test]
    fn required_string_rejects_missing_value() {
        let value = json!({});
        assert!(required_string(&value, "id").is_err());
    }

    #[test]
    fn curl_config_keeps_token_out_of_process_args() {
        let config = curl_config("secret-token", &json!({ "worker": "codex" }));
        assert_eq!(
            config,
            "request = \"POST\"\nheader = \"Authorization: Bearer secret-token\"\nheader = \"Content-Type: application/json\"\ndata = \"{\\\"worker\\\":\\\"codex\\\"}\"\n"
        );
    }

    #[test]
    fn handler_events_parse_jsonl() {
        let events = parse_handler_events(
            "{\"status\":\"running\",\"message\":\"drafted\"}\n{\"status\":\"needs_input\",\"message\":\"confirm\",\"screenshot_url\":\"file:///tmp/shot.png\"}\n",
            &test_config(),
        )
        .unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].status, "running");
        assert_eq!(events[1].status, "needs_input");
        assert_eq!(
            events[1].screenshot_url.as_deref(),
            Some("file:///tmp/shot.png")
        );
    }

    #[test]
    fn completed_is_confirmation_gated_by_default() {
        let event = normalize_handler_event("completed", "ready to send", None, false).unwrap();
        assert_eq!(event.status, "needs_input");
        assert!(event.message.contains("confirmation is required"));
    }

    #[test]
    fn completed_can_be_allowed_explicitly() {
        let event = normalize_handler_event("completed", "done", None, true).unwrap();
        assert_eq!(event.status, "completed");
    }

    #[test]
    fn desktop_command_parses_prefixed_json() {
        let command =
            parse_desktop_command("desktop_command: {\"op\":\"press\",\"key\":\"esc\"}").unwrap();
        assert_eq!(command.get("op").and_then(|v| v.as_str()), Some("press"));
        assert_eq!(command.get("key").and_then(|v| v.as_str()), Some("esc"));
        assert!(parse_desktop_command("not a command").is_none());
    }

    #[test]
    fn desktop_task_event_parses_optional_fields() {
        let event = parse_desktop_task_event(&json!({
            "id": "evt-1",
            "status": "running",
            "worker": "operator",
            "message": "desktop_command: {\"op\":\"wait\"}",
            "created_at": 42,
        }))
        .unwrap();
        assert_eq!(event.id, "evt-1");
        assert_eq!(event.status, "running");
        assert_eq!(event.worker.as_deref(), Some("operator"));
        assert_eq!(event.created_at, 42);
    }
}
