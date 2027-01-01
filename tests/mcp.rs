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
        Self::start_with_config(db, None)
    }

    fn start_with_config(db: &Path, config: Option<&Path>) -> Self {
        Self::start_configured(db, config, None)
    }

    fn start_configured(db: &Path, config: Option<&Path>, env_config: Option<&Path>) -> Self {
        let mut command = Command::new(BIN);
        command.env_remove("ANTDEV_ROUTER_CONFIG");
        if let Some(config) = env_config {
            command.env("ANTDEV_ROUTER_CONFIG", config);
        }
        if let Some(config) = config {
            command.arg("--config").arg(config);
        }
        let mut child = command
            .env("XDG_CONFIG_HOME", db.parent().unwrap())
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

fn prepare(server: &mut Server, scope: &Value) -> Value {
    server.tool(
        "route_prepare_dispatch",
        json!({"scope": scope, "available": ["gpt-6.1-terra", "gpt-6.2-sol"]}),
    )
}

fn confirmation(scope: &Value, receipt: &Value, worker: &str) -> Value {
    json!({"scope": scope, "attempt": receipt["attempt"], "token": receipt["token"], "worker_session": worker})
}

#[test]
fn compound_opencode_dispatch_uses_the_native_claim_and_returns_updated_status() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = Server::start(&dir.path().join("router.sqlite"));
    let scope =
        json!({"client":"opencode", "repo":dir.path(), "session":"s", "task":"t", "role":"c2"});
    let receipt = ok(prepare(&mut server, &scope));
    let marker: Value = serde_json::from_str(
        receipt["dispatch_header"]
            .as_str()
            .unwrap()
            .strip_prefix("ANTDEV_DISPATCH ")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        marker,
        json!({"repo":dir.path().canonicalize().unwrap(), "task":"t", "role":"c2", "attempt":1})
    );
    error(prepare(&mut server, &scope));

    let binding = confirmation(&scope, &receipt, "native-child");
    let result = json!({"scope":scope, "token":receipt["token"], "result":"success"});
    error(server.tool("route_confirm_dispatch", binding.clone()));
    error(server.tool("route_complete_assignment", result.clone()));
    let claim = json!({"scope":scope, "attempt":1, "profile":receipt["profile"]});
    assert_eq!(
        ok(server.tool("route_claim_dispatch", claim.clone()))["claimed"],
        true
    );
    assert_eq!(
        ok(server.tool("route_claim_dispatch", claim))["claimed"],
        false
    );
    let confirmed = ok(server.tool("route_confirm_dispatch", binding.clone()));
    assert_eq!(
        confirmed["attempts"][0]["dispatch"],
        json!({"claimed":true,"worker_session":"native-child"})
    );
    assert_eq!(
        ok(server.tool("route_confirm_dispatch", binding)),
        confirmed
    );
    let completed = ok(server.tool("route_complete_assignment", result.clone()));
    assert_eq!(completed["result"], "success");
    assert_eq!(completed["attempts"][0]["result"], "success");
    error(server.tool("route_complete_assignment", result));
}

#[test]
fn compound_codex_dispatch_preserves_exact_worker_ids_in_each_parent_session() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("router.sqlite");
    let mut server = Server::start(&db);
    let mut other_connection = Server::start(&db);
    let mut scope = scope(dir.path());
    let receipt = ok(prepare(&mut server, &scope));
    error(prepare(&mut other_connection, &scope));
    assert!(receipt.get("dispatch_header").is_none());
    assert_eq!(receipt["model"], "gpt-6.1-terra");
    assert_eq!(receipt["effort"], "low");
    let binding = confirmation(&scope, &receipt, "/root/worker");
    let mut invalid = binding.clone();
    invalid["token"] = json!("foreign");
    error(server.tool("route_confirm_dispatch", invalid));
    let confirmed = ok(server.tool("route_confirm_dispatch", binding));
    assert_eq!(
        confirmed["attempts"][0]["dispatch"]["worker_session"],
        "/root/worker"
    );

    scope["task"] = json!("other-task");
    let receipt = ok(prepare(&mut server, &scope));
    error(server.tool(
        "route_confirm_dispatch",
        confirmation(&scope, &receipt, "/root/worker"),
    ));
    let blocked = json!({"scope":scope,"token":receipt["token"],"result":"provider-error"});
    let completed = ok(server.tool("route_complete_assignment", blocked));
    assert_eq!(completed["attempts"][0]["result"], "provider-error");
    let retry = json!({"scope": scope, "available": ["gpt-6.1-terra", "gpt-6.2-sol"]});
    error(other_connection.tool("route_prepare_dispatch", retry.clone()));
    let mut reconciled = retry;
    reconciled["reconciled"] = json!(true);
    let receipt = ok(other_connection.tool("route_prepare_dispatch", reconciled));
    assert_eq!(receipt["attempt"], 2);
    assert_eq!(receipt["model"], "gpt-6.2-sol");

    scope["session"] = json!("other-session");
    let receipt = ok(prepare(&mut other_connection, &scope));
    let confirmed = ok(other_connection.tool(
        "route_confirm_dispatch",
        confirmation(&scope, &receipt, "/root/worker"),
    ));
    assert_eq!(confirmed["worker_session"], "/root/worker");
}

