//! Exercise the shipped binary with a real MCP handshake. No radio, account,
//! pairing credentials, gateway state or app-server installation needed.
use std::{
    collections::BTreeMap,
    io::Write,
    process::{Command, Stdio},
};

use anyhow::Result;
use serde_json::{Value, json};

#[test]
fn stdio_discovery_and_offline_edits_leave_an_empty_workspace_empty() -> Result<()> {
    for protocol in ["2024-11-05", "2025-03-26", "2025-11-25", "2026-07-28"] {
        check_offline(protocol, true)?;
        check_offline(protocol, false)?;
    }
    Ok(())
}

// The server accepts four concurrent operations. Exercise the legacy and
// named formats separately so bursts cannot hit the busy response instead.
fn check_offline(protocol: &str, named: bool) -> Result<()> {
    let stateless = protocol == "2026-07-28";
    let dir = tempfile::tempdir()?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_matter-gw"))
        .arg("mcp")
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    for mut request in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion":protocol,"capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
                "name":"create_rule","arguments":{"rule":{"name":"Private fixture name",
                  "when":{"button":"7-2","presses":1},"then":{"power":"4-1","state":"on"}}}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{
                "name":"pair","arguments":{"code":"Private fixture code"}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{
                "name":"validate_rule","arguments":{"rule":{
                    "when":{"power":"4-1","on":false},
                    "then":{"notify":["slack"],"message":"Private fixture text"}}}}}),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{
                "name":"create_rule","arguments":{"rule":{
                    "when":{"motion":"5-2","occupied":false},
                    "then":{"notify":["Private fixture path"]}}}}}),
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{
                "name":"validate_rule","arguments":{"catalog_version":"1234567890abcdef","rule":{
                    "when":{"device":"Private fixture switch","button":"OFF","event":"single_press"},
                    "then":{"turn_off":"Private fixture lamp"}}}}}),
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{
                "name":"create_rule","arguments":{"rule":{
                    "when":{"device":"Private fixture door","event":"opened"},
                    "then":{"turn_on":"Private fixture lamp"}}}}}),
        json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{
                "name":"update_rule","arguments":{"catalog_version":"1234567890abcdef",
                    "id":"1234567890abcdef","version":"fedcba0987654321","rule":{
                    "when":{"device":"Private fixture motion","event":"motion_detected"},
                    "then":{"turn_on":"Private fixture lamp","off_after_clear_seconds":90}}}}}),
    ] {
        match request["id"].as_u64() {
            Some(3 | 5 | 6) if named => continue,
            Some(7..=9) if !named => continue,
            _ => (),
        }
        if stateless {
            if !matches!(request["id"].as_u64(), Some(2..=9)) {
                continue;
            }
            request["params"]["_meta"] = json!({
                "io.modelcontextprotocol/protocolVersion":protocol,
                "io.modelcontextprotocol/clientInfo":{"name":"fixture","version":"1"},
                "io.modelcontextprotocol/clientCapabilities":{}
            });
        }
        writeln!(input, "{request}")?;
    }
    drop(input);
    let output = child.wait_with_output()?;
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(!stdout.contains("Private fixture"));
    let mut replies = BTreeMap::new();
    for line in stdout.lines() {
        let msg: Value = serde_json::from_str(line)?;
        assert_eq!(msg["jsonrpc"], "2.0");
        assert!(
            replies
                .insert(msg["id"].as_u64().unwrap(), msg["result"].clone())
                .is_none()
        );
    }
    if stateless {
        assert_eq!(replies.len(), 5);
    } else {
        assert_eq!(replies.len(), 6);
        assert_eq!(replies[&1]["protocolVersion"], protocol);
        assert_eq!(replies[&1]["serverInfo"]["name"], "matter-gw");
        let instructions = replies[&1]["instructions"].as_str().unwrap();
        for term in [
            "catalog_version",
            "rule_events",
            "rule_actions",
            "stop without making changes",
            "Do not edit code",
        ] {
            assert!(instructions.contains(term), "{term}");
        }
    }
    let tools = replies[&2]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 8);
    let validate = tools.iter().find(|t| t["name"] == "validate_rule").unwrap();
    let model = &validate["inputSchema"]["properties"]["rule"];
    let rule = &model["properties"];
    assert_eq!(model["required"], json!(["when", "then"]));
    assert_eq!(rule["when"]["required"], json!(["device", "event"]));
    assert_eq!(rule["when"]["properties"]["button"]["type"], "string");
    assert_eq!(rule["name"]["type"], "string");
    assert_eq!(rule["then"]["properties"]["turn_on"]["type"], "string");
    assert_eq!(rule["then"]["properties"]["turn_off"]["type"], "string");
    assert_eq!(
        rule["then"]["properties"]["off_after_clear_seconds"]["maximum"],
        86400
    );
    let events = rule["when"]["properties"]["event"]["enum"]
        .as_array()
        .unwrap();
    for value in [
        "single_press",
        "double_press",
        "opened",
        "closed",
        "motion_detected",
        "motion_cleared",
        "turned_on",
        "turned_off",
        "became_true",
        "became_false",
    ] {
        assert!(events.contains(&json!(value)), "{value}");
    }
    assert_eq!(
        rule["then"]["properties"]["notify"]["items"]["enum"],
        json!(["slack", "script"])
    );
    for tool in tools {
        let hints = &tool["annotations"];
        assert_eq!(
            hints["openWorldHint"],
            !hints["readOnlyHint"].as_bool().unwrap()
        );
        if matches!(
            tool["name"].as_str(),
            Some("validate_rule" | "create_rule" | "update_rule")
        ) {
            let schema = &tool["inputSchema"];
            assert_eq!(&schema["properties"]["rule"], model);
            assert_eq!(
                schema["properties"]["catalog_version"]["pattern"],
                "^[0-9a-f]{16}$"
            );
            let required = schema["required"].as_array().unwrap();
            assert!(
                required.contains(&json!("rule")) && required.contains(&json!("catalog_version"))
            );
            for key in ["id", "version"] {
                assert_eq!(
                    required.contains(&json!(key)),
                    tool["name"] == "update_rule"
                );
            }
            // Clients that derive types from partial unions silently lose fields.
            for unsupported in ["oneOf", "anyOf", "allOf"] {
                assert!(!schema.to_string().contains(unsupported));
            }
        }
    }
    assert!(
        !tools
            .iter()
            .any(|t| t["name"] == "pair" || t["name"] == "power")
    );
    for id in if named { [7, 9] } else { [3, 5] } {
        assert_eq!(replies[&id]["isError"], true);
        assert!(
            replies[&id]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Gateway unavailable")
        );
    }
    assert_eq!(replies[&4]["isError"], true);
    let (invalid, expected) = if named {
        (8, "catalog_version")
    } else {
        (6, "then.notify")
    };
    assert_eq!(replies[&invalid]["isError"], true);
    assert!(
        replies[&invalid]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(expected)
    );
    assert!(dir.path().read_dir()?.next().is_none());
    Ok(())
}
