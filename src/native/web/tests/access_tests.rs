//! Exercise the actual HTTP gate and disk store. No radio or local IPC.
use super::*;
use crate::native::auth::Store;
use std::{fs, os::unix::fs::PermissionsExt};

fn private() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

type Fixture = Server<
    fn() -> Snapshot,
    fn(u64, u16, bool) -> std::future::Ready<Result<()>>,
    fn(Action) -> std::future::Ready<Outcome>,
>;

fn server(dir: &std::path::Path) -> Fixture {
    Server {
        manage: |_| unreachable!(),
        view: snapshot,
        power: |_, _, _| unreachable!(),
        gate: access::Gate::new(dir),
        token: TOKEN.into(),
        mesh: Default::default(),
        reading: Cell::default(),
        uploading: Cell::default(),
        busy: Cell::default(),
    }
}

// Called only inside the authoring test's isolated child process, where
// both the credential store and the controller socket are disposable.
pub(in crate::native) async fn post_tool(key: &str, body: &str) -> String {
    let req = format!(
        "POST /mcp HTTP/1.1\r\nHost: localhost:5580\r\nAuthorization: Bearer {key}\r\n\
         Accept: application/json, text/event-stream\r\nContent-Type: application/json\r\n\
         MCP-Protocol-Version: 2025-11-25\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    server(std::path::Path::new("state"))
        .handle(&mut Cursor::new(req))
        .await
}

fn with_headers(input: String, headers: &str) -> Cursor<String> {
    Cursor::new(input.replacen("\r\n\r\n", &format!("\r\n{headers}\r\n\r\n"), 1))
}

fn field<'a>(page: &'a str, start: &str, end: &str) -> &'a str {
    page.split_once(start).unwrap().1.split_once(end).unwrap().0
}

fn login(code: &str, csrf: &str, next: &str) -> String {
    post(&format!("csrf={csrf}&code={code}&next={next}")).replacen("/power", "/login", 1)
}

#[test]
fn signed_out_pages_and_actions_never_disclose_the_household_or_dispatch_work() {
    let dir = private();
    let server = server(dir.path());
    block_on(async {
        for path in [
            "/",
            "/login",
            "/device/4",
            "/events",
            "/events/4",
            "/pair",
            "/pair/status",
            "/rules",
            "/settings",
            "/settings/access",
            "/mesh?refresh=live",
        ] {
            let reply = server.handle(&mut get(path)).await;
            assert!(reply.starts_with("HTTP/1.1 200 OK"));
            assert!(reply.contains("action=\"/login\""));
            assert!(reply.contains("./matter-ai login"));
            assert!(!reply.contains("Refresh:"));
            assert!(!reply.contains(TOKEN) && !reply.contains("Plug") && !reply.contains("/power"));
            assert!(!reply.contains("<script"));
        }
        assert!(server.mesh.queue.is_empty());
        for path in [
            "/device",
            "/device/report",
            "/power",
            "/read",
            "/refresh",
            "/pair",
            "/pair/photo",
            "/rules/compose",
            "/rules/draft",
            "/rules/json",
            "/rules/enable",
            "/rules/remove",
            "/settings/theme",
            "/settings/slack",
            "/settings/script",
            "/auth/invite",
            "/auth/create",
            "/auth/revoke",
            "/auth/logout",
            "/auth/logout-all",
            "/auth/browser",
            "/auth/add-key",
            "/pair/scan",
            "/backup/export",
            "/gateway/status",
            "/gateway/check",
            "/gateway/automatic",
            "/gateway/install",
            "/gateway/stop",
        ] {
            let reply = server
                .handle(&mut Cursor::new(post(FORM).replace("/power", path)))
                .await;
            assert!(reply.starts_with("HTTP/1.1 401 "), "{path}");
            assert!(!reply.contains(TOKEN));
        }
        assert!(fs::read_dir(dir.path()).unwrap().next().is_none());
    });
}