#[test]
fn checkpoints_are_persistent_scoped_and_versioned_across_connections() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("router.sqlite");
    let scope = json!({"client":"codex","session":"s","repo":dir.path()});
    let lookup = json!({"scope":scope});
    let mut writer = Server::start(&db);
    let mut reader = Server::start(&db);
    let missing = json!({"version":0,"checkpoint":null});
    assert_eq!(
        ok(reader.tool("route_get_checkpoint", lookup.clone())),
        missing
    );
    let checkpoint = json!({
        "delegation_mode":"supervised",
        "denial_scope":["push:repo"],
        "runtime_identity":{"version":"0.2.0","revision":null,"skillsFingerprint":null,"capabilitiesVersion":1},
        "authorization_refs":["event:42"],
        "decision_refs":["issue:8"],
        "worktree":{"path":dir.path(),"head":"abc123","snapshot":"v1:reviewed"},
        "progress":["built"],
        "pending_checks":["integration"],
        "assignments":[{"task":"task 1","role":"c2","attempt":1}],
        "delivery":{"kind":"pull-request","destination":"owner/repo#8"}
    });
    let mut save = json!({"scope":scope,"expected_version":1,"checkpoint":checkpoint});
    error(writer.tool("route_save_checkpoint", save.clone()));
    save["expected_version"] = json!(0);
    let first = ok(writer.tool("route_save_checkpoint", save.clone()));
    assert_eq!(first, json!({"version":1,"checkpoint":checkpoint}));
    let conflict = reader.tool("route_save_checkpoint", save.clone());
    error(conflict.clone());
    assert_eq!(conflict["structuredContent"]["code"], "checkpoint_conflict");
    assert_eq!(
        ok(reader.tool("route_get_checkpoint", lookup.clone())),
        first
    );
    save["expected_version"] = json!(1);
    save["checkpoint"]["progress"] = json!(["tested"]);
    let second = ok(reader.tool("route_save_checkpoint", save));
    assert_eq!(second["version"], 2);
    drop(writer);
    drop(reader);

    let mut restarted = Server::start(&db);
    let mut other_scope = lookup.clone();
    other_scope["scope"]["session"] = json!("s2");
    assert_eq!(
        ok(restarted.tool("route_get_checkpoint", other_scope)),
        missing
    );
    let mut other_scope = lookup.clone();
    other_scope["scope"]["client"] = json!("opencode");
    assert_eq!(
        ok(restarted.tool("route_get_checkpoint", other_scope)),
        missing
    );
    let other_repo = tempfile::tempdir().unwrap();
    let mut other_scope = lookup.clone();
    other_scope["scope"]["repo"] = json!(other_repo.path());
    assert_eq!(
        ok(restarted.tool("route_get_checkpoint", other_scope)),
        missing
    );
    assert_eq!(ok(restarted.tool("route_get_checkpoint", lookup)), second);
}

