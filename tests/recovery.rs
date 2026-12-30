use serde_json::Value;
use std::path::Path;
use std::process::Command;

fn router(config_home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_antdev-router"));
    command
        .env("XDG_CONFIG_HOME", config_home)
        .env_remove("ANTDEV_ROUTER_CONFIG");
    command
}

#[test]
fn doctor_validates_the_builtin_catalog_without_opening_state() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("attempts.sqlite");
    let result = ok(router(dir.path())
        .current_dir(dir.path())
        .arg("--db")
        .arg(&db)
        .arg("doctor"));
    assert_eq!(result["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(result["clients"], serde_json::json!(["codex", "opencode"]));
    assert_eq!(result["dispatch_claims"], true);
    assert!(!db.exists());
}

fn scoped(
    dir: &std::path::Path,
    command: &str,
    client: &str,
    session: &str,
    repo: &std::path::Path,
    task: &str,
    role: &str,
) -> Command {
    let mut cmd = router(dir);
    cmd.current_dir(dir)
        .arg("--db")
        .arg(dir.join("shared.sqlite"))
        .args([command, "--client", client, "--session", session, "--repo"])
        .arg(repo)
        .args(["--task", task, "--role", role]);
    if command == "select" {
        cmd.args([
            "--available",
            "gpt-5.6-luna,gpt-6-luna,gpt-6.1-terra,gpt-6.2-sol,inditex/KAIA/glm-5.3-flash",
        ]);
    }
    cmd
}

#[test]
fn cli_managed_dispatch_persists_claim_and_binding_across_invocations() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let cli = |name| scoped(d, name, "opencode", "s", d, "t", "c2");
    fails(cli("select").arg("--dispatch-managed"), "--reserve");
    let reserved = ok(cli("select").args(["--reserve", "--dispatch-managed"]));
    let profile = reserved["profile"].as_str().unwrap();
    let token = reserved["token"].as_str().unwrap();
    let claim = || {
        let mut command = cli("claim-dispatch");
        command.args(["--attempt", "1", "--profile", profile, "--token", token]);
        command
    };
    assert_eq!(ok(&mut claim())["claimed"], true);
    assert_eq!(ok(&mut claim())["claimed"], false);
    let bind = ["--attempt", "1", "--worker-session", "child-cli"];
    assert_eq!(
        ok(cli("bind-worker").args(bind))["worker_session"],
        "child-cli"
    );
    assert_eq!(
        ok(cli("bind-worker").args(bind))["worker_session"],
        "child-cli"
    );
    assert_eq!(
        ok(&mut cli("status"))[0]["dispatch"]["worker_session"],
        "child-cli"
    );
    ok(cli("report").args(["--token", token, "--result", "success"]));
    fails(&mut claim(), "unknown or closed managed reservation");
}

#[test]
fn legacy_pending_attempt_is_never_promoted_to_managed_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let repo = d.canonicalize().unwrap();
    let session = serde_json::json!(["opencode", repo, "s"]).to_string();
    let task = serde_json::json!([session, "t"]).to_string();
    let db = rusqlite::Connection::open(d.join("shared.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE attempts(task TEXT, session TEXT, role TEXT, n INTEGER, model TEXT, provider TEXT,
        token TEXT UNIQUE, result TEXT, PRIMARY KEY(task,n), UNIQUE(task,model));")
        .unwrap();
    db.execute(
        "INSERT INTO attempts VALUES(?,?,'c3',1,'gpt-6.1-terra','github-copilot','legacy-token','pending')",
        [&task, &session],
    ).unwrap();
    drop(db);

    let cli = |name| scoped(d, name, "opencode", "s", d, "t", "c3");
    fails(
        cli("claim-dispatch").args(["--attempt", "1", "--profile", "profile"]),
        "unknown or closed managed reservation",
    );
    let history = ok(&mut cli("status"));
    assert_eq!(history[0]["token"], "legacy-token");
    assert!(history[0].get("dispatch").is_none());
    assert_eq!(
        ok(cli("report").args(["--token", "legacy-token", "--result", "success"]))["result"],
        "success"
    );
}

