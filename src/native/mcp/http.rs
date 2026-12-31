//! One authenticated POST from the existing dashboard listener. The HTTP
//! frontend checks the authority, origin and token before handing us a body.
use std::time::Duration;

use ::http::{Request, StatusCode, header::CONTENT_TYPE};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use rmcp::{
    ErrorData,
    model::{ErrorCode, JsonRpcError, ProtocolVersion},
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use tokio::{runtime::Builder, sync::Semaphore, time::timeout};

use super::Gateway;

type Post = Request<Full<Bytes>>;
static HTTP_SLOTS: Semaphore = Semaphore::const_new(2);
// IPC caps its reply at 512 KiB. Allow for both structuredContent and the
// corresponding JSON text, plus escaping, the request ID and MCP envelope.
const RESPONSE_LIMIT: usize = 2 * 1024 * 1024;

pub(in crate::native) async fn http(request: Post) -> String {
    let Ok(slot) = HTTP_SLOTS.try_acquire() else {
        return failure(StatusCode::SERVICE_UNAVAILABLE);
    };
    // The native executor must keep serving the very IPC calls that rmcp
    // waits on. Keep runtime creation, JSON parsing and shutdown off it.
    blocking::unblock(move || {
        let _slot = slot;
        run(request)
    })
    .await
}

fn run(request: Post) -> String {
    let Ok(runtime) = Builder::new_current_thread().enable_all().build() else {
        return failure(StatusCode::SERVICE_UNAVAILABLE);
    };
    let result = runtime.block_on(async {
        // Allow the IPC command deadline and framing timeouts to elapse first.
        timeout(Duration::from_secs(90), dispatch(request)).await
    });
    runtime.shutdown_timeout(Duration::from_secs(1));
    result.unwrap_or_else(|_| failure(StatusCode::GATEWAY_TIMEOUT))
}

async fn dispatch(request: Post) -> String {
    // Keep the SDK's legacy version negotiation and its newer per-request
    // protocol metadata checks. Neither path requires a session or GET stream.
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(64 * 1024);
    let service: StreamableHttpService<Gateway, LocalSessionManager> =
        StreamableHttpService::new(|| Ok(Gateway::new()), Default::default(), config);
    let reply = service.handle(request).await;
    let status = reply.status();
    if status == StatusCode::ACCEPTED {
        return response(status, "");
    }
    if !reply
        .headers()
        .get(CONTENT_TYPE)
        .is_some_and(|v| v == "application/json")
    {
        // The SDK can return a plain diagnostic containing request data, or
        // fall back to SSE for a handler that emits intermediate messages.
        return failure(if status.is_success() {
            StatusCode::BAD_GATEWAY
        } else {
            status
        });
    }
    let Ok(body) = Limited::new(reply.into_body(), RESPONSE_LIMIT)
        .collect()
        .await
    else {
        return failure(StatusCode::BAD_GATEWAY);
    };
    let bytes = body.to_bytes();
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return failure(StatusCode::BAD_GATEWAY);
    };
    if let Ok(error) = serde_json::from_str::<JsonRpcError>(text) {
        // Keep the RPC correlation ID, code and negotiation information.
        // Parser and header mismatch diagnostics may echo the input.
        let code = error.error.code;
        let message = match code {
            ErrorCode::PARSE_ERROR => "Invalid JSON",
            ErrorCode::INVALID_REQUEST => "Invalid MCP request",
            ErrorCode::INVALID_PARAMS => "Invalid MCP parameters or request metadata",
            ErrorCode::METHOD_NOT_FOUND => "Unknown MCP method",
            ErrorCode::HEADER_MISMATCH => "Check the MCP headers against the request body",
            ErrorCode::UNSUPPORTED_PROTOCOL_VERSION => "Unsupported protocol version",
            _ => "MCP request failed",
        };
        let data = (code == ErrorCode::UNSUPPORTED_PROTOCOL_VERSION)
            .then(|| serde_json::json!({"supported":ProtocolVersion::KNOWN_VERSIONS}));
        let safe = JsonRpcError::new(error.id, ErrorData::new(code, message, data));
        return response(
            status,
            &serde_json::to_string(&safe).expect("JSON-RPC error"),
        );
    }
    if status != StatusCode::OK {
        return failure(status);
    }
    response(status, text)
}

fn failure(status: StatusCode) -> String {
    let message = match status {
        StatusCode::NOT_ACCEPTABLE => "Accept both application/json and text/event-stream",
        StatusCode::UNSUPPORTED_MEDIA_TYPE => "Use Content-Type application/json",
        StatusCode::SERVICE_UNAVAILABLE => "Gateway busy. Try again later.",
        StatusCode::BAD_GATEWAY | StatusCode::GATEWAY_TIMEOUT => {
            "No confirmed reply. Check list_rules before retrying a write."
        }
        _ => "Check the MCP request and protocol headers",
    };
    let code = if status.is_server_error() {
        ErrorCode::INTERNAL_ERROR
    } else {
        ErrorCode::INVALID_REQUEST
    };
    let error = JsonRpcError::new(None, ErrorData::new(code, message, None));
    response(
        status,
        &serde_json::to_string(&error).expect("JSON-RPC error"),
    )
}