#[test]
fn checkpoint_schema_rejects_raw_fields_and_unbounded_values() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = Server::start(&dir.path().join("router.sqlite"));
    let scope = json!({"client":"codex","session":"s","repo":dir.path()});
    for checkpoint in [
        json!({"token":"secret"}),
        json!({"progress":["a\nb"]}),
        json!({"progress":["x".repeat(513)]}),
        json!({"progress":vec!["x".repeat(512); 17]}),
        json!({"worktree":{"path":"relative","head":"abc123"}}),
        json!({"assignments":[{"task":"t","role":"commit","attempt":0}]}),
    ] {
        error(server.tool(
            "route_save_checkpoint",
            json!({
                "scope":scope,"expected_version":0,"checkpoint":checkpoint
            }),
        ));
    }
    assert_eq!(
        ok(server.tool("route_get_checkpoint", json!({"scope":scope})))["version"],
        0
    );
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
            "route_bind_worker",
            "route_catalog",
            "route_claim_dispatch",
            "route_complete_assignment",
            "route_confirm_dispatch",
            "route_correct_terminal",
            "route_doctor",
            "route_get_checkpoint",
            "route_plan_review_round",
            "route_prepare_dispatch",
            "route_reconcile",
            "route_recover_legacy",
            "route_report",
            "route_resume",
            "route_save_checkpoint",
            "route_select",
            "route_status",
            "route_terminal_correction_history"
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
    assert_eq!(
        ok(server.tool("route_doctor", json!({})))["dispatch_claims"],
        true
    );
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
fn catalog_and_selection_reload_exact_openchamber_visibility() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.sqlite");
    let settings = dir.path().join("openchamber");
    std::fs::create_dir(&settings).unwrap();
    let settings = settings.join("settings.json");
    let mut server = Server::start(&db);
    let read_catalog = || {
        let output = Command::new(BIN)
            .env("XDG_CONFIG_HOME", dir.path())
            .env_remove("ANTDEV_ROUTER_CONFIG")
            .arg("catalog")
            .output()
            .unwrap();
        assert!(output.status.success());
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let scope = json!({
        "client": "opencode", "session": "visible", "repo": dir.path(),
        "task": "worker", "role": "c0"
    });
    let args = json!({"scope": scope, "available": [
        "gpt-6-luna", "mai-code-2-flash", "inditex/KAIA/deepseek-v4.1-flash",
        "inditex/KAIA/glm-5.3-flash"
    ]});

    let catalog = read_catalog();
    assert_eq!(catalog, ok(server.tool("route_catalog", json!({}))));
    assert_eq!(catalog["hiddenModels"], json!([]));
    let choice = ok(server.tool("route_select", args.clone()));
    assert_eq!(choice["model"], "inditex/KAIA/glm-5.3-flash");
    assert!(choice.get("token").is_none());

    let hidden = json!({"providerID": "github-copilot", "modelID": "inditex/KAIA/glm-5.3-flash"});
    std::fs::write(
        &settings,
        json!({"hiddenModels": [
            hidden, hidden,
            {"providerID": "elsewhere", "modelID": "inditex/KAIA/deepseek-v4.1-flash"},
            {"providerID": "github-copilot", "modelID": "deepseek-v4.1-flash"},
            {"providerID": "openai", "modelID": "gpt-6.1-terra"}
        ]})
        .to_string(),
    )
    .unwrap();
    let catalog = read_catalog();
    assert_eq!(catalog, ok(server.tool("route_catalog", json!({}))));
    assert_eq!(catalog["hiddenModels"], json!([hidden]));

    std::fs::write(&settings, r#"{"hiddenModels":[["SECRET","unexpected"]]}"#).unwrap();
    let error = server.tool("route_select", args.clone());
    assert_eq!(error["isError"], true);
    assert_eq!(
        error["structuredContent"]["code"],
        "invalid_openchamber_settings"
    );
    assert!(!error.to_string().contains("SECRET"));
    let catalog = read_catalog();
    assert_eq!(catalog, ok(server.tool("route_catalog", json!({}))));
    assert!(catalog["openCodeVisibilityError"].is_string());
    assert!(catalog.get("hiddenModels").is_none());
    assert!(!catalog.to_string().contains("SECRET"));
    let codex_scope = json!({
        "client": "codex", "session": "visible", "repo": dir.path(),
        "task": "codex-worker", "role": "c0"
    });
    assert_eq!(
        ok(server.tool("route_select", selection(&codex_scope, false)))["model"],
        "gpt-6.1-terra"
    );

    std::fs::write(&settings, json!({"hiddenModels":[hidden]}).to_string()).unwrap();
    let mut reserve = args;
    reserve["reserve"] = json!(true);
    let choice = ok(server.tool("route_select", reserve));
    assert_eq!(choice["model"], "inditex/KAIA/deepseek-v4.1-flash");
    assert_eq!(choice["attempt"], 1);
    assert!(choice["token"].is_string());
}

#[test]
fn catalog_config_environment_is_shared_and_flag_takes_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let db = d.join("state.sqlite");
    let config = d.join("config.toml");
    let override_config = d.join("override.toml");
    let catalog = r#"
[opencode.c0]
strategy = "priority"
choices = [
  { profile = "custom-worker", model = "team/group/model", effort = "default", provider = "provider" },
]
"#;
    std::fs::write(&config, catalog).unwrap();
    std::fs::write(
        &override_config,
        catalog.replace("custom-worker", "override-worker"),
    )
    .unwrap();
    for (flag, profile) in [
        (None, "custom-worker"),
        (Some(override_config.as_path()), "override-worker"),
    ] {
        let mut command = Command::new(BIN);
        command
            .env("XDG_CONFIG_HOME", d)
            .env("ANTDEV_ROUTER_CONFIG", &config);
        if let Some(flag) = flag {
            command.arg("--config").arg(flag);
        }
        let output = command.arg("catalog").output().unwrap();
        assert!(output.status.success());
        let cli: Value = serde_json::from_slice(&output.stdout).unwrap();
        let mut server = Server::start_configured(&db, flag, Some(&config));
        assert_eq!(cli, ok(server.tool("route_catalog", json!({}))));
        assert_eq!(
            cli["catalog"]["opencode"]["c0"]["choices"][0]["profile"],
            profile
        );
    }
}

