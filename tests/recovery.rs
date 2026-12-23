use serde_json::Value;
use std::process::Command;

fn scoped(
    dir: &std::path::Path,
    command: &str,
    client: &str,
    session: &str,
    repo: &std::path::Path,
    task: &str,
    role: &str,
) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_antdev-router"));
    cmd.current_dir(dir)
        .arg("--db")
        .arg(dir.join("shared.sqlite"))
        .args([command, "--client", client, "--session", session, "--repo"])
        .arg(repo)
        .args(["--task", task, "--role", role]);
    if command == "select" {
        cmd.args([
            "--available",
            "gpt-5.6-luna,gpt-6-luna,gpt-6.1-terra,gpt-6.2-sol,glm-5.3-flash",
        ]);
    }
    cmd
}

#[test]
fn isolates_client_session_repository_and_task() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let other = d.join("other");
    std::fs::create_dir(&other).unwrap();
    let a = ok(scoped(d, "select", "opencode", "s", d, "t", "commit").arg("--reserve"));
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
        ("opencode", "c0", "antdev-worker-c0", "glm-5.3-flash"),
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
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_antdev-router"));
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
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_antdev-router"));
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
            "gpt-6.1-terra,gpt-6.2-sol,gpt-6-luna,glm-5.3-flash",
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
    let reservation = ok(Command::new(env!("CARGO_BIN_EXE_antdev-router"))
        .current_dir(dir.path())
        .args([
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
            "glm-5.3-flash",
            "--reserve",
        ]));
    assert_eq!(reservation["profile"], "commit-worker");
    assert_eq!(reservation["attempt"], 1);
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
}

#[test]
fn codex_and_unknown_models() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_antdev-router"));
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
