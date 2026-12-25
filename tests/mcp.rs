use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_antdev-router");

struct Server {
    child: Child,
    output: Receiver<std::io::Result<String>>,
    next_id: u64,
}

impl Server {
    fn start(db: &Path) -> Self {
        let mut child = Command::new(BIN)
            .arg("--db")
            .arg(db)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (sender, output) = mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines() {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut server = Self {
            child,
            output,
            next_id: 0,
        };
        let response = server.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "integration-test", "version": "1"}
            }),
        );
        assert_eq!(response["result"]["protocolVersion"], "2025-11-25");
        assert!(response["result"]["capabilities"]["tools"].is_object());
        let info = &response["result"]["serverInfo"];
        assert_eq!(info["name"], "antdev-router");
        assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));
        let icons = info["icons"].as_array().unwrap();
        assert_eq!(icons.len(), 1);
        assert_eq!(icons[0]["mimeType"], "image/svg+xml");
        assert_eq!(icons[0]["sizes"], json!(["any"]));
        let encoded = icons[0]["src"]
            .as_str()
            .unwrap()
            .strip_prefix("data:image/svg+xml;base64,")
            .unwrap();
        assert_eq!(
            STANDARD.decode(encoded).unwrap(),
            include_bytes!("../mcp-icon.svg")
        );
        server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        server
    }

    fn send(&mut self, message: Value) {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{message}").unwrap();
        input.flush().unwrap();
    }

    fn begin(&mut self, method: &str, params: Value) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    fn receive(&self, id: u64) -> Value {
        let line = self
            .output
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|error| panic!("no response for request {id}: {error}"))
            .unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["jsonrpc"], "2.0");
        assert_eq!(value["id"], id);
        value
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.begin(method, params);
        self.receive(id)
    }

    fn tool(&mut self, name: &str, args: Value) -> Value {
        let response = self.request("tools/call", tool_params(name, args));
        let result = &response["result"];
        assert!(result["structuredContent"].is_object(), "{response}");
        result.clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        if !std::thread::panicking()
            && matches!(
                self.output.recv_timeout(Duration::from_secs(10)),
                Err(mpsc::RecvTimeoutError::Disconnected)
            )
        {
            assert!(self.child.wait().unwrap().success());
        } else {
            let _ = self.child.kill();
            let _ = self.child.wait();
            assert!(std::thread::panicking(), "MCP did not close cleanly");
        }
    }
}

fn tool_params(name: &str, arguments: Value) -> Value {
    json!({"name": name, "arguments": arguments})
}

fn ok(result: Value) -> Value {
    assert_ne!(result["isError"], true, "{result}");
    result["structuredContent"].clone()
}

fn error(result: Value) {
    assert_eq!(result["isError"], true, "{result}");
    assert!(result["structuredContent"]["code"].is_string(), "{result}");
    assert!(
        result["structuredContent"]["message"].is_string(),
        "{result}"
    );
}

fn scope(repo: &Path) -> Value {
    json!({"client": "codex", "session": "s", "repo": repo, "task": "t", "role": "commit"})
}

fn selection(scope: &Value, reserve: bool) -> Value {
    json!({"scope": scope, "available": ["gpt-6.1-terra", "gpt-6.2-sol"], "reserve": reserve})
}