#[test]
fn login_returns_to_original_page_and_survives_restart_until_this_browser_signs_out() {
    let dir = private();
    let first = server(dir.path());
    let code = Store::new(dir.path()).challenge().unwrap();
    block_on(async {
        let page = first.handle(&mut get("/mesh?refresh=paused")).await;
        let csrf = field(&page, "name=\"csrf\" value=\"", "\"");
        assert!(page.contains("name=\"next\" value=\"/mesh?refresh=paused\""));
        assert_ne!(csrf, TOKEN);
        let submit = login(&code, csrf, "%2Fmesh%3Frefresh%3Dpaused");
        for bad in [
            login(&code, TOKEN, "/"),
            login(&code, csrf, "%2F%2Fexample.invalid"),
            login(&code, csrf, "%2F%0D%0AExtra%3A1"),
            login(&code, csrf, "%2Fsettings%3Ftoken%3Dvalue"),
            login(&code, csrf, "%2F&code=duplicate"),
            submit.replace("Origin: http://localhost:5580\r\n", ""),
            submit.replace(
                "Origin: http://localhost",
                "Origin: https://example.invalid",
            ),
        ] {
            let reply = first.handle(&mut Cursor::new(bad)).await;
            assert!(reply.starts_with("HTTP/1.1 4"));
            assert!(!reply.contains(code.as_str()) && !reply.contains("Set-Cookie:"));
        }
        let result = first.handle(&mut Cursor::new(&submit)).await;
        assert!(result.starts_with("HTTP/1.1 303 "));
        assert!(result.contains("Location: /mesh?refresh=paused\r\n"));
        assert!(result.contains("Max-Age=2592000; Path=/; HttpOnly; SameSite=Strict"));
        assert!(!result.contains(code.as_str()));
        let cookie = field(&result, "Set-Cookie: ", ";");
        let again = first.handle(&mut Cursor::new(&submit)).await;
        assert!(again.starts_with("HTTP/1.1 401 ") && !again.contains(code.as_str()));
        let restarted = server(dir.path());
        let headers = format!("Cookie: gw_theme=nord; {cookie}");
        let home = || with_headers(get("/").into_inner(), &headers);
        let signed = restarted.handle(&mut home()).await;
        assert!(signed.contains("data-theme=\"nord\"") && signed.contains("action=\"/power\""));
        assert!(!signed.contains(cookie));
        let ambiguous = restarted
            .handle(&mut with_headers(
                get("/").into_inner(),
                &format!("{headers}; {cookie}"),
            ))
            .await;
        assert!(ambiguous.contains("action=\"/login\""));
        let leave = post(&format!("csrf={TOKEN}")).replace("/power", "/auth/logout");
        let signed_out = restarted.handle(&mut with_headers(leave, &headers)).await;
        assert!(signed_out.contains("Set-Cookie: gw_browser=; Max-Age=0;"));
        assert!(
            restarted
                .handle(&mut home())
                .await
                .contains("action=\"/login\"")
        );
        assert!(
            first
                .handle(&mut home())
                .await
                .contains("action=\"/login\"")
        );
    });
}

fn mcp(headers: &str) -> Cursor<String> {
    let body = r#"{"jsonrpc":"2.0","id":27,"method":"ping"}"#;
    with_headers(
        format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:5580\r\nAccept: application/json, text/event-stream\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
        headers,
    )
}