#[test]
fn terminal_correction_scope_paths_match_cli_and_mcp() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let other = dir.path().join("other");
    std::fs::create_dir(&repo).unwrap();
    std::fs::create_dir(&other).unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, "not a directory").unwrap();
    let missing = dir.path().join("missing");
    let db = dir.path().join("router.sqlite");
    let mut server = Server::start(&db);
    let canonical = repo.canonicalize().unwrap();
    let scope = scope(&canonical);
    let first = ok(server.tool("route_select", selection(&scope, true)));
    let token = first["token"].as_str().unwrap();
    ok(server.tool(
        "route_report",
        json!({"scope": scope, "token": token, "result": "blocked_terminal"}),
    ));
    let args = [
        "--token",
        token,
        "--cause",
        "erroneous_classification",
        "--supervisor-id",
        "7",
        "--evidence-id",
        "12",
        "--approved",
        "--terminated",
        "--effects-checked",
    ];
    let input = json!({"scope": scope, "token": token, "cause": "erroneous_classification", "supervisor_id": 7, "evidence_id": 12, "approved": true, "terminated": true, "effects_checked": true});
    let config = dir.path().join("routing.toml");
    let scoped_output = |repo: &Path, command: &str, role: &str, extra: &[&str]| {
        Command::new(BIN)
            .current_dir(dir.path())
            .arg("--db")
            .arg(&db)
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
                role,
            ])
            .args(extra)
            .args(config.exists().then_some("--config"))
            .args(config.exists().then_some(&config))
            .output()
            .unwrap()
    };
    let cli_output =
        |repo: &Path, command: &str, extra: &[&str]| scoped_output(repo, command, "commit", extra);
    for path in [&file, &missing] {
        for (command, tool, mut request, extra) in [
            (
                "correct-terminal",
                "route_correct_terminal",
                input.clone(),
                args.as_slice(),
            ),
            (
                "terminal-correction-history",
                "route_terminal_correction_history",
                json!({"scope": scope}),
                &[][..],
            ),
        ] {
            if path == &missing && command == "terminal-correction-history" {
                continue;
            }
            request["scope"]["repo"] = json!(path);
            let response = server.tool(tool, request);
            assert_eq!(response["structuredContent"]["code"], "invalid_arguments");
            assert!(!cli_output(path, command, extra).status.success());
        }
    }
    let mut wrong = input.clone();
    wrong["scope"]["repo"] = json!(other);
    error(server.tool("route_correct_terminal", wrong));
    assert!(
        !cli_output(&other, "correct-terminal", &args)
            .status
            .success()
    );
    assert_eq!(
        cli(&db, &other, "terminal-correction-history", &[]),
        json!({"corrections": []})
    );
    assert_eq!(ok(server.tool("route_terminal_correction_history", json!({"scope": {"client": "codex", "session": "s", "repo": other, "task": "t", "role": "commit"}}))), json!({"corrections": []}));
    let relative = cli_output(Path::new("repo"), "correct-terminal", &args);
    assert!(
        relative.status.success(),
        "{}",
        String::from_utf8_lossy(&relative.stderr)
    );
    let receipt: Value = serde_json::from_slice(&relative.stdout).unwrap();
    assert_eq!(
        ok(server.tool("route_correct_terminal", input.clone())),
        receipt
    );
    let audit = ok(server.tool("route_terminal_correction_history", json!({"scope": scope})));
    let relative_audit = cli_output(Path::new("repo"), "terminal-correction-history", &[]);
    assert!(relative_audit.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&relative_audit.stdout).unwrap(),
        audit
    );
    for (tool, mut request) in [
        ("route_correct_terminal", input.clone()),
        ("route_terminal_correction_history", json!({"scope": scope})),
    ] {
        request["scope"]["repo"] = json!("repo");
        assert_eq!(
            server.tool(tool, request)["structuredContent"]["code"],
            "invalid_arguments"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link = dir.path().join("link");
        symlink(&repo, &link).unwrap();
        assert_eq!(cli(&db, &link, "correct-terminal", &args), receipt);
        assert_eq!(cli(&db, &link, "terminal-correction-history", &[]), audit);
        let mut linked = input.clone();
        linked["scope"]["repo"] = json!(link);
        assert_eq!(
            ok(server.tool("route_correct_terminal", linked.clone())),
            receipt
        );
        assert_eq!(
            ok(server.tool(
                "route_terminal_correction_history",
                json!({"scope": linked["scope"]})
            )),
            audit
        );
        std::fs::remove_file(&link).unwrap();
        symlink(&other, &link).unwrap();
        assert!(
            !cli_output(&link, "correct-terminal", &args)
                .status
                .success()
        );
        error(server.tool("route_correct_terminal", linked.clone()));
        assert_eq!(
            cli(&db, &link, "terminal-correction-history", &[]),
            json!({"corrections": []})
        );
        assert_eq!(
            ok(server.tool(
                "route_terminal_correction_history",
                json!({"scope": linked["scope"]})
            )),
            json!({"corrections": []})
        );
    }
    let mut other_scope = scope.clone();
    other_scope["repo"] = json!(other);
    let reservation = ok(server.tool("route_select", selection(&other_scope, true)));
    ok(server.tool(
        "route_report",
        json!({"scope": other_scope, "token": reservation["token"], "result": "blocked_terminal"}),
    ));
    let mut other_input = input.clone();
    other_input["scope"] = other_scope.clone();
    other_input["token"] = reservation["token"].clone();
    other_input["evidence_id"] = json!(13);
    ok(server.tool("route_correct_terminal", other_input));
    let other_audit = ok(server.tool(
        "route_terminal_correction_history",
        json!({"scope": other_scope}),
    ));
    assert_eq!(other_audit["corrections"][0]["evidence_id"], 13);
    assert_ne!(audit, other_audit);
    drop(server);
    let mut catalog: toml::Value = toml::from_str(antdev_router::DEFAULT).unwrap();
    catalog["codex"].as_table_mut().unwrap().remove("commit");
    std::fs::write(&config, toml::to_string(&catalog).unwrap()).unwrap();
    let mut server = Server::start_with_config(&db, Some(&config));
    let audit_tool = "route_terminal_correction_history";
    let audit_command = "terminal-correction-history";
    assert_eq!(ok(server.tool(audit_tool, json!({"scope": scope}))), audit);
    assert_eq!(
        server.tool("route_correct_terminal", input.clone())["structuredContent"]["code"],
        "unknown_route"
    );
    assert_eq!(
        server.tool("route_select", selection(&scope, true))["structuredContent"]["code"],
        "unknown_route"
    );
    assert!(
        !cli_output(&canonical, "correct-terminal", &args)
            .status
            .success()
    );
    let archived = dir.path().join("archived");
    std::fs::rename(&repo, &archived).unwrap();
    drop(server);
    let mut server = Server::start_with_config(&db, Some(&config));
    let exact = ["--exact-repo"];
    let exact_request = json!({"scope": scope, "exact_repo": true});
    let assert_cli_audit = |extra: &[&str], expected: &Value| {
        let output = cli_output(&canonical, audit_command, extra);
        assert!(output.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            *expected
        );
    };
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(other.canonicalize().unwrap(), &canonical).unwrap();
        assert_cli_audit(&[], &other_audit);
        assert_eq!(
            ok(server.tool(audit_tool, json!({"scope": scope, "exact_repo": false}))),
            other_audit
        );
        assert_cli_audit(&exact, &audit);
        assert_eq!(ok(server.tool(audit_tool, exact_request.clone())), audit);
        std::fs::remove_file(&canonical).unwrap();
    }
    std::fs::write(&canonical, "not a directory").unwrap();
    assert!(!cli_output(&canonical, audit_command, &[]).status.success());
    assert_eq!(
        server.tool(audit_tool, json!({"scope": scope}))["structuredContent"]["code"],
        "invalid_arguments"
    );
    assert_cli_audit(&exact, &audit);
    assert_eq!(ok(server.tool(audit_tool, exact_request.clone())), audit);
    std::fs::remove_file(&canonical).unwrap();
    let mut relative = exact_request.clone();
    relative["scope"]["repo"] = json!("archived");
    assert!(
        !cli_output(Path::new("archived"), audit_command, &exact)
            .status
            .success()
    );
    assert_eq!(
        server.tool(audit_tool, relative)["structuredContent"]["code"],
        "invalid_arguments"
    );
    for remove in [false, true] {
        if remove {
            std::fs::remove_dir(&archived).unwrap();
        }
        assert_eq!(ok(server.tool(audit_tool, json!({"scope": scope}))), audit);
        assert_cli_audit(&[], &audit);
        assert_cli_audit(&exact, &audit);
        assert_eq!(ok(server.tool(audit_tool, exact_request.clone())), audit);
    }
    assert!(
        !cli_output(Path::new("repo"), audit_command, &[])
            .status
            .success()
    );
    for (field, value) in [
        ("repo", json!(archived)),
        ("repo", json!(format!("{}/", canonical.display()))),
        ("client", json!("opencode")),
        ("task", json!("other")),
        ("session", json!("other")),
    ] {
        let mut wrong = scope.clone();
        wrong[field] = value;
        assert_eq!(
            ok(server.tool(audit_tool, json!({"scope": wrong, "exact_repo": true}))),
            json!({"corrections": []})
        );
    }
    let mut wrong = scope.clone();
    wrong["role"] = json!("c3");
    assert_eq!(
        server.tool(audit_tool, json!({"scope": wrong, "exact_repo": true}))["structuredContent"]["code"],
        "role_mismatch"
    );
    let output = scoped_output(&canonical, audit_command, "c3", &exact);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("role mismatch"));
}

