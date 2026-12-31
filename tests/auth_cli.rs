//! Exercise the real gateway CLI in a private, otherwise empty workspace.
//! Capture sensitive output in memory and never include it in assertions.
use std::{
    fs::{self, Permissions},
    io::Write,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
};

fn run(dir: &Path, args: &[&str], input: &str, success: bool) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_matter-gw"))
        .arg("auth")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.success(), success);
    if !input.is_empty() {
        for part in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(part).contains(input.trim()));
        }
    }
    if success {
        assert!(output.stderr.is_empty());
    }
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn gateway_owner_can_set_generate_list_and_individually_revoke_keys_offline() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, Permissions::from_mode(0o700)).unwrap();
    let call = |args: &[&str]| run(dir.path(), args, "", true);
    let code = call(&["login"]);
    assert!(code.contains("10 minutes") && code.contains("30 days"));
    let code = code.lines().find(|s| s.starts_with("    ")).unwrap().trim();
    assert_eq!(code.len(), 14);
    let invite = call(&["invite", "One visit", "--raw"]);
    let fragment = invite
        .trim()
        .strip_prefix("http://127.0.0.1:5580/agent#")
        .unwrap();
    assert!(fragment.starts_with("mgwi_") && fragment.len() == 69);
    let status = call(&["status"]);
    assert!(status.contains("1 unclaimed invite") && status.contains("0 active keys"));
    assert!(!status.contains(fragment));
    assert!(
        !fs::read_to_string(state.join("access.json"))
            .unwrap()
            .contains(fragment)
    );
    let invite_id = status
        .lines()
        .find(|s| s.ends_with("One visit"))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    call(&["revoke", invite_id]);
    assert!(!call(&["status"]).contains("One visit"));
    let generated = call(&["connect", "Laptop", "--raw"]);
    let key = generated.trim();
    assert!(key.starts_with("mgw_") && key.len() == 68);
    let manual = format!("{}\r\n", "RandomInputFixture".repeat(3));
    run(dir.path(), &["set-key", "Tablet"], &manual, true);
    run(dir.path(), &["set-key", "Duplicate"], &manual, false);
    run(dir.path(), &["set-key"], "invalid-input", false);
    let status = call(&["status"]);
    assert!(
        status.contains("Laptop") && status.contains("Tablet") && status.contains("2 active keys")
    );
    assert!(status.contains("http://127.0.0.1:5580/mcp"));
    let saved = fs::read_to_string(state.join("access.json")).unwrap();
    for value in [key, manual.trim(), code] {
        assert!(!status.contains(value) && !saved.contains(value));
    }
    let id = status
        .lines()
        .find(|line| line.contains("Laptop"))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    let _ = call(&["revoke", id]);
    let _ = call(&["logout"]);
    let status = call(&["status"]);
    assert!(!status.contains("Laptop") && status.contains("Tablet"));
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(state.join("access.json")).unwrap()).unwrap();
    assert!(saved["code"].is_null() && saved["sessions"].as_array().unwrap().is_empty());
    assert_eq!(fs::read_dir(&state).unwrap().count(), 1);
}