#[test]
fn keys_are_shown_once_and_active_only_for_mcp_until_revoked() {
    let dir = private();
    let server = server(dir.path());
    let store = Store::new(dir.path());
    let cookie = store.login(&store.challenge().unwrap()).unwrap().unwrap();
    let header = format!("Cookie: gw_browser={}", cookie.as_str());
    let settings = || with_headers(get("/settings").into_inner(), &header);
    block_on(async {
        let body = "revision=0&name=Desk+%26+%3Cguest%3E";
        let create = || with_headers(send("/auth/create", body).into_inner(), &header);
        let wrong = server
            .handle(&mut with_headers(
                create()
                    .into_inner()
                    .replace(TOKEN, &"0".repeat(TOKEN.len())),
                "Accept: text/html",
            ))
            .await;
        assert!(wrong.starts_with("HTTP/1.1 403 "));
        let created = server.handle(&mut create()).await;
        assert!(
            created.starts_with("HTTP/1.1 200 ") && created.contains("Cache-Control: no-store")
        );
        assert!(created.contains(crate::native::auth::URL));
        let key = field(&created, "id=\"agent-key\"", "</textarea>")
            .split_once('>')
            .unwrap()
            .1
            .trim();
        assert!(key.starts_with("mgw_") && key.len() == 68);
        let repeated = server.handle(&mut create()).await;
        assert!(repeated.contains("Location: /settings?result=access"));
        let page = server.handle(&mut settings()).await;
        assert!(page.contains("Desk &amp; &lt;guest&gt;") && !page.contains(key));
        assert_eq!(page.matches("action=\"/auth/revoke\"").count(), 1);
        let id = field(&page, "name=\"id\" value=\"", "\"");
        let bearer = format!("Authorization: Bearer {key}");
        for headers in [
            header.clone(),
            format!("Authorization: Bearer {}", cookie.as_str()),
            "Accept-Language: en".into(),
            format!("Authorization: Basic {key}"),
        ] {
            let result = server.handle(&mut mcp(&headers)).await;
            assert!(
                result.starts_with("HTTP/1.1 401 ") && result.contains("WWW-Authenticate: Bearer")
            );
            assert!(!result.contains(key) && !result.contains(cookie.as_str()));
        }
        let agent_only = server
            .handle(&mut with_headers(get("/settings").into_inner(), &bearer))
            .await;
        assert!(agent_only.contains("action=\"/login\""));
        let good = server.handle(&mut mcp(&bearer)).await;
        assert!(good.starts_with("HTTP/1.1 200 ") && good.contains("\"id\":27"));
        assert!(!good.contains(key));
        for method in ["GET", "DELETE"] {
            let req = get("/mcp").into_inner().replacen("GET", method, 1);
            let denied = server.handle(&mut with_headers(req, &bearer)).await;
            assert!(denied.starts_with("HTTP/1.1 405 ") && denied.contains("Allow: POST"));
        }
        for (req, status) in [
            (mcp(&format!("{bearer}\r\n{bearer}")), "400"),
            (
                mcp(&format!("{bearer}\r\nOrigin: https://example.invalid")),
                "403",
            ),
            (
                mcp(&format!("{bearer}\r\nSec-Fetch-Site: cross-site")),
                "403",
            ),
            (
                mcp(&format!("{bearer}\r\nmcp-method: ping\r\nMCP-Method: ping")),
                "400",
            ),
            (
                Cursor::new(
                    mcp(&bearer)
                        .into_inner()
                        .replace("/mcp ", "/mcp?key=invalid "),
                ),
                "400",
            ),
            (
                Cursor::new(
                    mcp(&bearer)
                        .into_inner()
                        .replace("Content-Length: ", "Content-Length: 73000"),
                ),
                "413",
            ),
        ] {
            let reply = server.handle(&mut Cursor::new(req.into_inner())).await;
            assert!(reply.starts_with(&format!("HTTP/1.1 {status} ")));
            assert!(!reply.contains(key));
        }
        let remove = send("/auth/revoke", &format!("id={id}"));
        let done = server
            .handle(&mut with_headers(remove.into_inner(), &header))
            .await;
        assert!(done.contains("Location: /settings#agents"));
        assert!(
            server
                .handle(&mut mcp(&bearer))
                .await
                .starts_with("HTTP/1.1 401 ")
        );
        assert!(
            !server
                .handle(&mut settings())
                .await
                .contains("action=\"/auth/revoke\"")
        );
        fs::write(dir.path().join("access.json"), "invalid").unwrap();
        assert!(
            server
                .handle(&mut mcp(&bearer))
                .await
                .starts_with("HTTP/1.1 503 ")
        );
        let unavailable = server.handle(&mut settings()).await;
        assert!(unavailable.starts_with("HTTP/1.1 503 "));
        assert!(unavailable.contains("./matter-ai status"));
        assert!(!unavailable.contains(TOKEN));
    });
}

