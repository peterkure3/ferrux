#![cfg(windows)]
use ferrux_ipc::*;
use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::net::windows::named_pipe::ServerOptions;

const INSTANCE: &str = "11111111-1111-4111-8111-111111111111";
const REF: &str = "11111111-1111-4111-8111-111111111111/7/1";
const KEY: &str = "11111111-1111-4111-8111-111111111111/test";
fn endpoint() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        r"\\.\pipe\ferrux-phase2-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}
fn invoke(args: &[String], name: &str, input: Option<&[u8]>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ferrux"));
    command
        .args(args)
        .env("FERRUX_PIPE_NAME", name)
        .arg("--no-start")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    if let Some(input) = input {
        child.stdin.take().unwrap().write_all(input).unwrap();
    }
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("CLI exceeded test deadline");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn document(output: &Output, code: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(code),
        "stdout: {} stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["ok"], code == 0);
    assert_eq!(value["schema_version"], 1);
    value
}
fn pane() -> PaneDetails {
    PaneDetails {
        reference: REF.into(),
        instance_id: INSTANCE.into(),
        id: 7,
        generation: 1,
        name: None,
        shell: "cmd.exe".into(),
        args: vec![],
        cwd: Some("C:\\repo".into()),
        cols: 80,
        rows: 24,
        running: true,
        agent_kind: None,
        agent_evidence: "process_name".into(),
        task_state: None,
        input_clients: 0,
    }
}
async fn fixture(
    args: &[&str],
    input: Option<&[u8]>,
    expected: Option<AutomationRequest>,
    result: Option<AutomationResult>,
) -> Output {
    let name = endpoint();
    let mut pipe = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&name)
        .unwrap();
    let server = tokio::spawn(async move {
        pipe.connect().await.unwrap();
        assert!(matches!(
            read_message::<_, Request>(&mut pipe).await.unwrap(),
            Request::Hello {
                protocol_version: PROTOCOL_VERSION
            }
        ));
        write_message(
            &mut pipe,
            &Response::Hello {
                protocol_version: PROTOCOL_VERSION,
                daemon_version: "fixture".into(),
                instance_id: Some(INSTANCE.into()),
                capabilities: vec![
                    "typed_errors".into(),
                    "pane_control".into(),
                    "pane_automation".into(),
                ],
            },
        )
        .await
        .unwrap();
        if let Some(expected) = expected {
            match read_message::<_, Request>(&mut pipe).await.unwrap() {
                Request::Automation {
                    instance_id,
                    request,
                } => {
                    assert_eq!(instance_id, INSTANCE);
                    assert_eq!(
                        serde_json::to_value(request).unwrap(),
                        serde_json::to_value(expected).unwrap()
                    );
                }
                other => panic!("unexpected command: {other:?}"),
            }
            write_message(
                &mut pipe,
                &Response::Automation {
                    result: result.unwrap(),
                },
            )
            .await
            .unwrap();
        } else {
            assert!(read_message::<_, Request>(&mut pipe).await.is_err());
        }
    });
    let args = args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let input = input.map(<[u8]>::to_vec);
    let output = tokio::task::spawn_blocking(move || invoke(&args, &name, input.as_deref()))
        .await
        .unwrap();
    server.await.unwrap();
    output
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bounded_list_and_quiet_mode_use_qualified_references() {
    let expected = AutomationRequest::List {
        agent: Some("codex".into()),
        running: true,
        limit: 3,
        cursor: None,
    };
    let output = fixture(
        &[
            "pane",
            "list",
            "--agent",
            "codex",
            "--running",
            "--limit",
            "3",
            "--json",
        ],
        None,
        Some(expected),
        Some(AutomationResult::Page {
            panes: vec![pane()],
            next_cursor: None,
            instance_id: INSTANCE.into(),
        }),
    )
    .await;
    assert_eq!(document(&output, 0)["data"]["panes"][0]["reference"], REF);
    let output = fixture(
        &["pane", "list", "--quiet"],
        None,
        Some(AutomationRequest::List {
            agent: None,
            running: false,
            limit: 50,
            cursor: None,
        }),
        Some(AutomationResult::Page {
            panes: vec![pane()],
            next_cursor: None,
            instance_id: INSTANCE.into(),
        }),
    )
    .await;
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{REF}\n")
    );
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finite_capture_and_inspect_register_their_public_json_flags() {
    let output = fixture(
        &[
            "pane",
            "capture",
            REF,
            "--tail",
            "8",
            "--max-bytes",
            "12",
            "--json",
        ],
        None,
        Some(AutomationRequest::Capture {
            reference: REF.into(),
            tail: Some(8),
            max_bytes: 12,
        }),
        Some(AutomationResult::Capture {
            reference: REF.into(),
            text: "caf\u{e9}".into(),
            cols: 80,
            rows: 24,
            captured_at_unix_ms: 1,
            scope: "retained_tail".into(),
            truncated: true,
            history_limit_reached: false,
            event_cursor: format!("{REF}/0"),
        }),
    )
    .await;
    assert_eq!(document(&output, 0)["data"]["text"], "caf\u{e9}");
    let output = fixture(
        &["pane", "inspect", REF, "--json"],
        None,
        Some(AutomationRequest::Inspect {
            reference: REF.into(),
        }),
        Some(AutomationResult::Pane {
            pane: Box::new(pane()),
        }),
    )
    .await;
    assert!(document(&output, 0)["data"]["task_state"].is_null());
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_utf8_stdin_and_enter_are_passed_once() {
    let output = fixture(
        &[
            "pane",
            "write",
            REF,
            "--stdin",
            "--enter",
            "--request-id",
            KEY,
            "--json",
        ],
        Some("echo caf\u{e9}".as_bytes()),
        Some(AutomationRequest::Write {
            reference: REF.into(),
            text: "echo caf\u{e9}".into(),
            enter: true,
            shared_input: false,
            mode: InputMode::Literal,
            request_id: KEY.into(),
        }),
        Some(AutomationResult::Written {
            reference: REF.into(),
            request_id: KEY.into(),
            bytes_accepted: 11,
            deduplicated: false,
        }),
    )
    .await;
    assert_eq!(document(&output, 0)["data"]["request_id"], KEY);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_and_oversized_stdin_never_reach_the_daemon_as_writes() {
    for bytes in [vec![0xff], vec![b'x'; MAX_INPUT_BYTES + 1]] {
        let output = fixture(
            &["pane", "write", REF, "--stdin", "--json"],
            Some(&bytes),
            None,
            None,
        )
        .await;
        assert_eq!(document(&output, 2)["error"]["code"], "invalid_input");
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kill_preview_and_confirmation_use_the_same_exact_target() {
    for (flag, dry_run) in [("--dry-run", true), ("--yes", false)] {
        let output = fixture(
            &["pane", "kill", REF, flag, "--if-exists", "--json"],
            None,
            Some(AutomationRequest::Kill {
                reference: REF.into(),
                dry_run,
                if_exists: true,
            }),
            Some(AutomationResult::Killed {
                reference: REF.into(),
                killed: !dry_run,
                dry_run,
                pane: Some(Box::new(pane())),
            }),
        )
        .await;
        assert_eq!(document(&output, 0)["data"]["dry_run"], dry_run);
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_and_ensure_preserve_executable_arguments_and_cwd() {
    let cwd = plain_path(
        &std::env::current_dir()
            .unwrap()
            .canonicalize()
            .unwrap()
            .to_string_lossy(),
    );
    let spec = LaunchSpec {
        shell: "cmd.exe".into(),
        args: vec!["/d".into(), "/q".into()],
        cwd,
        cols: 120,
        rows: 30,
    };
    let output = fixture(
        &[
            "pane",
            "create",
            "--shell",
            "cmd.exe",
            "--arg",
            "/d",
            "--arg",
            "/q",
            "--request-id",
            KEY,
            "--json",
        ],
        None,
        Some(AutomationRequest::Create {
            spec: spec.clone(),
            request_id: KEY.into(),
        }),
        Some(AutomationResult::Created {
            pane: Box::new(pane()),
            changed: true,
            request_id: Some(KEY.into()),
        }),
    )
    .await;
    assert_eq!(document(&output, 0)["data"]["reference"], REF);
    let output = fixture(
        &[
            "pane", "ensure", "--name", "worker", "--shell", "cmd.exe", "--arg", "/d", "--arg",
            "/q", "--json",
        ],
        None,
        Some(AutomationRequest::Ensure {
            name: "worker".into(),
            spec,
        }),
        Some(AutomationResult::Created {
            pane: Box::new(pane()),
            changed: false,
            request_id: None,
        }),
    )
    .await;
    assert_eq!(document(&output, 0)["data"]["changed"], false);
}
#[test]
fn unsafe_or_ambiguous_arguments_fail_before_connection() {
    for args in [
        vec!["pane", "kill", REF, "--json"],
        vec!["pane", "kill", "7", "--yes", "--json"],
        vec!["pane", "write", REF, "--json"],
        vec!["pane", "capture", REF, "--max-bytes", "65537", "--json"],
        vec!["pane", "list", "--quiet", "--json"],
        vec!["pane", "list", "--limit", "101", "--json"],
        vec![
            "pane", "create", "--rows", "1000", "--cols", "1000", "--json",
        ],
        vec!["workspace", "open", "../outside", "--json"],
    ] {
        let args = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(
            document(&invoke(&args, &endpoint(), None), 2)["error"]["code"],
            json!("invalid_input")
        );
    }
}