#[test]
fn isolates_client_session_repository_and_task() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let other = d.join("other");
    std::fs::create_dir(&other).unwrap();
    let a = ok(scoped(d, "select", "opencode", "s", d, "t", "commit").arg("--reserve"));
    fails(
        &mut scoped(
            d,
            "terminal-correction-history",
            "opencode",
            "s",
            d,
            "t",
            "c3",
        ),
        "role mismatch",
    );
    for (client, session, repo, task) in [
        ("codex", "s", d, "t"),
        ("opencode", "other", d, "t"),
        ("opencode", "s", other.as_path(), "t"),
        ("opencode", "s", d, "other"),
    ] {
        assert!(
            ok(&mut scoped(
                d, "status", client, session, repo, task, "commit"
            ))
            .as_array()
            .unwrap()
            .is_empty()
        );
        fails(
            scoped(d, "report", client, session, repo, task, "commit").args([
                "--token",
                a["token"].as_str().unwrap(),
                "--result",
                "success",
            ]),
            "unknown",
        );
        let selection =
            ok(scoped(d, "select", client, session, repo, task, "commit").arg("--reserve"));
        assert_eq!(selection["attempt"], 1);
    }
    assert_eq!(
        ok(&mut scoped(d, "status", "opencode", "s", d, "t", "commit"))[0]["result"],
        "pending"
    );
}

#[test]
fn blocked_is_terminal_and_cannot_be_reported_twice() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let a = ok(cli(d, "select", "blocked").arg("--reserve"));
    finish(d, "blocked", &a, "blocked");
    fails(&mut cli(d, "select", "blocked"), "terminal");
    fails(
        cli(d, "report", "blocked").args([
            "--token",
            a["token"].as_str().unwrap(),
            "--result",
            "success",
        ]),
        "closed",
    );
    assert_eq!(ok(&mut cli(d, "status", "blocked"))[0]["result"], "blocked");
}

#[test]
fn routes_all_worker_roles_for_both_clients() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    for (client, role, profile, model) in [
        (
            "opencode",
            "c0",
            "antdev-worker-c0",
            "inditex/KAIA/glm-5.3-flash",
        ),
        ("opencode", "c1", "antdev-worker-c1", "gpt-6-luna"),
        ("opencode", "c2", "antdev-worker-c2", "gpt-6.1-terra"),
        ("opencode", "c3", "antdev-worker-c3", "gpt-6.2-sol"),
        ("opencode", "synthesis", "antdev-synthesizer", "gpt-6.2-sol"),
        ("codex", "c0", "antdev_worker", "gpt-5.6-luna"),
        ("codex", "c1", "antdev_worker", "gpt-6-luna"),
        ("codex", "c2", "antdev_worker", "gpt-6.1-terra"),
        ("codex", "c3", "antdev_worker", "gpt-6.2-sol"),
        ("codex", "synthesis", "antdev_synthesizer", "gpt-6.2-sol"),
    ] {
        let choice = ok(scoped(d, "select", client, "s", d, role, role).arg("--reserve"));
        assert_eq!(choice["profile"], profile);
        assert_eq!(choice["model"], model);
        assert_eq!(choice["attempt"], 1);
        assert_eq!(
            ok(&mut scoped(d, "status", client, "s", d, role, role))[0]["result"],
            "pending"
        );
    }
}

#[test]
fn memory_database_allows_preview_but_rejects_reservation() {
    let dir = tempfile::tempdir().unwrap();
    let command = |reserve: bool| {
        let mut cmd = router(dir.path());
        cmd.current_dir(dir.path()).args([
            "--db",
            ":memory:",
            "select",
            "--client",
            "opencode",
            "--session",
            "s",
            "--task",
            "t",
            "--role",
            "commit",
            "--available",
            "gpt-6.1-terra",
        ]);
        if reserve {
            cmd.arg("--reserve");
        }
        cmd
    };
    assert!(ok(&mut command(false)).get("token").is_none());
    fails(&mut command(true), "persistent database");
}

fn cli(dir: &std::path::Path, command: &str, task: &str) -> Command {
    let mut cmd = router(dir);
    cmd.current_dir(dir).args([
        "--db",
        "state.sqlite",
        command,
        "--client",
        "opencode",
        "--role",
        "commit",
        "--task",
        task,
        "--session",
        "one",
    ]);
    if command == "select" {
        cmd.args([
            "--available",
            "gpt-6.1-terra,gpt-6.2-sol,gpt-6-luna,inditex/KAIA/glm-5.3-flash",
        ]);
    }
    cmd
}
fn ok(cmd: &mut Command) -> Value {
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn fails(cmd: &mut Command, why: &str) {
    let out = cmd.output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains(why));
}
fn finish(dir: &std::path::Path, task: &str, a: &Value, result: &str) {
    ok(cli(dir, "report", task).args([
        "--token",
        a["token"].as_str().unwrap(),
        "--result",
        result,
    ]));
}