fn cli(db: &Path, repo: &Path, command: &str, args: &[&str]) -> Value {
    let output = Command::new(BIN)
        .arg("--db")
        .arg(db)
        .args([command, "--repo"])
        .arg(repo)
        .args([
            "--client",
            "codex",
            "--session",
            "s",
            "--task",
            "t",
            "--role",
            "commit",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn lists_tools_and_rejects_invalid_tool_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = Server::start(&dir.path().join("router.sqlite"));
    let response = server.request("tools/list", json!({}));
    let tools = response["result"]["tools"].as_array().unwrap();
    let mut names: Vec<_> = tools
        .iter()
        .map(|tool| {
            assert_eq!(tool["inputSchema"]["type"], "object");
            tool["name"].as_str().unwrap()
        })
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "route_catalog",
            "route_doctor",
            "route_plan_review_round",
            "route_reconcile",
            "route_recover_legacy",
            "route_report",
            "route_resume",
            "route_select",
            "route_status"
        ]
    );
    let plan = ok(server.tool(
        "route_plan_review_round",
        json!({
            "max_parallel": 2,
            "findings": [
                {"id":"a","complexity":"c2","paths":["a"],"depends_on":[]},
                {"id":"b","complexity":"c1","paths":["b"],"depends_on":[]}
            ]
        }),
    ));
    assert_eq!(plan["assignments"].as_array().unwrap().len(), 2);
    error(server.tool(
        "route_plan_review_round",
        json!({
            "max_parallel": 0, "findings": []
        }),
    ));
    ok(server.tool("route_catalog", json!({})));
    ok(server.tool("route_doctor", json!({})));
    error(server.tool(
        "route_status",
        json!({"scope": scope(dir.path()), "db": "other"}),
    ));
    error(server.tool(
        "route_select",
        json!({"scope": scope(dir.path()), "available": "gpt-6.1-terra"}),
    ));
}

#[test]
fn cli_and_mcp_share_state_after_server_restart() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let db = repo.join("router.sqlite");
    let scope = scope(repo);
    let status_args = json!({"scope": scope});
    let mut server = Server::start(&db);
    let preview = ok(server.tool(
        "route_select",
        json!({"scope": scope, "available": ["gpt-6.1-terra", "gpt-6.2-sol"]}),
    ));
    assert_eq!(
        preview,
        cli(
            &db,
            repo,
            "select",
            &["--available", "gpt-6.1-terra,gpt-6.2-sol"]
        )
    );
    assert!(preview.get("token").is_none());
    let first = cli(
        &db,
        repo,
        "select",
        &["--available", "gpt-6.1-terra", "--reserve"],
    );
    drop(server);
    let mut server = Server::start(&db);
    let history = ok(server.tool("route_status", status_args.clone()));
    assert_eq!(history["attempts"][0]["token"], first["token"]);
    assert_eq!(history["attempts"][0]["result"], "pending");
    error(server.tool("route_select", selection(&scope, true)));
    let mut pending_retry = selection(&scope, true);
    pending_retry["reconciled"] = json!(true);
    error(server.tool("route_select", pending_retry));

    let mut recovery = json!({
        "scope": scope, "token": first["token"], "result": "provider-error",
        "terminated": false, "effects_checked": true
    });
    error(server.tool("route_reconcile", recovery.clone()));
    recovery["terminated"] = json!(true);
    recovery["effects_checked"] = json!(false);
    error(server.tool("route_reconcile", recovery.clone()));
    assert_eq!(
        ok(server.tool("route_status", status_args.clone()))["attempts"][0]["result"],
        "pending"
    );
    recovery["effects_checked"] = json!(true);
    ok(server.tool("route_reconcile", recovery.clone()));
    error(server.tool("route_reconcile", recovery));
    assert_eq!(cli(&db, repo, "status", &[])[0]["result"], "provider-error");

    let mut retry = selection(&scope, true);
    retry["reconciled"] = json!(true);
    let second = ok(server.tool("route_select", retry));
    assert_eq!(second["attempt"], 2);
    assert_eq!(second["model"], "gpt-6.2-sol");
    let report = json!({"scope": scope, "token": second["token"], "result": "success"});
    ok(server.tool("route_report", report.clone()));
    error(server.tool("route_report", report));
    assert_eq!(
        ok(server.tool("route_status", status_args))["attempts"],
        cli(&db, repo, "status", &[])
    );
}

fn legacy_db(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("old.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE attempts(task TEXT, session TEXT, role TEXT, n INTEGER, model TEXT, provider TEXT,
        token TEXT UNIQUE DEFAULT (lower(hex(randomblob(16)))), result TEXT DEFAULT 'pending',
        PRIMARY KEY(task,n), UNIQUE(task,model));").unwrap();
    let session = json!(["codex", dir.canonicalize().unwrap(), "s"]).to_string();
    for (task, n, result) in [
        ("t", 1, "blocked"),
        ("pending", 1, "pending"),
        ("done", 1, "success"),
        ("full", 1, "timeout"),
        ("full", 2, "timeout"),
        ("full", 3, "blocked"),
    ] {
        let model = if n == 1 {
            "gpt-6.1-terra".to_owned()
        } else {
            format!("model-{n}")
        };
        db.execute(
            "INSERT INTO attempts VALUES(?,?,'commit',?,?,'openai',?,?)",
            rusqlite::params![
                json!([session, task]).to_string(),
                session,
                n,
                model,
                format!("{task}-{n}"),
                result
            ],
        )
        .unwrap();
    }
    path
}

