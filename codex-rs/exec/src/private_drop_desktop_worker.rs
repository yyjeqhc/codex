use crate::cli::PrivateDropDesktopWorkerArgs;
use anyhow::Context;
use anyhow::Result;
use serde_json::Value;
use std::io::Write;
use std::process::Command;
use std::process::Stdio;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
struct DesktopTask {
    id: String,
    title: String,
    instructions: String,
}

pub(crate) fn run_private_drop_desktop_worker(args: PrivateDropDesktopWorkerArgs) -> Result<()> {
    let client = PrivateDropDesktopClient::from_args(args)?;
    loop {
        match client.claim_next()? {
            Some(task) => {
                client.append_event(
                    &task.id,
                    "running",
                    &format!(
                        "Codex desktop worker claimed task '{}' and is preparing a confirmation-gated handoff.",
                        task.title
                    ),
                )?;
                client.append_event(
                    &task.id,
                    "needs_input",
                    &format!(
                        "Task requires a real computer-use executor before any irreversible UI action. Instructions: {}",
                        task.instructions
                    ),
                )?;
                write_status(&format!(
                    "claimed desktop task {} ({})",
                    task.id, task.title
                ))?;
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

    fn append_event(&self, task_id: &str, status: &str, message: &str) -> Result<()> {
        let path = format!("desktop/tasks/{task_id}/event");
        let response = self.post_json(
            &path,
            &serde_json::json!({
                "worker": self.worker,
                "status": status,
                "message": message,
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

    fn post_json(&self, path: &str, body: &Value) -> Result<Value> {
        let url = format!("{}/{}", self.base_url, path.trim_start_matches('/'));
        let curl_config = curl_config(&self.token, body);
        let mut child = Command::new("curl")
            .arg("-sS")
            .arg("--config")
            .arg("-")
            .arg(&url)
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
    use super::curl_config;
    use super::required_string;
    use pretty_assertions::assert_eq;
    use serde_json::json;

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
}
