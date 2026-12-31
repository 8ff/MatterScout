//! Only the loopback listener handles credentials. Never send a cookie or
//! Authorization header on to the protocol handler or controller socket.
use super::*;
use crate::native::{auth, authoring};
use bytes::Bytes;
use http_body_util::Full;
use std::sync::LazyLock;

pub(super) type Post = http::Request<Full<Bytes>>;
const MAX_BODY: usize = 64 * 1024;

// This is a public, static reference. Build the tool catalog from the same
// definitions the SDK serves, without consulting credentials or inventory.
static GUIDE: LazyLock<String> = LazyLock::new(|| {
    let tools = authoring::tools()
        .into_iter()
        .map(|tool| {
            format!(
                "- {} — {}",
                tool.name,
                tool.description.as_deref().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    include_str!("agent-guide.md")
        .replace("{{mcp}}", auth::URL)
        .replace("{{guide}}", auth::GUIDE_URL)
        .replace("{{claim}}", &(auth::INVITE_SECONDS / 60).to_string())
        .replace("{{access}}", &(auth::TEMP_SECONDS / 60).to_string())
        .replace("{{tools}}", &tools)
});

fn reply(status: &'static str, extra: &str, media: &str, body: &str, head: bool) -> String {
    format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\n{extra}\
        Content-Type: {media}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
        Referrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\
        Cross-Origin-Resource-Policy: same-origin\r\n\
        Content-Security-Policy: default-src 'none'; frame-ancestors 'none'\r\n\r\n{}",
        body.len(),
        if head { "" } else { body }
    )
}

fn error(status: &'static str, extra: &str, message: &str) -> Incoming {
    Incoming::Reply(error_text(status, extra, message))
}

fn error_text(status: &'static str, extra: &str, message: &str) -> String {
    let body = serde_json::json!({"error":message}).to_string();
    reply(status, extra, "application/json", &body, false)
}

pub(super) fn guide(method: &str) -> Incoming {
    match method {
        "GET" | "HEAD" => Incoming::Reply(reply(
            "200 OK",
            "",
            "text/plain; charset=utf-8",
            &GUIDE,
            method == "HEAD",
        )),
        _ => error(
            "405 Method Not Allowed",
            "Allow: GET, HEAD\r\n",
            "Read the agent guide using GET.",
        ),
    }
}

fn expired() -> String {
    error_text(
        "401 Unauthorized",
        "WWW-Authenticate: Bearer realm=\"MatterScout invite\"\r\n",
        "Invite unavailable. Ask the owner for a fresh link.",
    )
}

pub(super) fn exchange(request: &httparse::Request<'_, '_>) -> Parsed<Incoming> {
    if request.method != Some("POST") {
        return Ok(error(
            "405 Method Not Allowed",
            "Allow: POST\r\n",
            "Claim an invite with POST.",
        ));
    }
    if unique(request.headers, "Sec-Fetch-Site")?.is_some_and(|site| site != "same-origin") {
        return Err(FORBIDDEN);
    }
    let hash = unique(request.headers, "Authorization")?
        .and_then(access::bearer)
        .and_then(auth::invite_hash);
    Ok(hash.map_or_else(|| Incoming::Reply(expired()), Incoming::Claim))
}

// The only successful claim response contains the credential. It is never
// included in a redirect, a URL, the dashboard or a subsequent response.
pub(super) async fn claim(store: auth::Store, hash: auth::Digest) -> String {
    match blocking::unblock(move || store.claim(&hash)).await {
        Ok(Some(token)) => {
            let json = Zeroizing::new(format!(
                r#"{{"access_token":"{}","token_type":"Bearer","expires_in":{},"mcp_url":"{}"}}"#,
                token.as_str(),
                auth::TEMP_SECONDS,
                auth::URL
            ));
            reply("200 OK", "", "application/json", &json, false)
        }
        Ok(None) => expired(),
        Err(_) => error_text(
            "503 Service Unavailable",
            "",
            "Claim unconfirmed. Check access in Settings.",
        ),
    }
}

pub(super) async fn read(
    gate: &access::Gate,
    reader: &mut (impl AsyncRead + Unpin),
    request: &httparse::Request<'_, '_>,
    len: usize,
    initial: &[u8],
) -> Parsed<Incoming> {
    if unique(request.headers, "Sec-Fetch-Site")?.is_some_and(|site| site != "same-origin") {
        return Err(FORBIDDEN);
    }
    let auth = unique(request.headers, "Authorization")?;
    let unauthorized = || {
        error(
            "401 Unauthorized",
            "WWW-Authenticate: Bearer realm=\"MatterScout\"\r\n",
            "Ask the owner for a one-time invite or a bearer token from Settings → Access. Do not create credentials or run gateway commands.",
        )
    };
    if auth.is_none() {
        return Ok(unauthorized());
    }
    if len > MAX_BODY {
        return Ok(error(
            "413 Content Too Large",
            "",
            "MCP requests are limited to 64 KiB.",
        ));
    }
    if initial.len() > len {
        return Err(BAD);
    }
    let mut body = Vec::with_capacity(len);
    body.extend_from_slice(initial);
    body.resize(len, 0);
    reader
        .read_exact(&mut body[initial.len()..])
        .await
        .map_err(|_| BAD)?;
    match gate.agent(auth).await {
        Ok(true) => {}
        Ok(false) => return Ok(unauthorized()),
        Err(status) => return Ok(error(status, "", "Gateway access data unavailable.")),
    }
    if request.method != Some("POST") {
        return Ok(error(
            "405 Method Not Allowed",
            "Allow: POST\r\n",
            "Use an MCP POST request.",
        ));
    }
    let mut post = http::Request::post("/mcp");
    for h in request.headers.iter() {
        let name = h.name.to_ascii_lowercase();
        if matches!(name.as_str(), "host" | "origin" | "content-type" | "accept")
            || name.starts_with("mcp-")
        {
            let value = unique(request.headers, h.name)?.ok_or(BAD)?;
            post = post.header(name, value);
        }
    }
    let post = post.body(Full::new(Bytes::from(body))).map_err(|_| BAD)?;
    Ok(Incoming::Mcp(Box::new(post)))
}
