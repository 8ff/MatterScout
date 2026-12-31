use super::*;
use crate::native::settings::Settings;
use std::{fs, os::unix::fs::PermissionsExt};

#[test]
fn browser_theme_posts_use_the_existing_same_origin_controls() {
    block_on(async {
        let read_only = Cell::new(false);
        let server = Server {
            manage: async |_| unreachable!(),
            view: || Snapshot {
                preview: read_only.get(),
                ..snapshot()
            },
            power: async |_, _, _| unreachable!(),
            gate: access::Gate::fixture(),
            token: TOKEN.into(),
            mesh: Default::default(),
            reading: Cell::default(),
            uploading: Cell::default(),
            busy: Cell::default(),
        };
        for theme in Theme::ALL {
            let slug = theme.slug;
            let reply = server
                .handle(&mut send("/settings/theme", &format!("theme={slug}")))
                .await;
            assert!(reply.contains(&format!("Set-Cookie: gw_theme={slug}; Max-Age=31536000; Path=/; SameSite=Strict; HttpOnly\r\n")));
            assert!(reply.contains("Location: /settings\r\n"));
            for route in [
                "/",
                "/settings",
                "/rules",
                "/events",
                "/device/4",
                "/pair",
                "/missing",
            ] {
                let mut request = Cursor::new(get(route).into_inner().replace(
                    "Host:",
                    &format!("Cookie: pref=abcd; gw_theme={slug}; other=none\r\nHost:"),
                ));
                let page = server.handle(&mut request).await;
                assert!(page.contains(&format!(r#"<html lang="en" data-theme="{slug}">"#)));
                assert!(!page.contains("<script") && !page.contains("Set-Cookie:"));
                if route == "/settings" {
                    assert!(!page.contains("Refresh:"));
                    assert!(page.contains(&format!(r#"value="{slug}" aria-pressed="true""#)));
                }
            }
        }
        for body in [
            "theme=custom",
            "theme=amber&theme=mocha",
            "theme=nord&extra=a",
            "theme=%22%20onload%3D",
        ] {
            let reply = server.handle(&mut send("/settings/theme", body)).await;
            assert!(reply.starts_with("HTTP/1.1 400") && !reply.contains("Set-Cookie:"));
        }
        let page = server
            .handle(&mut Cursor::new(
                get("/")
                    .into_inner()
                    .replace("Host:", "Cookie: gw_theme=BAD-VALUE\r\nHost:"),
            ))
            .await;
        assert!(
            page.contains(r#"<html lang="en" data-theme="amber">"#) && !page.contains("BAD-VALUE")
        );
        read_only.set(true);
        // Read-only viewers may only end their own browser session.
        let preview = server.handle(&mut get("/settings")).await;
        assert_eq!(preview.matches("<form").count(), 1);
        assert!(preview.contains(r#"action="/auth/logout""#));
        for (path, body) in [
            ("/auth/invite", "revision=0&name=desk"),
            ("/auth/create", "revision=0&name=desk"),
            ("/auth/revoke", "id=abcdef01"),
            ("/settings/theme", "theme=mocha"),
            (
                "/settings/slack",
                "operation=save&revision=0000000000000000&webhook=test&rules=true",
            ),
        ] {
            let mut req = send(path, body);
            let response = server.handle(&mut req).await;
            assert!(response.starts_with("HTTP/1.1 403"));
        }
    });
}

#[test]
fn management_does_not_echo_webhooks_or_send_on_save_or_load() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let settings = Settings::open(dir.path().to_owned());
    let path = "/settings/slack";
    let body = "operation=save&revision=0000000000000000&webhook=https%3A%2F%2Fhooks.slack.com%2Fservices%2FT_DEMO%2FB_DEMO%2FPRIVATE-FIXTURE&rules=true&button=true&motion=true&clear=true&power=true&boolean=true&temperature=true&humidity=true&online=true&offline=true";
    block_on(async {
        let server = Server {
            manage: async |a| {
                assert_eq!(format!("{a:?}"), "Settings([redacted])");
                let Action::Settings(edit) = a else { panic!() };
                match settings.apply(edit).await {
                    Ok(()) => Outcome::Done,
                    Err(e) => Outcome::SettingIssue(e),
                }
            },
            view: || Snapshot {
                settings: settings.view(),
                ..snapshot()
            },
            power: async |_, _, _| unreachable!(),
            gate: access::Gate::fixture(),
            token: TOKEN.into(),
            mesh: Default::default(),
            reading: Cell::default(),
            uploading: Cell::default(),
            busy: Cell::default(),
        };
        for req in [
            send(path, body)
                .into_inner()
                .replace(TOKEN, "00000000000000000000000000000000"),
            send(path, body)
                .into_inner()
                .replace("Origin:", "Origin: https://example.invalid\r\nX-Other:"),
            send(path, body)
                .into_inner()
                .replace("Origin: http://localhost:5580\r\n", ""),
        ] {
            let reply = server.handle(&mut Cursor::new(req)).await;
            assert!(reply.starts_with("HTTP/1.1 403"));
            assert!(!reply.contains("PRIVATE-FIXTURE"));
        }
        assert!(!settings.active());
        for bad in [
            body.replace("hooks.slack.com", "other.invalid"),
            body.replace("&button=true", "&button=no"),
            body.replace("button=true", "motion=true"),
        ] {
            let response = server.handle(&mut send(path, &bad)).await;
            assert!(response.starts_with("HTTP/1.1 4"));
            assert!(!response.contains("PRIVATE-FIXTURE") && !settings.active());
        }
        let result = server.handle(&mut send(path, body)).await;
        assert!(result.contains("Location: /settings?result=saved#notifications"));
        assert!(settings.active() && !result.contains("PRIVATE-FIXTURE"));
        let replay = server.handle(&mut send(path, body)).await;
        assert!(replay.starts_with("HTTP/1.1 422") && !replay.contains("PRIVATE-FIXTURE"));
        let page = server.handle(&mut get("/settings")).await;
        assert!(page.contains("Replace saved webhook") && !page.contains("PRIVATE-FIXTURE"));
        assert_eq!(settings.view().slack.filters.len(), 10);
        assert_eq!(settings.view().slack.pending, 0);
        assert!(settings.view().slack.last.is_none());
        let rev = settings.view().slack.revision;
        for wrong in [
            "operation=test&webhook=none",
            "operation=remove&rules=true",
            "operation=run",
        ] {
            let result = server
                .handle(&mut send(path, &format!("revision={rev:016x}&{wrong}")))
                .await;
            assert!(result.starts_with("HTTP/1.1 400"));
        }
        let result = server
            .handle(&mut send(
                path,
                &format!("revision={rev:016x}&operation=remove"),
            ))
            .await;
        assert!(result.contains("Location: /settings?result=removed#notifications"));
        assert!(!settings.active());
    });
}