#[test]
fn terminal_correction_reuses_single_model_c3_within_budget() {
    let dir = tempfile::tempdir().unwrap();
    let mut scope = scope(dir.path());
    scope["client"] = json!("opencode");
    scope["role"] = json!("c3");
    let mut server = Server::start(&dir.path().join("router.sqlite"));
    let reserve = selection(&scope, true);
    let status = json!({"scope": scope});
    for n in 1..=3 {
        let attempt = ok(server.tool("route_select", reserve.clone()));
        assert_eq!(attempt["attempt"], n);
        assert_eq!(attempt["model"], "gpt-6.2-sol");
        ok(server.tool(
            "route_report",
            json!({"scope": scope, "token": attempt["token"], "result": "blocked_terminal"}),
        ));
        let before = ok(server.tool("route_status", status.clone()));
        let mut reconciled = reserve.clone();
        reconciled["reconciled"] = json!(true);
        error(server.tool("route_select", reconciled));
        let correction = server.tool(
            "route_correct_terminal",
            json!({"scope": scope, "token": attempt["token"], "cause": "erroneous_classification",
                "supervisor_id": 7, "evidence_id": n, "approved": true, "terminated": true, "effects_checked": true}),
        );
        if n < 3 {
            assert_eq!(ok(correction), json!({"corrected": true, "attempt": n}));
        } else {
            error(correction);
            error(server.tool("route_select", reserve.clone()));
        }
        assert_eq!(ok(server.tool("route_status", status.clone())), before);
    }
}

