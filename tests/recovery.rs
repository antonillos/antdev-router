use serde_json::Value;
use std::process::Command;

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
        cmd.args(["--available", "gpt-6.1-terra,gpt-6.2-sol,glm-5.3-flash"]);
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
fn restart_and_budget() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    assert!(ok(&mut cli(d, "select", "a")).get("token").is_none());
    for (i, p) in ["commit-worker-terra", "commit-worker-sol", "commit-worker"]
        .iter()
        .enumerate()
    {
        let a = ok(cli(d, "select", "a").args(["--reserve", "--reconciled"]));
        assert_eq!(a["profile"], *p);
        assert_eq!(a["attempt"], i + 1);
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