fn correction(dir: &std::path::Path, task: &str, attempt: &Value) -> Command {
    let mut command = cli(dir, "correct-terminal", task);
    command.args([
        "--token",
        attempt["token"].as_str().unwrap(),
        "--cause",
        "erroneous_classification",
        "--supervisor-id",
        "4",
        "--evidence-id",
        "5",
        "--approved",
        "--terminated",
        "--effects-checked",
    ]);
    command
}

#[test]
fn terminal_correction_additive_migration_and_reservation_budget() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let old = ok(cli(d, "select", "old-terminal").arg("--reserve"));
    finish(d, "old-terminal", &old, "blocked_terminal");
    let before = ok(&mut cli(d, "status", "old-terminal"));
    let db = rusqlite::Connection::open(d.join("state.sqlite")).unwrap();
    db.execute_batch("DROP TABLE terminal_corrections;")
        .unwrap();
    assert_eq!(
        ok(cli(d, "terminal-correction-history", "old-terminal")
            .arg("--repo")
            .arg(d)),
        serde_json::json!({"corrections": []})
    );
    assert_eq!(ok(&mut cli(d, "status", "old-terminal")), before);
    fails(&mut cli(d, "select", "old-terminal"), "terminal");
    let blocked = ok(cli(d, "select", "old-blocked").arg("--reserve"));
    finish(d, "old-blocked", &blocked, "blocked");
    fails(&mut correction(d, "old-blocked", &blocked), "not resumable");
    let receipt = ok(&mut correction(d, "old-terminal", &old));
    let second = ok(cli(d, "select", "old-terminal").arg("--reserve"));
    assert_eq!(second["attempt"], 2);
    assert_eq!(ok(&mut correction(d, "old-terminal", &old)), receipt);
    finish(d, "old-terminal", &second, "timeout");
    let third = ok(cli(d, "select", "old-terminal").args(["--reserve", "--reconciled"]));
    assert_eq!(third["attempt"], 3);
    assert_eq!(second["model"], old["model"]);
    assert_ne!(third["model"], old["model"]);
    assert_eq!(ok(&mut correction(d, "old-terminal", &old)), receipt);
    finish(d, "old-terminal", &third, "blocked_terminal");
    fails(
        &mut correction(d, "old-terminal", &third),
        "budget exhausted",
    );
    assert_eq!(ok(&mut cli(d, "status", "old-terminal"))[0], before[0]);
}

