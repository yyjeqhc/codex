use super::*;
use pretty_assertions::assert_eq;

#[test]
fn resume_parses_prompt_after_global_flags() {
    const PROMPT: &str = "echo resume-with-global-flags-after-subcommand";
    let cli = Cli::parse_from([
        "codex-exec",
        "resume",
        "--last",
        "--json",
        "--model",
        "gpt-5.2-codex",
        "--dangerously-bypass-approvals-and-sandbox",
        "--skip-git-repo-check",
        "--ephemeral",
        "--ignore-user-config",
        "--ignore-rules",
        PROMPT,
    ]);

    assert!(cli.ephemeral);
    assert!(cli.ignore_user_config);
    assert!(cli.ignore_rules);
    let Some(Command::Resume(args)) = cli.command else {
        panic!("expected resume command");
    };
    let effective_prompt = args.prompt.clone().or_else(|| {
        if args.last {
            args.session_id.clone()
        } else {
            None
        }
    });
    assert_eq!(effective_prompt.as_deref(), Some(PROMPT));
}

#[test]
fn resume_accepts_output_flags_after_subcommand() {
    const PROMPT: &str = "echo resume-with-output-file";
    let cli = Cli::parse_from([
        "codex-exec",
        "resume",
        "session-123",
        "-o",
        "/tmp/resume-output.md",
        "--output-schema",
        "/tmp/schema.json",
        PROMPT,
    ]);

    assert_eq!(
        cli.last_message_file,
        Some(PathBuf::from("/tmp/resume-output.md"))
    );
    assert_eq!(cli.output_schema, Some(PathBuf::from("/tmp/schema.json")));
    let Some(Command::Resume(args)) = cli.command else {
        panic!("expected resume command");
    };
    assert_eq!(args.session_id.as_deref(), Some("session-123"));
    assert_eq!(args.prompt.as_deref(), Some(PROMPT));
}

#[test]
fn parses_config_isolation_flags() {
    let cli = Cli::parse_from([
        "codex-exec",
        "--ignore-user-config",
        "--ignore-rules",
        "summarize",
    ]);

    assert!(cli.ignore_user_config);
    assert!(cli.ignore_rules);
}

#[test]
fn removed_full_auto_flag_reports_migration_path() {
    let cli = Cli::parse_from(["codex-exec", "--full-auto", "summarize"]);

    assert_eq!(
        cli.removed_full_auto_warning(),
        Some("warning: `--full-auto` is deprecated; use `--sandbox workspace-write` instead.")
    );
}

#[test]
fn private_drop_desktop_worker_parses_flags() {
    let cli = Cli::parse_from([
        "codex-exec",
        "private-drop-desktop-worker",
        "--base-url",
        "http://127.0.0.1:8080/api",
        "--token",
        "secret",
        "--worker",
        "desktop-1",
        "--once",
        "--poll-interval-ms",
        "25",
        "--handler",
        "python worker.py",
        "--handler-timeout-secs",
        "30",
        "--interactive",
        "--command-poll-interval-ms",
        "50",
    ]);

    let Some(Command::PrivateDropDesktopWorker(args)) = cli.command else {
        panic!("expected private-drop desktop worker command");
    };
    assert_eq!(
        args,
        PrivateDropDesktopWorkerArgs {
            base_url: Some("http://127.0.0.1:8080/api".to_string()),
            token: Some("secret".to_string()),
            worker: "desktop-1".to_string(),
            once: true,
            poll_interval_ms: 25,
            handler: Some("python worker.py".to_string()),
            handler_timeout_secs: 30,
            allow_handler_completed: false,
            interactive: true,
            command_poll_interval_ms: 50,
        }
    );
}
