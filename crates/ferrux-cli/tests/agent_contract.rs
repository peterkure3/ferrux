#![cfg(windows)]
use ferrux_ipc::{
    read_message, write_message, ErrorCode, PaneInfo, Request, Response, PROTOCOL_VERSION,
};
use serde_json::Value;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

fn endpoint() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        r"\\.\pipe\ferrux-cli-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}
fn invoke(args: &[&str], endpoint: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ferrux"))
        .args(args)
        .env("FERRUX_PIPE_NAME", endpoint)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if start.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("CLI exceeded test deadline: {args:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn document(output: &Output, exit: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(exit),
        "stderr: {} stdout: {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        output.stderr.is_empty(),
        "JSON must not need stderr parsing: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["ok"], exit == 0);
    value
}
fn server() -> (String, NamedPipeServer) {
    let name = endpoint();
    let pipe = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&name)
        .unwrap();
    (name, pipe)
}
async fn hello(pipe: &mut NamedPipeServer, version: u32) {
    pipe.connect().await.unwrap();
    assert!(matches!(
        read_message::<_, Request>(pipe).await.unwrap(),
        Request::Hello {
            protocol_version: PROTOCOL_VERSION
        }
    ));
    write_message(
        pipe,
        &Response::Hello {
            protocol_version: version,
            daemon_version: "fixture".into(),
            instance_id: Some("11111111-1111-4111-8111-111111111111".into()),
            capabilities: vec!["typed_errors".into(), "pane_control".into()],
        },
    )
    .await
    .unwrap();
}