#[test]
fn guide_has_live_tool_definitions_but_no_household_or_credential_data() {
    let dir = private();
    let http = server(dir.path());
    let store = Store::new(dir.path());
    let cookie = store.login(&store.challenge().unwrap()).unwrap().unwrap();
    let link = store
        .invite(
            &crate::native::auth::cookie_hash(&cookie),
            0,
            "Private fixture",
        )
        .unwrap();
    let secret = link.split_once('#').unwrap().1;
    block_on(async {
        let guide = http.handle(&mut get("/agent")).await;
        let (head, body) = guide.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200 ") && head.contains("Content-Type: text/plain"));
        assert!(head.contains("Referrer-Policy: no-referrer"));
        assert!(head.contains("Cache-Control: no-store") && !head.contains("Set-Cookie:"));
        assert!(head.contains(&format!("Content-Length: {}", body.len())));
        assert!(body.contains(crate::native::auth::URL));
        assert!(body.contains("http://127.0.0.1:5580/agent/claim"));
        assert!(!body.contains("{{") && !body.contains("Private fixture"));
        for phrase in [
            "only the gateway's advertised rule tools",
            "stop without",
            "Do not edit code",
            "Do not substitute local access",
            "catalog_version",
            "rule_events",
            "rule_actions",
            "rule_support",
            "Validate every proposal before saving any",
            "Verify saved changes with list_rules",
        ] {
            assert!(body.contains(phrase), "{phrase}");
        }
        assert!(!body.contains("endpoint references") && !body.contains("rule_inputs"));
        for tool in crate::native::authoring::tools() {
            assert!(body.contains(&format!("- {} ", tool.name)));
            assert!(body.contains(tool.description.as_deref().unwrap()));
        }
        let mut examples = 0;
        for line in body.lines().filter(|l| l.starts_with('{')) {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            if value.get("rule").is_some() {
                examples += 1;
                assert!(value["catalog_version"].is_string());
                assert!(value["rule"]["when"]["device"].is_string());
                assert!(value["rule"]["when"]["event"].is_string());
                assert!(
                    crate::native::authoring::parse(
                        "validate_rule",
                        value.as_object().unwrap().clone()
                    )
                    .is_ok()
                );
            } else {
                assert_eq!(value["jsonrpc"], "2.0");
            }
        }
        assert_eq!(examples, 2);
        let signed = http
            .handle(&mut with_headers(
                get("/agent").into_inner(),
                &format!("Cookie: gw_browser={}", cookie.as_str()),
            ))
            .await;
        assert!(signed == guide);
        for text in [
            TOKEN,
            cookie.as_str(),
            secret,
            "/auth/create",
            "action=\"/power\"",
        ] {
            assert!(!signed.contains(text));
        }
        let preview = http
            .handle(&mut Cursor::new(
                get("/agent").into_inner().replacen("GET", "HEAD", 1),
            ))
            .await;
        assert!(preview.starts_with(head) && preview.ends_with("\r\n\r\n"));
        assert!(
            http.handle(&mut get("/agent?token=bad"))
                .await
                .starts_with("HTTP/1.1 404 ")
        );
        assert!(
            http.handle(&mut get("/agent/claim"))
                .await
                .starts_with("HTTP/1.1 405 ")
        );
        assert!(
            store
                .claim(&crate::native::auth::invite_hash(secret).unwrap())
                .unwrap()
                .is_some()
        );
    });
}

fn claim_post(secret: &str) -> Cursor<String> {
    Cursor::new(format!(
        "POST /agent/claim HTTP/1.1\r\nHost: localhost:5580\r\nAuthorization: Bearer {secret}\r\nContent-Length: 0\r\n\r\n"
    ))
}