#[test]
fn correction_history_prepare_failure_is_reported_without_mutating_attempts() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    antdev_router::init(&db).unwrap();
    let scope = antdev_router::Scope {
        client: "opencode".into(),
        session: "session".into(),
        task: "task".into(),
        role: "commit".into(),
        repo: "repo".into(),
    };
    db.execute_batch("DROP TABLE terminal_corrections").unwrap();
    let error = antdev_router::terminal_correction_history(&db, &scope).unwrap_err();
    assert!(error.to_string().contains("no such table"));
    let attempts: i64 = db
        .query_row("SELECT count(*) FROM attempts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(attempts, 0);
    antdev_router::init(&db).unwrap();
    assert!(
        antdev_router::terminal_correction_history(&db, &scope)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn reservation_insert_failure_rolls_back_after_terminal_correction() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let first = ok(cli(d, "select", "insert-failure").arg("--reserve"));
    finish(d, "insert-failure", &first, "blocked_terminal");
    ok(&mut correction(d, "insert-failure", &first));
    let before = ok(&mut cli(d, "status", "insert-failure"));
    let history_before = ok(&mut cli(d, "terminal-correction-history", "insert-failure"));
    let db = rusqlite::Connection::open(d.join("state.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TABLE insert_audit(value INTEGER);
        CREATE TRIGGER reject_reservation AFTER INSERT ON attempts BEGIN
        INSERT INTO insert_audit VALUES(1);
        SELECT RAISE(ABORT, 'reservation rejected'); END;",
    )
    .unwrap();
    let output = cli(d, "select", "insert-failure")
        .arg("--reserve")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("reservation rejected"));
    assert!(!error.contains(first["token"].as_str().unwrap()));
    let audit: i64 = db
        .query_row("SELECT count(*) FROM insert_audit", [], |r| r.get(0))
        .unwrap();
    assert_eq!(audit, 0);
    assert_eq!(ok(&mut cli(d, "status", "insert-failure")), before);
    assert_eq!(
        ok(&mut cli(d, "terminal-correction-history", "insert-failure")),
        history_before
    );
    assert!(
        !history_before
            .to_string()
            .contains(first["token"].as_str().unwrap())
    );
    db.execute_batch("DROP TRIGGER reject_reservation").unwrap();
    let second = ok(cli(d, "select", "insert-failure").arg("--reserve"));
    assert_eq!(second["attempt"], 2);
}

#[test]
fn failed_legacy_migration_rolls_back_schema_and_data() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE attempts(task TEXT, session TEXT, role TEXT, n INTEGER, model TEXT, provider TEXT,
        token TEXT UNIQUE, result TEXT, PRIMARY KEY(task,n), UNIQUE(task,model));
        CREATE TABLE legacy_blocks(token TEXT PRIMARY KEY NOT NULL, cause TEXT, evidence TEXT);
        INSERT INTO attempts VALUES('task','session','role',1,'model','provider','duplicate','blocked');
        INSERT INTO legacy_blocks(token) VALUES('duplicate');").unwrap();

    assert!(antdev_router::init(&db).is_err());
    let result: String = db
        .query_row(
            "SELECT result FROM attempts WHERE token='duplicate'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(result, "blocked");
    let renamed: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name='legacy_attempts'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(renamed, 0);
    let corrections: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name='terminal_corrections'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(corrections, 0);
}

#[test]
fn terminal_correction_and_reserve_serialize() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let task = "correction-race";
    let first = ok(cli(d, "select", task).arg("--reserve"));
    finish(d, task, &first, "blocked_terminal");
    let barrier = std::sync::Barrier::new(2);
    let selection = std::thread::scope(|scope| {
        let reserve = scope.spawn(|| {
            barrier.wait();
            cli(d, "select", task).arg("--reserve").output().unwrap()
        });
        barrier.wait();
        assert_eq!(ok(&mut correction(d, task, &first))["attempt"], 1);
        reserve.join().unwrap()
    });
    let second = if selection.status.success() {
        serde_json::from_slice(&selection.stdout).unwrap()
    } else {
        assert!(String::from_utf8_lossy(&selection.stderr).contains("pending or terminal task"));
        ok(cli(d, "select", task).arg("--reserve"))
    };
    assert_eq!(second["attempt"], 2);
    assert_eq!(ok(&mut correction(d, task, &first))["attempt"], 1);
    assert_eq!(ok(&mut cli(d, "status", task)).as_array().unwrap().len(), 2);
}

#[test]
fn corrected_review_preserves_history_and_budget() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let db = rusqlite::Connection::open(d.join("state.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE attempts(task TEXT, session TEXT, role TEXT, n INTEGER, model TEXT, provider TEXT,
        token TEXT UNIQUE DEFAULT (lower(hex(randomblob(16)))), result TEXT DEFAULT 'pending',
        PRIMARY KEY(task,n), UNIQUE(task,model));
        INSERT INTO attempts(task,n,token,result) VALUES('legacy',1,'old','blocked');").unwrap();
    let mut model = Value::Null;
    for n in 1..=3 {
        let a = ok(cli(d, "select", "review").arg("--reserve"));
        assert_eq!(a["attempt"], n);
        if n == 1 {
            model = a["model"].clone();
        }
        assert_eq!(model, a["model"]);
        finish(d, "review", &a, "blocked_recoverable");
        let resume = |task| {
            let mut cmd = cli(d, "resume", task);
            cmd.args([
                "--token",
                a["token"].as_str().unwrap(),
                "--terminated",
                "--effects-checked",
                "--evidence",
                "Review refreshed",
            ]);
            cmd
        };
        fails(&mut resume("other"), "not resumable");
        if n == 3 {
            fails(&mut resume("review"), "budget");
            break;
        }
        fails(
            cli(d, "select", "review").args(["--reserve", "--reconciled"]),
            "terminal",
        );
        let children = [0, 1].map(|_| {
            resume("review")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        });
        let results = children.map(|p| p.wait_with_output().unwrap());
        assert_eq!(results.iter().filter(|o| o.status.success()).count(), 1);
    }
    let history = ok(&mut cli(d, "status", "review"));
    assert_eq!(history[0]["evidence"], "Review refreshed");
    assert_eq!(history[0]["result"], "blocked_recoverable");
    assert_eq!(
        db.query_row("SELECT result FROM attempts WHERE token='old'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        "blocked"
    );
}

#[test]
fn terminal_results_cannot_resume() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    for result in ["success", "blocked", "blocked_terminal", "timeout"] {
        let a = ok(cli(d, "select", result).arg("--reserve"));
        finish(d, result, &a, result);
        fails(
            cli(d, "resume", result).args([
                "--token",
                a["token"].as_str().unwrap(),
                "--terminated",
                "--effects-checked",
                "--evidence",
                "Review refreshed",
            ]),
            "not resumable",
        );
    }
}

