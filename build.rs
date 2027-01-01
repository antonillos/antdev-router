use std::process::Command;

fn main() {
    if let Some(revision) = git_revision() {
        println!("cargo:rustc-env=ANTDEV_ROUTER_REVISION={revision}");
    }
    let output = build_stamp().expect("could not run the UTC date command");
    assert!(output.status.success(), "UTC date command failed");
    let date = String::from_utf8(output.stdout).expect("date must be UTF-8");
    println!("cargo:rustc-env=ANTDEV_ROUTER_BUILD_DATE={}", date.trim());
}

fn git_output(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
}

fn git_revision() -> Option<String> {
    let root = std::fs::canonicalize(git_output(&["rev-parse", "--show-toplevel"])?).ok()?;
    let manifest = std::fs::canonicalize(std::env::var_os("CARGO_MANIFEST_DIR")?).ok()?;
    if root != manifest {
        return None;
    }
    for name in ["HEAD", "packed-refs"] {
        if let Some(path) = git_output(&["rev-parse", "--git-path", name]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    if let Some(reference) = git_output(&["symbolic-ref", "-q", "HEAD"])
        && let Some(path) = git_output(&["rev-parse", "--git-path", &reference])
    {
        println!("cargo:rerun-if-changed={path}");
    }
    let revision = git_output(&["rev-parse", "HEAD"])?;
    if matches!(revision.len(), 40 | 64) && revision.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(revision)
    } else {
        None
    }
}

#[cfg(not(windows))]
fn build_stamp() -> std::io::Result<std::process::Output> {
    Command::new("date")
        .args(["-u", "+%Y.%m.%d.%H.%M"])
        .output()
}

#[cfg(windows)]
fn build_stamp() -> std::io::Result<std::process::Output> {
    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[DateTime]::UtcNow.ToString('yyyy.MM.dd.HH.mm', [Globalization.CultureInfo]::InvariantCulture)",
        ])
        .output()
}