#[test]
fn terminal_correction_cli_mcp_restart_and_race() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let db = repo.join("router.sqlite");
    let scope = scope(repo);
    let status_args = json!({"scope": scope});
    let mut server = Server::start(&db);
    let first = ok(server.tool("route_select", selection(&scope, true)));
    let token = first["token"].as_str().unwrap();
    ok(server.tool(
        "route_report",
        json!({"scope": scope, "token": token, "result": "blocked_terminal"}),
    ));
    let before = ok(server.tool("route_status", status_args.clone()));
    let audit_tool = "route_terminal_correction_history";
    let audit_command = "terminal-correction-history";
    let empty = json!({"corrections": []});
    assert_eq!(ok(server.tool(audit_tool, status_args.clone())), empty);
    assert_eq!(cli(&db, repo, audit_command, &[]), empty);
    error(server.tool("route_select", selection(&scope, true)));
    let input = json!({"scope": scope, "token": token, "cause": "erroneous_classification",
        "supervisor_id": 7, "evidence_id": 12, "approved": true, "terminated": true, "effects_checked": true});
    for (key, value) in [
        ("approved", json!(false)),
        ("terminated", json!(false)),
        ("effects_checked", json!(false)),
        ("cause", json!("denial")),
        ("cause", json!("cancellation")),
        ("cause", json!("signing_failure")),
        ("cause", json!("permission_change")),
        ("evidence_id", json!(0)),
        ("token", json!("wrong")),
    ] {
        let mut bad = input.clone();
        bad[key] = value;
        let result = server.tool("route_correct_terminal", bad);
        assert!(!result.to_string().contains(token));
        error(result);
    }
    for (key, value) in [
        ("client", "opencode"),
        ("session", "wrong"),
        ("role", "c3"),
        ("task", "wrong"),
    ] {
        let mut bad = input.clone();
        bad["scope"][key] = json!(value);
        error(server.tool("route_correct_terminal", bad));
    }
    let args = [
        "--token",
        token,
        "--cause",
        "erroneous_classification",
        "--supervisor-id",
        "7",
        "--evidence-id",
        "12",
        "--approved",
        "--terminated",
        "--effects-checked",
    ];
    let id = server.begin(
        "tools/call",
        tool_params("route_correct_terminal", input.clone()),
    );
    let receipt = cli(&db, repo, "correct-terminal", &args);
    assert_eq!(receipt, json!({"corrected": true, "attempt": 1}));
    assert_eq!(ok(server.receive(id)["result"].clone()), receipt);
    let raw_audit = server.tool(audit_tool, status_args.clone());
    assert!(!raw_audit.to_string().contains(token));
    let audit = ok(raw_audit);
    let timestamp = audit["corrections"][0]["recorded_at"].as_str().unwrap();
    assert_eq!(timestamp.len(), 19);
    assert_eq!(
        audit,
        json!({"corrections": [{"attempt": 1, "cause": "erroneous_classification",
            "recorded_at": timestamp, "supervisor_id": 7, "evidence_id": 12}]})
    );
    assert_eq!(cli(&db, repo, audit_command, &[]), audit);
    let other_repo = tempfile::tempdir().unwrap();
    for (key, value) in [
        ("client", json!("opencode")),
        ("session", json!("other-session")),
        ("repo", json!(other_repo.path())),
        ("task", json!("other-task")),
    ] {
        let mut other = status_args.clone();
        other["scope"][key] = value;
        assert_eq!(ok(server.tool(audit_tool, other)), empty);
    }
    let mut wrong_role = status_args.clone();
    wrong_role["scope"]["role"] = json!("c3");
    let rejected = server.tool(audit_tool, wrong_role);
    error(rejected.clone());
    assert_eq!(rejected["structuredContent"]["code"], "role_mismatch");
    assert!(!rejected.to_string().contains(token));
    assert_eq!(ok(server.tool("route_status", status_args.clone())), before);
    drop(server);
    let mut server = Server::start(&db);
    assert_eq!(
        ok(server.tool("route_correct_terminal", input.clone())),
        receipt
    );
    let mut conflict = input.clone();
    conflict["evidence_id"] = json!(13);
    assert_eq!(
        server.tool("route_correct_terminal", conflict)["structuredContent"]["code"],
        "correction_conflict"
    );
    let second = ok(server.tool("route_select", selection(&scope, true)));
    assert_eq!(second["attempt"], 2);
    assert_eq!(second["model"], first["model"]);
    assert_eq!(
        ok(server.tool("route_correct_terminal", input.clone())),
        receipt
    );
    let mut conflict = input.clone();
    conflict["evidence_id"] = json!(13);
    assert_eq!(
        server.tool("route_correct_terminal", conflict)["structuredContent"]["code"],
        "correction_conflict"
    );
    ok(server.tool(
        "route_report",
        json!({"scope": scope, "token": second["token"], "result": "timeout"}),
    ));
    let mut retry = selection(&scope, true);
    retry["available"] = json!(["gpt-6.1-terra", "gpt-6.2-sol", "gpt-5.6-luna"]);
    retry["reconciled"] = json!(true);
    let third = ok(server.tool("route_select", retry));
    assert_eq!(third["attempt"], 3);
    assert_ne!(third["model"], first["model"]);
    let exhausted = ok(server.tool("route_status", status_args.clone()));
    drop(server);
    let mut server = Server::start(&db);
    assert_eq!(cli(&db, repo, "correct-terminal", &args), receipt);
    assert_eq!(ok(server.tool(audit_tool, status_args.clone())), audit);
    assert_eq!(cli(&db, repo, audit_command, &[]), audit);
    let mut wrong_role = input.clone();
    wrong_role["scope"]["role"] = json!("c3");
    error(server.tool("route_correct_terminal", wrong_role));
    assert_eq!(
        ok(server.tool("route_correct_terminal", input.clone())),
        receipt
    );
    let mut conflict = input;
    conflict["supervisor_id"] = json!(8);
    let rejected = server.tool("route_correct_terminal", conflict);
    assert_eq!(rejected["structuredContent"]["code"], "correction_conflict");
    assert!(!rejected.to_string().contains(token));
    assert_eq!(
        ok(server.tool("route_status", status_args.clone())),
        exhausted
    );
    assert_eq!(
        ok(server.tool("route_status", status_args))["attempts"][0],
        before["attempts"][0]
    );
    let db = rusqlite::Connection::open(db).unwrap();
    let recorded = db
        .query_row(
            "SELECT cause,supervisor_id,evidence_id FROM terminal_corrections",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, u32>(2)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(recorded, ("erroneous_classification".into(), 7, 12));
    assert_eq!(
        db.query_row("SELECT count(*) FROM terminal_corrections", [], |r| r
            .get::<_, u32>(0))
            .unwrap(),
        1
    );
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
fn storage_errors_are_redacted_from_mcp_responses() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("router.sqlite");
    let mut server = Server::start(&path);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("DROP TABLE terminal_corrections").unwrap();

    let result = server.tool(
        "route_terminal_correction_history",
        json!({"scope": scope(dir.path())}),
    );
    error(result.clone());
    assert_eq!(
        result["structuredContent"],
        json!({"code": "storage_error", "message": "Router state operation failed"})
    );
    assert!(!result.to_string().contains("terminal_corrections"));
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
fn reconciles_an_interrupted_dispatch_without_a_worker_binding() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let db = repo.join("router.sqlite");
    let scope = json!({"client":"opencode", "repo":repo, "session":"s", "task":"t", "role":"c2"});
    let mut server = Server::start(&db);
    let mut reserve = selection(&scope, false);
    reserve["dispatch_managed"] = json!(true);
    error(server.tool("route_select", reserve.clone()));
    reserve["reserve"] = json!(true);
    let reserved = ok(server.tool("route_select", reserve));
    let claim = json!({"scope":scope, "attempt":1, "profile":reserved["profile"]});
    assert_eq!(
        ok(server.tool("route_claim_dispatch", claim.clone()))["claimed"],
        true
    );

    let mut reconcile = json!({"scope":scope, "token":reserved["token"], "result":"blocked_terminal",
                               "terminated":true, "effects_checked":false});
    error(server.tool("route_reconcile", reconcile.clone()));
    let status = json!({"scope": scope});
    assert_eq!(
        ok(server.tool("route_status", status.clone()))["attempts"][0]["result"],
        "pending"
    );
    reconcile["effects_checked"] = json!(true);
    ok(server.tool("route_reconcile", reconcile));
    let history = ok(server.tool("route_status", status));
    assert_eq!(history["attempts"][0]["result"], "blocked_terminal");
    assert_eq!(history["attempts"][0]["dispatch"], json!({"claimed":true}));
    error(server.tool("route_claim_dispatch", claim));
}