#[test]
fn restart_and_budget() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    assert!(ok(&mut cli(d, "select", "a")).get("token").is_none());
    for (i, p) in [
        "commit-worker-terra",
        "commit-worker-sol",
        "commit-worker-luna",
    ]
    .iter()
    .enumerate()
    {
        let a = ok(cli(d, "select", "a").args(["--reserve", "--reconciled"]));
        assert_eq!(a["profile"], *p);
        if i == 2 {
            assert_eq!(a["model"], "gpt-6-luna");
            assert_eq!(a["effort"], "high");
            assert_eq!(a["provider"], "github-copilot");
        }
        assert_eq!(a["attempt"], i + 1);
        fails(
            cli(d, "select", "a").args(["--reserve", "--reconciled"]),
            if i == 2 { "budget" } else { "pending" },
        );
        fails(
            cli(d, "report", "a").args(["--token", "wrong", "--result", "success"]),
            "unknown",
        );
        finish(d, "a", &a, "provider-error");
        if i == 0 {
            fails(cli(d, "select", "a").arg("--reserve"), "reconcile");
        }
    }
    fails(&mut cli(d, "select", "a"), "budget");
    assert_eq!(ok(&mut cli(d, "status", "a")).as_array().unwrap().len(), 3);
}

#[test]
fn selects_glm_when_earlier_signers_are_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let reservation = ok(router(dir.path()).current_dir(dir.path()).args([
        "--db",
        "state.sqlite",
        "select",
        "--client",
        "opencode",
        "--session",
        "s",
        "--task",
        "t",
        "--role",
        "commit",
        "--available",
        "inditex/KAIA/glm-5.3-flash",
        "--reserve",
    ]));
    assert_eq!(reservation["profile"], "commit-worker");
    assert_eq!(reservation["attempt"], 1);
}

#[test]
fn full_glm_id_keeps_prior_attempt_exclusions_and_session_quarantine() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let old_config = d.join("prior.toml");
    std::fs::write(&old_config, r#"
[opencode.commit]
choices = [
  { profile = "commit-worker", model = "glm-5.3-flash", effort = "default", provider = "github-copilot" },
]
"#).unwrap();
    for task in ["legacy-a", "legacy-b"] {
        let reservation = ok(router(d)
            .current_dir(d)
            .arg("--config")
            .arg(&old_config)
            .args([
                "--db",
                "state.sqlite",
                "select",
                "--client",
                "opencode",
                "--session",
                "one",
                "--task",
                task,
                "--role",
                "commit",
                "--available",
                "glm-5.3-flash",
                "--reserve",
            ]));
        finish(d, task, &reservation, "timeout");
        assert_eq!(ok(&mut cli(d, "status", task))[0]["model"], "glm-5.3-flash");
        let probe = |task: &str| {
            let mut command = router(d);
            command.current_dir(d).args([
                "--db",
                "state.sqlite",
                "select",
                "--client",
                "opencode",
                "--session",
                "one",
                "--task",
                task,
                "--role",
                "commit",
                "--available",
                "inditex/KAIA/glm-5.3-flash",
            ]);
            command
        };
        fails(&mut probe(task), "no eligible model");
        if task == "legacy-a" {
            assert_eq!(ok(&mut probe("new"))["model"], "inditex/KAIA/glm-5.3-flash");
        } else {
            fails(&mut probe("new"), "no eligible model");
        }
    }
}