#[test]
fn public_errors_are_json_with_meaningful_exits() {
    for args in [
        vec!["pane", "missing", "--json"],
        vec!["--json", "pane", "kill", "bad"],
        vec!["pane", "create", "--rows", "0", "--json"],
        vec!["--json", "--timeout", "0s", "ls"],
    ] {
        let value = document(&invoke(&args, &endpoint()), 2);
        assert_eq!(value["error"]["code"], "invalid_input");
        assert!(value["error"]["suggestion"].is_string());
    }
}
#[test]
fn unavailable_diagnostics_never_spawn_a_daemon() {
    for args in [
        vec!["doctor", "--json"],
        vec!["daemon", "status", "--json"],
        vec!["pane", "list", "--no-start", "--json"],
    ] {
        let name = endpoint();
        let value = document(&invoke(&args, &name), 7);
        assert_eq!(value["error"]["code"], "daemon_unavailable");
        assert!(tokio::net::windows::named_pipe::ClientOptions::new()
            .open(name)
            .is_err());
        if args[0] != "pane" {
            assert_eq!(value["error"]["details"]["connected"], false);
        }
    }
}
#[test]
fn interactive_and_updater_json_modes_fail_before_side_effects() {
    for args in [
        vec!["pane", "attach", "1", "--json"],
        vec!["view", "1", "--json"],
        vec!["workspace", "open", "--json"],
        vec!["update", "--json"],
        vec!["update", "--check", "--json"],
    ] {
        assert_eq!(
            document(&invoke(&args, &endpoint()), 2)["error"]["code"],
            "invalid_input"
        );
    }
    let out = invoke(&["attach", "1"], &endpoint());
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}
#[test]
fn help_and_version_remain_text_and_successful() {
    for args in [
        vec!["--help"],
        vec!["pane", "--help"],
        vec!["pane", "create", "--help"],
        vec!["--json", "--version"],
    ] {
        let out = invoke(&args, &endpoint());
        assert!(out.status.success());
        assert!(!out.stdout.is_empty());
        assert!(out.stderr.is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_list_flags_reach_the_public_contract() {
    for args in [vec!["ls", "--json"], vec!["--json", "ls"]] {
        let (name, mut pipe) = server();
        let task = tokio::spawn(async move {
            hello(&mut pipe, PROTOCOL_VERSION).await;
            assert!(matches!(
                read_message::<_, Request>(&mut pipe).await.unwrap(),
                Request::ListPanes
            ));
            write_message(
                &mut pipe,
                &Response::PaneList {
                    panes: vec![
                        PaneInfo {
                            id: 2,
                            shell: "pwsh.exe".into(),
                            agent_kind: None,
                            running: None,
                        },
                        PaneInfo {
                            id: 1,
                            shell: "cmd.exe".into(),
                            agent_kind: Some(ferrux_core::domain::agent::AgentKind::Codex),
                            running: Some(true),
                        },
                    ],
                },
            )
            .await
            .unwrap();
        });
        let out = tokio::task::spawn_blocking(move || invoke(&args, &name))
            .await
            .unwrap();
        let value = document(&out, 0);
        assert_eq!(value["data"]["panes"][0]["id"], 1);
        assert_eq!(value["data"]["panes"][0]["agent_kind"], "codex");
        assert!(value["data"]["panes"][1]["running"].is_null());
        task.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_errors_and_unexpected_responses_are_not_success() {
    for (response, exit, code) in [
        (
            Response::Error {
                message: "pane not found".into(),
                code: Some(ErrorCode::NotFound),
            },
            3,
            "not_found",
        ),
        (
            Response::Error {
                message: "access denied".into(),
                code: Some(ErrorCode::PermissionDenied),
            },
            4,
            "permission_denied",
        ),
        (
            Response::Error {
                message: "exists".into(),
                code: Some(ErrorCode::Conflict),
            },
            5,
            "conflict",
        ),
        (
            Response::Error {
                message: "old error".into(),
                code: None,
            },
            1,
            "failure",
        ),
        (Response::PaneSpawned { id: 1 }, 7, "protocol_mismatch"),
    ] {
        let (name, mut pipe) = server();
        let task = tokio::spawn(async move {
            hello(&mut pipe, PROTOCOL_VERSION).await;
            assert!(matches!(
                read_message::<_, Request>(&mut pipe).await.unwrap(),
                Request::KillPane { id: 42 }
            ));
            write_message(&mut pipe, &response).await.unwrap();
        });
        let out =
            tokio::task::spawn_blocking(move || invoke(&["kill-pane", "42", "--json"], &name))
                .await
                .unwrap();
        let value = document(&out, exit);
        assert_eq!(value["error"]["code"], code);
        assert!(value["error"]["message"].as_str().unwrap().contains("42"));
        task.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incompatible_daemon_is_rejected_before_a_mutation() {
    let (name, mut pipe) = server();
    let task = tokio::spawn(async move {
        hello(&mut pipe, PROTOCOL_VERSION + 1).await;
        assert!(read_message::<_, Request>(&mut pipe).await.is_err());
    });
    let out = tokio::task::spawn_blocking(move || invoke(&["new", "--json"], &name))
        .await
        .unwrap();
    assert_eq!(document(&out, 7)["error"]["code"], "protocol_mismatch");
    task.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_daemon_closing_unknown_hello_has_actionable_failure() {
    let (name, mut pipe) = server();
    let task = tokio::spawn(async move {
        pipe.connect().await.unwrap();
        let _: Request = read_message(&mut pipe).await.unwrap();
        // Version-two daemon rejects the unknown Hello variant and closes.
    });
    let out = tokio::task::spawn_blocking(move || invoke(&["ls", "--json"], &name))
        .await
        .unwrap();
    assert_eq!(document(&out, 7)["error"]["code"], "protocol_mismatch");
    task.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deadline_bounds_a_daemon_that_never_replies() {
    let (name, pipe) = server();
    let task = tokio::spawn(async move {
        pipe.connect().await.unwrap();
        std::future::pending::<()>().await;
    });
    let out =
        tokio::task::spawn_blocking(move || invoke(&["ls", "--json", "--timeout", "100ms"], &name))
            .await
            .unwrap();
    assert_eq!(document(&out, 6)["error"]["code"], "timeout");
    task.abort();
}

#[test]
fn saved_workspace_listing_and_failures_follow_the_json_contract() {
    let directory =
        std::env::temp_dir().join(format!("ferrux-layout-contract-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("second.toml"), "").unwrap();
    std::fs::write(directory.join("first.toml"), "").unwrap();
    for args in [
        vec!["workspace", "list", "--json"],
        vec!["workspaces", "--json"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_ferrux"))
            .args(args)
            .env("FERRUX_SESSION_DIR", &directory)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let value = document(&out, 0);
        assert_eq!(
            value["data"]["workspaces"],
            serde_json::json!(["first", "second"])
        );
        assert_eq!(value["data"]["kind"], "saved_layouts");
    }
    let out = Command::new(env!("CARGO_BIN_EXE_ferrux"))
        .args(["workspaces", "--json"])
        .env("FERRUX_SESSION_DIR", directory.join("first.toml"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["ok"], false);
    std::fs::remove_file(directory.join("first.toml")).unwrap();
    std::fs::remove_file(directory.join("second.toml")).unwrap();
    std::fs::remove_dir(directory).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn successful_diagnostics_report_negotiated_capabilities() {
    let (name, mut pipe) = server();
    let task = tokio::spawn(async move {
        hello(&mut pipe, PROTOCOL_VERSION).await;
    });
    let out = tokio::task::spawn_blocking(move || invoke(&["doctor", "--json"], &name))
        .await
        .unwrap();
    let value = document(&out, 0);
    assert_eq!(value["data"]["connected"], true);
    assert_eq!(value["data"]["daemon_version"], "fixture");
    assert_eq!(value["data"]["protocol_version"], PROTOCOL_VERSION);
    assert!(value["data"]["daemon_log_path"].is_string());
    task.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_create_returns_the_created_id_as_json() {
    for args in [
        vec!["new", "--shell", "cmd.exe", "--json"],
        vec!["new", "--shell", "cmd.exe", "--json"],
    ] {
        let (name, mut pipe) = server();
        let task = tokio::spawn(async move {
            hello(&mut pipe, PROTOCOL_VERSION).await;
            match read_message::<_, Request>(&mut pipe).await.unwrap() {
                Request::SpawnPane {
                    shell,
                    cols,
                    rows,
                    cwd,
                } => {
                    assert_eq!(shell, "cmd.exe");
                    assert_eq!((cols, rows), (120, 30));
                    assert!(cwd.is_some());
                }
                other => panic!("unexpected create request: {other:?}"),
            }
            write_message(&mut pipe, &Response::PaneSpawned { id: 23 })
                .await
                .unwrap();
        });
        let out = tokio::task::spawn_blocking(move || invoke(&args, &name))
            .await
            .unwrap();
        assert_eq!(document(&out, 0)["data"]["id"], 23);
        task.await.unwrap();
    }
}