#[test]
fn cli_and_mcp_share_one_durable_dispatch_claim_and_worker_binding() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let db = repo.join("router.sqlite");
    let scope = json!({"client":"opencode", "repo":repo, "session":"s", "task":"t", "role":"c3"});
    let mut server = Server::start(&db);
    let mut select = selection(&scope, true);
    select["dispatch_managed"] = json!(true);
    select["available"] = json!(["gpt-6.2-sol", "claude-sonnet-5.5"]);
    let reserved = ok(server.tool("route_select", select.clone()));
    let attempt = reserved["attempt"].as_u64().unwrap().to_string();
    let profile = reserved["profile"].as_str().unwrap();
    let token = &reserved["token"];
    let claim = json!({"scope": scope, "attempt": 1, "profile": profile});
    let binding = json!({"scope": scope, "attempt": 1, "worker_session": "child-1"});
    let success = json!({"scope": scope, "token": token, "result": "success"});
    let status = json!({"scope": scope});

    assert_eq!(
        ok(server.tool("route_status", status.clone()))["attempts"][0]["dispatch"],
        json!({"claimed":false})
    );
    error(server.tool("route_bind_worker", binding.clone()));
    error(server.tool("route_report", success.clone()));
    for (field, wrong) in [
        ("client", "codex"),
        ("session", "other-session"),
        ("task", "other-task"),
        ("role", "c2"),
    ] {
        let mut incorrect = claim.clone();
        incorrect["scope"][field] = json!(wrong);
        error(server.tool("route_claim_dispatch", incorrect));
    }
    let mut incorrect = claim.clone();
    incorrect["scope"]["repo"] = json!(repo.parent().unwrap());
    error(server.tool("route_claim_dispatch", incorrect));
    for (field, wrong) in [
        ("token", json!("wrong-token")),
        ("profile", json!("wrong-profile")),
        ("attempt", json!(2)),
    ] {
        let mut incorrect = claim.clone();
        incorrect[field] = wrong;
        error(server.tool("route_claim_dispatch", incorrect));
    }

    let cli = Command::new(BIN)
        .arg("--db")
        .arg(&db)
        .args(["claim-dispatch", "--repo"])
        .arg(repo)
        .args([
            "--client",
            "opencode",
            "--session",
            "s",
            "--task",
            "t",
            "--role",
            "c3",
            "--attempt",
            &attempt,
            "--profile",
            profile,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mcp_claim = ok(server.tool("route_claim_dispatch", claim.clone()));
    let output = cli.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cli_claim: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_ne!(cli_claim["claimed"], mcp_claim["claimed"]);
    assert_eq!(cli_claim["attempt"], 1);
    assert_eq!(mcp_claim["attempt"], 1);

    drop(server);
    let mut server = Server::start(&db);
    assert_eq!(
        ok(server.tool("route_claim_dispatch", claim.clone())),
        json!({"attempt":1,"claimed":false})
    );
    assert_eq!(
        ok(server.tool("route_status", status.clone()))["attempts"][0]["dispatch"],
        json!({"claimed":true})
    );
    error(server.tool("route_report", success));
    let mut invalid_binding = binding.clone();
    invalid_binding["worker_session"] = json!("s");
    error(server.tool("route_bind_worker", invalid_binding));
    let receipt = ok(server.tool("route_bind_worker", binding.clone()));
    assert_eq!(receipt, json!({"attempt":1,"worker_session":"child-1"}));
    assert_eq!(
        ok(server.tool("route_bind_worker", binding.clone())),
        receipt
    );
    let mut conflicting = binding.clone();
    conflicting["worker_session"] = json!("child-2");
    error(server.tool("route_bind_worker", conflicting));
    assert_eq!(
        ok(server.tool("route_status", status.clone()))["attempts"][0]["dispatch"],
        json!({"claimed":true,"worker_session":"child-1"})
    );

    ok(server.tool(
        "route_reconcile",
        json!({"scope":scope, "token":token, "result":"timeout",
               "terminated":true, "effects_checked":true}),
    ));
    error(server.tool("route_claim_dispatch", claim));
    select["reconciled"] = json!(true);
    let next = ok(server.tool("route_select", select));
    assert_eq!(next["attempt"], 2);
    ok(server.tool(
        "route_claim_dispatch",
        json!({"scope":scope, "attempt":2, "token":next["token"], "profile":next["profile"]}),
    ));
    let mut binding = binding;
    binding["attempt"] = json!(2);
    error(server.tool("route_bind_worker", binding.clone()));
    binding["worker_session"] = json!("child-2");
    ok(server.tool("route_bind_worker", binding));
    ok(server.tool(
        "route_report",
        json!({"scope":scope, "token":next["token"], "result":"success"}),
    ));
    let history = ok(server.tool("route_status", status));
    assert_eq!(history["attempts"][0]["result"], "timeout");
    assert_eq!(history["attempts"][1]["result"], "success");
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

#[test]
fn selection_diagnoses_profile_ids_and_reports_catalog_availability() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = Server::start(&dir.path().join("router.sqlite"));
    let scope =
        json!({"client":"opencode", "repo":dir.path(), "session":"s", "task":"t", "role":"c2"});
    let result = server.tool(
        "route_prepare_dispatch",
        json!({"scope":scope,"available":["antdev-worker-c2", "unsupported-model"]}),
    );
    error(result.clone());
    let detail = &result["structuredContent"];
    assert_eq!(detail["code"], "no_eligible_model");
    assert_eq!(detail["profileIds"], json!(["antdev-worker-c2"]));
    assert_eq!(detail["alternatives"][0]["model"], "gpt-6.1-terra");
    assert_eq!(detail["alternatives"][0]["available"], false);
    let selection = ok(server.tool(
        "route_prepare_dispatch",
        json!({"scope":scope,"available":["gpt-6.2-sol", "gpt-6.1-terra"]}),
    ));
    assert_eq!(selection["model"], "gpt-6.1-terra");
    let doctor = ok(server.tool("route_doctor", json!({})));
    assert_eq!(
        doctor["runtimeIdentity"]["version"],
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(doctor["runtimeIdentity"]["skillsFingerprint"], Value::Null);
    assert_eq!(doctor["runtimeIdentity"]["capabilitiesVersion"], 1);
}