#[test]
fn openchamber_home_fallback_and_invalid_settings_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let settings = d.join(".config/openchamber");
    std::fs::create_dir_all(&settings).unwrap();
    let settings = settings.join("settings.json");
    let selection = || {
        let mut command = cli(d, "select", "visibility");
        command.env_remove("XDG_CONFIG_HOME").env("HOME", d);
        command
    };
    assert_eq!(ok(&mut selection())["profile"], "commit-worker-terra");
    std::fs::write(&settings, r#"{"unrelatedPreference":true}"#).unwrap();
    assert_eq!(ok(&mut selection())["profile"], "commit-worker-terra");
    std::fs::write(
        &settings,
        r#"{"hiddenModels":[
        {"providerID":"github-copilot","modelID":"gpt-6.1-terra"}
    ]}"#,
    )
    .unwrap();
    assert_eq!(
        ok(selection().arg("--reserve"))["profile"],
        "commit-worker-sol"
    );
    std::fs::write(&settings, r#"{"hiddenModels":null}"#).unwrap();
    fails(
        selection().arg("--reserve"),
        "cannot read valid OpenChamber model visibility settings",
    );
}

#[test]
fn priority_strategy_and_model_id_validation() {
    let valid = r#"
[opencode.c0]
strategy = "priority"
choices = [
    { profile = "worker", model = "org/team/model", effort = "default", provider = "provider" },
]
"#;
    assert!(antdev_router::parse(valid).is_ok());
    assert!(antdev_router::parse(&valid.replace("priority", "unsupported")).is_err());
    for model in [
        "org//model",
        "/org/model",
        "org/model/",
        "org/a model",
        "model#high",
    ] {
        assert!(antdev_router::parse(&valid.replace("org/team/model", model)).is_err());
    }
}

#[test]
fn concurrent_reservation_and_terminal_result() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let children: Vec<_> = (0..2)
        .map(|_| {
            cli(d, "select", "a")
                .arg("--reserve")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let out: Vec<_> = children
        .into_iter()
        .map(|p| p.wait_with_output().unwrap())
        .collect();
    assert_eq!(out.iter().filter(|o| o.status.success()).count(), 1);
    assert!(
        out.iter()
            .any(|o| String::from_utf8_lossy(&o.stderr).contains("pending"))
    );
    let status = ok(&mut cli(d, "status", "a"));
    finish(d, "a", &status[0], "success");
    fails(&mut cli(d, "select", "a"), "terminal");
    fails(
        cli(d, "report", "a").args([
            "--token",
            status[0]["token"].as_str().unwrap(),
            "--result",
            "success",
        ]),
        "closed",
    );
}

#[test]
fn quarantine_and_provider_limit() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let corrected = ok(cli(d, "select", "corrected").arg("--reserve"));
    finish(d, "corrected", &corrected, "blocked_terminal");
    ok(&mut correction(d, "corrected", &corrected));
    assert_eq!(
        ok(&mut cli(d, "select", "corrected"))["model"],
        corrected["model"]
    );
    for task in ["one", "two"] {
        let a = ok(cli(d, "select", task).arg("--reserve"));
        finish(d, task, &a, "timeout");
    }
    assert_eq!(
        ok(&mut cli(d, "select", "three"))["profile"],
        "commit-worker-sol"
    );
    for _ in 0..2 {
        let a = ok(cli(d, "select", "three").args(["--reserve", "--reconciled"]));
        finish(d, "three", &a, "rate-limit");
    }
    fails(&mut cli(d, "select", "four"), "no eligible");
    fails(
        cli(d, "select", "corrected").arg("--reserve"),
        "no eligible",
    );
    assert_eq!(
        ok(&mut cli(d, "status", "corrected"))
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn codex_and_unknown_models() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = router(dir.path());
    c.current_dir(dir.path()).args([
        "--db",
        "state.sqlite",
        "select",
        "--client",
        "codex",
        "--role",
        "commit",
        "--session",
        "s",
        "--task",
        "t",
        "--available",
        "gpt-6.2-sol",
    ]);
    assert_eq!(ok(&mut c)["profile"], "default");
    assert!(antdev_router::parse("[codex.commit]\nchoices=[]").is_err());
    assert!(antdev_router::parse("invalid").is_err());
}