#[test]
fn legacy_recovery_requires_provenance_and_approval() {
    let dir = tempfile::tempdir().unwrap();
    let db = legacy_db(dir.path());
    let mut server = Server::start(&db);
    let scope = scope(dir.path());
    let args = json!({"scope":scope,"token":"t-1","approved":true,"terminated":true,"effects_checked":true,
        "cause":"stale_review","evidence":"Verified stale review and refreshed it"});
    error(server.tool("route_select", selection(&scope, true)));
    for (key, value) in [
        ("approved", json!(false)),
        ("terminated", json!(false)),
        ("effects_checked", json!(false)),
        ("cause", json!("denial")),
        ("cause", json!("cancelled")),
        ("cause", json!("signing_failure")),
        ("cause", json!("unknown")),
        ("token", json!("wrong")),
        ("evidence", json!(" ")),
    ] {
        let mut bad = args.clone();
        bad[key] = value;
        error(server.tool("route_recover_legacy", bad));
    }
    for (task, token) in [
        ("other", "t-1"),
        ("done", "done-1"),
        ("full", "full-3"),
        ("pending", "pending-1"),
    ] {
        let mut bad = args.clone();
        bad["scope"]["task"] = json!(task);
        bad["token"] = json!(token);
        if task == "pending" {
            ok(server.tool(
                "route_report",
                json!({"scope":bad["scope"],"token":token,"result":"blocked"}),
            ));
        }
        error(server.tool("route_recover_legacy", bad));
    }
    assert_eq!(
        ok(server.tool("route_recover_legacy", args.clone())),
        json!({"recovered":true})
    );
    error(server.tool("route_recover_legacy", args.clone()));
    let next = ok(server.tool("route_select", selection(&scope, true)));
    assert_eq!(next["attempt"], 2);
    assert_eq!(next["model"], "gpt-6.1-terra");
    let history = ok(server.tool("route_status", json!({"scope":scope})));
    assert_eq!(history["attempts"][0]["result"], "blocked");
    assert_eq!(history["attempts"][0]["cause"], args["cause"]);
    assert_eq!(history["attempts"][0]["evidence"], args["evidence"]);
    ok(server.tool(
        "route_report",
        json!({"scope":scope,"token":next["token"],"result":"blocked"}),
    ));
    let mut new = args;
    new["token"] = next["token"].clone();
    error(server.tool("route_recover_legacy", new));
}