fn response(status: StatusCode, body: &str) -> String {
    // Stateless responses have no session header. Do not forward arbitrary
    // headers or a body on an accepted notification.
    let media = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/json\r\n"
    };
    format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n{media}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn post(body: impl Into<Bytes>) -> Post {
        Request::post("/mcp")
            .header("Host", "127.0.0.1:5580")
            .header(CONTENT_TYPE, "application/json")
            .header("Accept", "application/json, text/event-stream")
            .body(Full::new(body.into()))
            .unwrap()
    }

    fn check(reply: String, status: u16) -> Value {
        let (headers, body) = reply.split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with(&format!("HTTP/1.1 {status} ")));
        for header in [
            "Connection: close",
            "Cache-Control: no-store",
            "X-Content-Type-Options: nosniff",
        ] {
            assert!(headers.contains(header));
        }
        assert!(headers.contains(&format!("Content-Length: {}", body.len())));
        assert!(!headers.to_ascii_lowercase().contains("mcp-session-id"));
        assert!(!reply.contains("PRIVATE-INPUT"));
        if status == 202 {
            assert!(body.is_empty());
            return Value::Null;
        }
        assert!(headers.contains("Content-Type: application/json"));
        let data: Value = serde_json::from_str(body).unwrap();
        assert_eq!(data["jsonrpc"], "2.0");
        data
    }

    #[test]
    fn stateless_handshake_notification_ping_and_tool_catalog() {
        let init = post(
            json!({
                "jsonrpc":"2.0", "id":1, "method":"initialize",
                "params":{"protocolVersion":"2025-03-26","capabilities":{},
                          "clientInfo":{"name":"PRIVATE-INPUT","version":"1"}}
            })
            .to_string(),
        );
        let init = check(futures_lite::future::block_on(http(init)), 200);
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert!(init["result"]["capabilities"]["tools"].is_object());
        check(
            run(post(
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            )),
            202,
        );
        let ping = check(
            run(post(r#"{"jsonrpc":"2.0","id":"hi","method":"ping"}"#)),
            200,
        );
        assert_eq!(ping["id"], "hi");
        assert!(ping["result"].is_object());
        let list = check(
            run(post(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)),
            200,
        );
        assert_eq!(
            list["result"]["tools"],
            json!(super::super::authoring::tools())
        );
        assert!(list["result"].get("resultType").is_none());
        // An unknown name reaches the shared handler but never opens IPC.
        let call = post(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"PRIVATE-INPUT","arguments":{}}}"#,
        );
        assert_eq!(check(run(call), 200)["result"]["isError"], true);
    }

    fn modern(method: &'static str) -> Post {
        let mut req = post(
            json!({
                "jsonrpc":"2.0", "id":7, "method":method, "params":{"_meta":{
                    "io.modelcontextprotocol/protocolVersion":"2026-07-28",
                    "io.modelcontextprotocol/clientInfo":{"name":"test","version":"1"},
                    "io.modelcontextprotocol/clientCapabilities":{}
                }}
            })
            .to_string(),
        );
        req.headers_mut()
            .insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        req.headers_mut()
            .insert("mcp-method", method.parse().unwrap());
        req
    }

    #[test]
    fn per_request_protocol_supports_discovery_and_validates_method_headers() {
        let discover = check(run(modern("server/discover")), 200);
        assert!(
            discover["result"]["supportedVersions"]
                .as_array()
                .unwrap()
                .contains(&json!("2026-07-28"))
        );
        let list = check(run(modern("tools/list")), 200);
        assert_eq!(list["result"]["resultType"], "complete");
        assert!(
            list["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "validate_rule")
        );
        let mut bad = modern("tools/list");
        bad.headers_mut()
            .insert("mcp-method", "PRIVATE-INPUT".parse().unwrap());
        let mismatch = check(run(bad), 400);
        assert_eq!(mismatch["id"], 7);
        assert_eq!(mismatch["error"]["code"], ErrorCode::HEADER_MISMATCH.0);
    }

    #[test]
    fn malformed_or_oversized_requests_return_bounded_safe_errors() {
        let error = check(run(post("{ PRIVATE-INPUT")), 400);
        assert_eq!(error["error"]["code"], ErrorCode::PARSE_ERROR.0);
        let mut unsupported = post(r#"{"jsonrpc":"2.0","id":5,"method":"ping"}"#);
        unsupported
            .headers_mut()
            .insert("mcp-protocol-version", "PRIVATE-INPUT".parse().unwrap());
        check(run(unsupported), 400);
        check(run(post(vec![b'x'; 65537])), 413);
    }
}
