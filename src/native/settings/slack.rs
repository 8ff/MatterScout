//! Only an Incoming Webhook for the channel chosen in Slack. No redirects,
//! proxy discovery, access tokens, URL overrides or user-selected hosts.
use std::time::Duration;

pub(super) fn valid(url: &str) -> bool {
    if url.len() > 512 {
        return false;
    }
    let Some(path) = url
        .strip_prefix("https://hooks.slack.com/services/")
        .or_else(|| url.strip_prefix("https://hooks.slack-gov.com/services/"))
    else {
        return false;
    };
    let mut parts = path.split('/');
    (0..3).all(|_| {
        parts.next().is_some_and(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
    }) && parts.next().is_none()
}

fn client() -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(8)))
        .build()
        .into()
}

fn body(message: &str) -> String {
    // Device and rule names are arbitrary text. Never turn them into mentions.
    let fallback = message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    serde_json::json!({
        "text":fallback, "mrkdwn":false, "unfurl_links":false,"unfurl_media":false,
        "blocks":[{"type":"section","text":{"type":"plain_text","text":message,"emoji":false}}]
    })
    .to_string()
}

fn result(status: u16, body: &str) -> Result<(), &'static str> {
    match status {
        200 if body.trim() == "ok" => Ok(()),
        429 => Err("Slack is rate limiting this webhook. Wait before sending another test."),
        400..=499 => Err("Slack rejected the message. Check the webhook and its channel."),
        _ => Err("Slack did not confirm delivery. Check the channel before trying again."),
    }
}

pub(super) fn send(url: &str, message: &str) -> Result<(), &'static str> {
    if !valid(url) {
        return Err("Check the saved Slack incoming webhook.");
    }
    post(client().post(url), message)
}

fn post(
    request: ureq::RequestBuilder<ureq::typestate::WithBody>,
    message: &str,
) -> Result<(), &'static str> {
    // Client errors may include the URL. Never print or return them, even for tests.
    let mut response = request
        .content_type("application/json")
        .send(body(message))
        .map_err(
            |_| "Slack did not reply. Check connectivity and the channel before trying again.",
        )?;
    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .with_config()
        .limit(512)
        .read_to_string()
        .unwrap_or_default();
    result(status, &text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_slack_webhooks_and_no_extra_url_fields() {
        for domain in ["hooks.slack.com", "hooks.slack-gov.com"] {
            let base = format!("https://{domain}/services/T_TEST/B_TEST/dummy-secret");
            assert!(valid(&base));
            for invalid in [
                base.replace("https:", "http:"),
                base.replace(domain, "example.org"),
                base.replace(domain, &format!("{domain}.example.org")),
                base.replace(domain, &format!("{domain}@example.org")),
                base.replace("dummy", "../dummy"),
                base.replace("dummy", "%2fdummy"),
                format!("{base}/other"),
                format!("{base}?url=other"),
                format!("{base}#ignored"),
                base.replace("T_TEST", ""),
                base.replace("B_TEST/", ""),
            ] {
                assert!(!valid(&invalid));
            }
        }
    }

    #[test]
    fn literal_slack_text_and_bounded_success_criteria() {
        let _ = client();
        let example = "New <@nobody> & <!channel> \"press\"";
        let value: serde_json::Value = serde_json::from_str(&body(example)).unwrap();
        assert_eq!(value["blocks"][0]["text"]["type"], "plain_text");
        assert_eq!(value["blocks"][0]["text"]["text"], example);
        assert!(!value["text"].as_str().unwrap().contains('<'));
        assert_eq!(value["unfurl_links"], false);
        assert!(result(200, "ok\n").is_ok());
        assert!(result(200, "invalid_payload").is_err());
        for code in [301, 400, 401, 404, 429, 500] {
            assert!(!result(code, "private").unwrap_err().contains("private"));
        }
    }
    #[test]
    fn sends_one_json_post_and_requires_confirmation_from_a_local_fixture() {
        use std::{
            io::{BufRead, BufReader, Read, Write},
            net::TcpListener,
            thread,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/fixture", listener.local_addr().unwrap());
        let receiver = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut reader = BufReader::new(&mut conn);
            let mut lines = Vec::new();
            let mut length = None;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                let line = line.trim().to_ascii_lowercase();
                if let Some(n) = line.strip_prefix("content-length: ") {
                    length = Some(n.parse::<usize>().unwrap())
                }
                lines.push(line);
            }
            assert_eq!(lines[0], "post /fixture http/1.1");
            assert!(lines.iter().any(|s| s == "content-type: application/json"));
            let mut data = vec![0u8; length.unwrap()];
            reader.read_exact(&mut data).unwrap();
            conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
            serde_json::from_slice::<serde_json::Value>(&data).unwrap()
        });
        let local: ureq::Agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(3)))
            .build()
            .into();
        post(local.post(endpoint), "Motion · test").unwrap();
        let received = receiver.join().unwrap();
        assert_eq!(received["blocks"][0]["text"]["text"], "Motion · test");
        assert_eq!(received["mrkdwn"], false);
        assert!(client().config().https_only());
        assert_eq!(client().config().max_redirects(), 0);
    }
}