#[test]
fn legacy_cli_recovery_is_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let db = legacy_db(dir.path());
    let children = [0, 1].map(|_| {
        Command::new(BIN)
            .arg("--db")
            .arg(&db)
            .args(["recover-legacy", "--repo"])
            .arg(dir.path())
            .args([
                "--client",
                "codex",
                "--session",
                "s",
                "--task",
                "t",
                "--role",
                "commit",
                "--token",
                "t-1",
                "--approved",
                "--terminated",
                "--effects-checked",
                "--cause",
                "missing_review",
                "--evidence",
                "Missing review completed",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    let outputs = children.map(|p| p.wait_with_output().unwrap());
    assert_eq!(outputs.iter().filter(|o| o.status.success()).count(), 1);
    let history = cli(&db, dir.path(), "status", &[]);
    assert_eq!(history[0]["cause"], "missing_review");
}

#[test]
fn reconcile_and_resume_review() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = Server::start(&dir.path().join("router.sqlite"));
    let scope = scope(dir.path());
    let first = ok(server.tool("route_select", selection(&scope, true)));
    let mut args = json!({"scope":scope,"token":first["token"],"terminated":true,"effects_checked":true,"result":"blocked_recoverable"});
    ok(server.tool("route_reconcile", args.clone()));
    args.as_object_mut().unwrap().remove("result");
    error(server.tool("route_resume", args.clone()));
    for (field, value) in [
        ("terminated", json!(false)),
        ("effects_checked", json!(false)),
        ("evidence", json!("  ")),
        ("token", json!("wrong")),
    ] {
        let mut bad = args.clone();
        bad["evidence"] = json!("Review refreshed");
        bad[field] = value;
        error(server.tool("route_resume", bad));
    }
    args["evidence"] = json!("Review refreshed");
    assert_eq!(
        ok(server.tool("route_resume", args.clone())),
        json!({"resumed":true})
    );
    error(server.tool("route_resume", args));
    let next = ok(server.tool("route_select", selection(&scope, true)));
    assert_eq!(first["model"], next["model"]);
    assert_ne!(first["token"], next["token"]);
}

#[test]
fn reports_each_supported_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = Server::start(&dir.path().join("router.sqlite"));
    for result in [
        "success",
        "blocked",
        "blocked_terminal",
        "blocked_recoverable",
        "provider-error",
        "timeout",
        "unavailable",
        "rate-limit",
    ] {
        let mut scope = scope(dir.path());
        scope["session"] = json!(result);
        let reservation = ok(server.tool("route_select", selection(&scope, true)));
        let report = json!({"scope": scope, "token": reservation["token"], "result": result});
        assert_eq!(ok(server.tool("route_report", report))["result"], result);
        let history = ok(server.tool("route_status", json!({"scope": scope})));
        assert_eq!(history["attempts"][0]["result"], result);
    }
}

#[test]
fn uses_default_database_under_xdg_or_home() {
    let dir = tempfile::tempdir().unwrap();
    for xdg in [false, true] {
        let mut command = Command::new(BIN);
        command
            .current_dir(dir.path())
            .env_remove("XDG_STATE_HOME")
            .env("HOME", dir.path());
        let state = if xdg {
            let path = dir.path().join("xdg-state");
            command.env("XDG_STATE_HOME", &path);
            path
        } else {
            dir.path().join(".local/state")
        };
        let output = command
            .args([
                "status",
                "--client",
                "codex",
                "--session",
                "s",
                "--task",
                "t",
                "--role",
                "c2",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(state.join("antdev-router/attempts.sqlite").is_file());
    }
}

#[test]
fn concurrent_servers_cannot_reserve_the_same_task() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("router.sqlite");
    let scope = scope(dir.path());
    let mut first = Server::start(&db);
    let mut second = Server::start(&db);
    let params = tool_params("route_select", selection(&scope, true));
    let first_id = first.begin("tools/call", params.clone());
    let second_id = second.begin("tools/call", params);
    let first_response = first.receive(first_id);
    let second_response = second.receive(second_id);
    let (success, failure) = if first_response["result"]["isError"] == true {
        (second_response, first_response)
    } else {
        (first_response, second_response)
    };
    let reservation = ok(success["result"].clone());
    assert_eq!(reservation["attempt"], 1);
    assert!(reservation["token"].is_string());
    error(failure["result"].clone());
    let history = ok(first.tool("route_status", json!({"scope": scope})));
    assert_eq!(history["attempts"].as_array().unwrap().len(), 1);
}

#[test]
fn cli_and_mcp_cannot_reserve_the_same_task_concurrently() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let db = repo.join("router.sqlite");
    let scope = scope(repo);
    let mut server = Server::start(&db);
    let cli = Command::new(BIN)
        .arg("--db")
        .arg(&db)
        .args(["select", "--repo"])
        .arg(repo)
        .args([
            "--client",
            "codex",
            "--session",
            "s",
            "--task",
            "t",
            "--role",
            "commit",
            "--available",
            "gpt-6.1-terra,gpt-6.2-sol",
            "--reserve",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let result = server.tool("route_select", selection(&scope, true));
    let output = cli.wait_with_output().unwrap();
    let history = ok(server.tool("route_status", json!({"scope": scope})));
    let reservation = if output.status.success() {
        error(result);
        serde_json::from_slice(&output.stdout).unwrap()
    } else {
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(diagnostic.contains("pending"), "{diagnostic}");
        ok(result)
    };
    assert_eq!(history["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(history["attempts"][0]["token"], reservation["token"]);
}