#[test]
fn owner_to_invite_to_temporary_mcp_and_back_to_revoked() {
    let dir = private();
    let http = server(dir.path());
    let store = Store::new(dir.path());
    let cookie = store.login(&store.challenge().unwrap()).unwrap().unwrap();
    let header = format!("Cookie: gw_browser={}", cookie.as_str());
    let settings = || with_headers(get("/settings").into_inner(), &header);
    let create = || {
        with_headers(
            send("/auth/invite", "revision=0&name=Reader").into_inner(),
            &header,
        )
    };
    block_on(async {
        let bad = create()
            .into_inner()
            .replace(TOKEN, &"0".repeat(TOKEN.len()));
        assert!(
            http.handle(&mut Cursor::new(bad))
                .await
                .starts_with("HTTP/1.1 403 ")
        );
        let page = http.handle(&mut create()).await;
        assert!(page.starts_with("HTTP/1.1 200 ") && page.contains("Cache-Control: no-store"));
        let link = field(&page, "id=\"agent-invite\"", "</textarea>")
            .split_once('>')
            .unwrap()
            .1
            .trim();
        let secret = link.strip_prefix("http://127.0.0.1:5580/agent#").unwrap();
        assert!(secret.starts_with("mgwi_") && secret.len() == 69);
        assert_eq!(page.matches(secret).count(), 1);
        assert!(page.contains("Use only this link’s rule tools"));
        assert!(page.contains("If unsupported, explain and stop"));
        assert!(!page.contains("<script") && !page.contains("href=\"http://127"));
        let stale = http.handle(&mut create()).await;
        assert!(stale.contains("Location: /settings?result=access") && !stale.contains(secret));
        let first = http.handle(&mut settings()).await;
        assert!(first.contains(r#"class="refresh" href="/settings/access""#));
        for _ in 0..2 {
            let fresh = http
                .handle(&mut with_headers(
                    get("/settings/access").into_inner(),
                    &header,
                ))
                .await;
            assert!(fresh.starts_with("HTTP/1.1 303 "));
            assert!(fresh.contains("Location: /settings#agents\r\n"));
        }
        assert!(first.contains("Unclaimed invite") && !first.contains(secret));
        let id = field(&first, "name=\"id\" value=\"", "\"");
        let auth = |token: &str| mcp(&format!("Authorization: Bearer {token}"));
        assert!(
            http.handle(&mut auth(secret))
                .await
                .starts_with("HTTP/1.1 401 ")
        );
        for mut bad in [
            claim_post(cookie.as_str()),
            with_headers(
                claim_post(secret).into_inner(),
                "Origin: https://example.invalid",
            ),
            with_headers(
                claim_post(secret).into_inner(),
                "Sec-Fetch-Site: cross-site",
            ),
            with_headers(
                claim_post(secret).into_inner(),
                "Authorization: Bearer invalid",
            ),
            Cursor::new(
                claim_post(secret)
                    .into_inner()
                    .replace("Length: 0", "Length: 1"),
            ),
            Cursor::new(
                claim_post(secret)
                    .into_inner()
                    .replace("/claim ", "/claim?key=x "),
            ),
        ] {
            let answer = http.handle(&mut bad).await;
            assert!(answer.starts_with("HTTP/1.1 4") && !answer.contains(secret));
        }
        let success = http.handle(&mut claim_post(secret)).await;
        let (headers, reply) = success.split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("HTTP/1.1 200 "));
        assert!(headers.contains("Cache-Control: no-store") && !headers.contains("Set-Cookie:"));
        assert!(headers.contains("Content-Type: application/json"));
        assert!(!success.contains(secret));
        let body: serde_json::Value = serde_json::from_str(reply).unwrap();
        assert_eq!(body["expires_in"], 1800);
        assert_eq!(body["token_type"], "Bearer");
        assert_eq!(body["mcp_url"], crate::native::auth::URL);
        let key = body["access_token"].as_str().unwrap();
        assert!(key.starts_with("mgwt_") && key.len() == 69);
        assert!(!headers.contains(key));
        for value in [secret, key] {
            let failed = http.handle(&mut claim_post(value)).await;
            assert!(failed.starts_with("HTTP/1.1 401 ") && !failed.contains(value));
        }
        let second = http.handle(&mut settings()).await;
        assert!(
            second.contains("Temporary access")
                && second.contains(id)
                && !second.contains("Unclaimed invite")
        );
        assert!(!second.contains(secret) && !second.contains(key));
        let signed_out = http
            .handle(&mut with_headers(
                get("/settings").into_inner(),
                &format!("Authorization: Bearer {key}"),
            ))
            .await;
        assert!(signed_out.contains("id=\"login-code\""));
        let result = http.handle(&mut auth(key)).await;
        // Ping exercises the full SDK path without opening a controller socket.
        assert!(result.starts_with("HTTP/1.1 200 ") && !result.contains(key));
        let revoke = send("/auth/revoke", &format!("id={id}"));
        let done = http
            .handle(&mut with_headers(revoke.into_inner(), &header))
            .await;
        assert!(done.contains("Location: /settings#agents"));
        assert!(
            http.handle(&mut auth(key))
                .await
                .starts_with("HTTP/1.1 401 ")
        );
        assert!(!http.handle(&mut settings()).await.contains("Reader"));
    });
}

#[test]
fn a_pending_move_stops_new_commands_until_service_shutdown() {
    let dir = private();
    let server = server(dir.path());
    server.gate.moving.set(Some(Instant::now()));
    block_on(async {
        let reply = server.handle(&mut Cursor::new(post(FORM))).await;
        assert!(reply.starts_with("HTTP/1.1 503 ") && !reply.contains(TOKEN));
        server
            .gate
            .moving
            .set(Some(Instant::now() - Duration::from_secs(121)));
        let reply = server.handle(&mut Cursor::new(post(FORM))).await;
        assert!(reply.starts_with("HTTP/1.1 401 "));
    });
}
