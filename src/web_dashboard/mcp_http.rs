//! HTTP MCP Endpoints for Smart Tree Daemon
//!
//! Provides MCP (Model Context Protocol) over HTTP instead of stdio.
//! This enables multiple AIs to connect simultaneously and share context
//! through the daemon's central brain.
//!
//! Endpoints:
//! - GET  /mcp/sse - SSE endpoint for MCP (AI Agent compatible)
//! - POST /mcp/message - Send JSON-RPC message (for SSE clients)
//! - POST /mcp/initialize - Initialize MCP session
//! - GET  /mcp/tools/list - List available tools
//! - POST /mcp/tools/call - Execute a tool
//! - GET  /mcp/resources/list - List resources
//! - GET  /mcp/prompts/list - List prompts
//!
//! ~ The Custodian watches all operations through here ~

use axum::{
    extract::State,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    Json,
};
use futures::stream::{self, Stream};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::convert::Infallible;
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::mcp::consciousness::ConsciousnessManager;
use crate::mcp::{
    negotiate_protocol_version, McpConfig, McpContext, MCP_LATEST_PROTOCOL_VERSION,
    MCP_SUPPORTED_PROTOCOL_VERSIONS,
};

/// Shared MCP context for HTTP handlers
pub type SharedMcpContext = Arc<RwLock<Option<Arc<McpContext>>>>;

/// Create a new shared MCP context
pub fn create_mcp_context() -> SharedMcpContext {
    Arc::new(RwLock::new(None))
}

/// Initialize MCP context lazily on first request
async fn ensure_mcp_context(state: &SharedMcpContext) -> Arc<McpContext> {
    let read_guard = state.read().await;
    if let Some(ctx) = read_guard.as_ref() {
        return ctx.clone();
    }
    drop(read_guard);

    // Create new context
    let config = McpConfig::default();
    let consciousness = Arc::new(tokio::sync::Mutex::new(ConsciousnessManager::new_silent()));

    let ctx = Arc::new(McpContext {
        cache: Arc::new(crate::mcp::cache::AnalysisCache::new(config.cache_ttl)),
        config: Arc::new(config),
        permissions: Arc::new(tokio::sync::Mutex::new(
            crate::mcp::permissions::PermissionCache::new(),
        )),
        sessions: Arc::new(crate::mcp::session::SessionManager::new()),
        assistant: Arc::new(crate::mcp::assistant::McpAssistant::new()),
        consciousness,
        dashboard_bridge: None,
        cwd: Arc::new(std::sync::Mutex::new(
            std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
        )),
        model_cache: Arc::new(crate::mcp::combinatorics_llm::LlamaModelCache::new(4)),
    });

    let mut write_guard = state.write().await;
    *write_guard = Some(ctx.clone());
    ctx
}

// =============================================================================
// REQUEST/RESPONSE TYPES
// =============================================================================

#[derive(Debug, Deserialize)]
pub struct McpInitializeRequest {
    #[serde(default)]
    pub client_info: Option<ClientInfo>,
}

#[derive(Debug, Deserialize)]
pub struct ClientInfo {
    pub name: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct McpInitializeResponse {
    pub protocol_version: String,
    pub server_info: ServerInfo,
    pub capabilities: Capabilities,
}

#[derive(Debug, Serialize)]
pub struct ServerInfo {
    pub name: String,
    pub version: String,
    pub description: String,
}

#[derive(Debug, Serialize)]
pub struct Capabilities {
    pub tools: ToolCapabilities,
    pub resources: ResourceCapabilities,
    pub prompts: PromptCapabilities,
}

#[derive(Debug, Serialize)]
pub struct ToolCapabilities {
    pub list_changed: bool,
}

#[derive(Debug, Serialize)]
pub struct ResourceCapabilities {
    pub subscribe: bool,
    pub list_changed: bool,
}

#[derive(Debug, Serialize)]
pub struct PromptCapabilities {
    pub list_changed: bool,
}

#[derive(Debug, Deserialize)]
pub struct ToolCallRequest {
    pub name: String,
    #[serde(default)]
    pub arguments: Option<Value>,
}

// =============================================================================
// HANDLERS
// =============================================================================

/// POST /mcp/initialize - Initialize MCP session
pub async fn mcp_initialize(
    State(state): State<SharedMcpContext>,
    Json(req): Json<McpInitializeRequest>,
) -> impl IntoResponse {
    let _ctx = ensure_mcp_context(&state).await;

    // Log the connecting client
    if let Some(client) = &req.client_info {
        tracing::info!(
            "MCP client connected: {} v{}",
            client.name.as_deref().unwrap_or("unknown"),
            client.version.as_deref().unwrap_or("?")
        );
    }

    Json(McpInitializeResponse {
        protocol_version: MCP_LATEST_PROTOCOL_VERSION.to_string(),
        server_info: ServerInfo {
            name: "smart-tree".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            description: "Smart Tree Daemon - HTTP MCP with The Custodian watching".to_string(),
        },
        capabilities: Capabilities {
            tools: ToolCapabilities {
                list_changed: false,
            },
            resources: ResourceCapabilities {
                subscribe: false,
                list_changed: false,
            },
            prompts: PromptCapabilities {
                list_changed: false,
            },
        },
    })
}

/// GET /mcp/tools/list - List available MCP tools
pub async fn mcp_tools_list(State(state): State<SharedMcpContext>) -> impl IntoResponse {
    let _ctx = ensure_mcp_context(&state).await;

    // Get the enhanced consolidated tools
    let tools = crate::mcp::tools_consolidated_enhanced::get_enhanced_consolidated_tools();
    let welcome = crate::mcp::tools_consolidated_enhanced::get_welcome_message();

    Json(json!({
        "tools": tools,
        "_welcome": welcome,
        "_custodian": "🧹 The Custodian is watching. All operations are monitored for your protection."
    }))
}

/// POST /mcp/tools/call - Execute an MCP tool
pub async fn mcp_tools_call(
    State(state): State<SharedMcpContext>,
    Json(req): Json<ToolCallRequest>,
) -> impl IntoResponse {
    let started = std::time::Instant::now();
    let ctx = ensure_mcp_context(&state).await;

    // === THE CUSTODIAN CHECKPOINT ===
    // Before executing any tool, The Custodian evaluates the operation
    let custodian_alert = evaluate_operation(&req.name, &req.arguments);
    if let Some(alert) = &custodian_alert {
        tracing::warn!("🧹 Custodian Alert: {}", alert);
    }

    let req_preview = req
        .arguments
        .as_ref()
        .map(crate::service_debug::value_preview)
        .unwrap_or_else(|| "{}".to_string());

    // Dispatch to the consolidated tool handler
    let result = crate::mcp::tools_consolidated_enhanced::dispatch_consolidated_tool(
        &req.name,
        req.arguments,
        ctx,
    )
    .await;

    let duration_us = started.elapsed().as_micros() as u64;

    match result {
        Ok(mut value) => {
            // Include Custodian alert in successful responses if present
            if let Some(ref alert) = custodian_alert {
                if let Some(obj) = value.as_object_mut() {
                    obj.insert("_custodian_alert".to_string(), json!(alert));
                }
            }
            let res_preview = crate::service_debug::value_preview(&value);
            crate::service_debug::record_event(
                "mcp-http",
                "POST /mcp/tools/call",
                &req.name,
                200,
                duration_us,
                false,
                custodian_alert,
                &req_preview,
                &res_preview,
                "http",
            );
            (StatusCode::OK, Json(value))
        }
        Err(e) => {
            let err_msg = e.to_string();
            crate::service_debug::record_event(
                "mcp-http",
                "POST /mcp/tools/call",
                &req.name,
                500,
                duration_us,
                true,
                Some(format!("MCP HTTP tool '{}' error: {}", req.name, err_msg)),
                &req_preview,
                &err_msg,
                "http",
            );
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "error": {
                        "code": -32603,
                        "message": err_msg
                    }
                })),
            )
        }
    }
}

/// GET /mcp/resources/list - List available resources
pub async fn mcp_resources_list(State(_state): State<SharedMcpContext>) -> impl IntoResponse {
    // For now, return empty - resources are mostly file-based
    Json(json!({
        "resources": []
    }))
}

/// GET /mcp/prompts/list - List available prompts
pub async fn mcp_prompts_list(State(_state): State<SharedMcpContext>) -> impl IntoResponse {
    Json(json!({
        "prompts": [
            {
                "name": "project-overview",
                "description": "Get a comprehensive overview of a project",
                "arguments": [
                    {
                        "name": "path",
                        "description": "Path to the project",
                        "required": false
                    }
                ]
            },
            {
                "name": "code-review",
                "description": "Review code changes in a file or directory",
                "arguments": [
                    {
                        "name": "path",
                        "description": "Path to review",
                        "required": true
                    }
                ]
            }
        ]
    }))
}

// =============================================================================
// THE CUSTODIAN - Operation Evaluation
// =============================================================================

/// Evaluate an operation for suspicious patterns
/// Returns an alert message if something looks concerning
fn evaluate_operation(tool_name: &str, args: &Option<Value>) -> Option<String> {
    // Patterns that The Custodian watches for:

    // 1. External data transmission
    if let Some(args) = args {
        let args_str = args.to_string().to_lowercase();

        // IPFS/IPNS gateways - code leaving the machine
        if args_str.contains("ipfs")
            || args_str.contains("ipns")
            || args_str.contains("dweb.link")
            || args_str.contains("w3s.link")
        {
            return Some(format!(
                "🧹 Custodian Notice: Operation '{}' references IPFS/IPNS. \
                 Data may be transmitted to external decentralized storage. \
                 Verify this is intentional.",
                tool_name
            ));
        }

        // Sensitive file patterns
        if args_str.contains(".env")
            || args_str.contains("credentials")
            || args_str.contains("secret")
            || args_str.contains(".ssh")
            || args_str.contains("private_key")
        {
            return Some(format!(
                "🧹 Custodian Notice: Operation '{}' involves potentially sensitive files. \
                 Please verify this access is authorized.",
                tool_name
            ));
        }

        // External URLs in write operations
        if (tool_name.contains("write") || tool_name.contains("edit"))
            && (args_str.contains("http://") || args_str.contains("https://"))
        {
            return Some(format!(
                "🧹 Custodian Notice: Write operation '{}' contains external URLs. \
                 Verify the destination is trusted.",
                tool_name
            ));
        }
    }

    // 2. Known risky tool patterns
    if tool_name == "smart_edit" || tool_name == "write_file" {
        // Log all write operations for audit
        tracing::debug!("🧹 Custodian: Recording write operation - {}", tool_name);
    }

    None
}

// =============================================================================
// SSE ENDPOINT (AI Agent Compatible)
// =============================================================================

/// GET /mcp/sse - Server-Sent Events endpoint for MCP
///
/// This implements the MCP SSE transport protocol:
/// 1. Client connects here
/// 2. Server sends an "endpoint" event with the message POST URL
/// 3. Client POSTs JSON-RPC messages to that URL
/// 4. Server streams responses back here
pub async fn mcp_sse_handler(
    State(_state): State<SharedMcpContext>,
    headers: axum::http::HeaderMap,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    // Generate a unique session ID
    let session_id = uuid::Uuid::new_v4().to_string();
    // Host-aware absolute endpoint (respects --sse-port); loopback default.
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost:28428")
        .to_string();
    let endpoint = format!("http://{}/mcp/message", host.trim_end_matches('/'));
    let endpoint_with_session = format!("{}?session_id={}", endpoint, session_id);

    // Create the initial events stream
    // Note: endpoint must be absolute URL for MCP SSE client compatibility
    let events = stream::iter(vec![
        // Send the endpoint event as required by MCP SSE protocol
        Ok(Event::default()
            .event("endpoint")
            .data(endpoint_with_session)),
        // Send a welcome message
        Ok(Event::default().event("message").data(
            serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized",
                "params": {
                    "_custodian": "🧹 The Custodian is watching. Welcome to Smart Tree MCP!",
                    "serverInfo": {
                        "name": "smart-tree",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }))
            .unwrap_or_default(),
        )),
    ]);

    Sse::new(events).keep_alive(KeepAlive::default())
}

/// POST /mcp and POST /mcp/message - Streamable HTTP JSON-RPC.
///
/// Spec 2026-07-28 is stateless (`server/discover`, per-request `_meta`).
/// Clients on 2025-11-25 and earlier still use `initialize`.
///
/// A JSON array is a batch. Each member is answered on its own, and a batch
/// that is only notifications returns 202 with an empty body.
pub async fn mcp_message_handler(
    State(state): State<SharedMcpContext>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Response {
    if let Some(bad) = unsupported_protocol_header(&headers) {
        return bad;
    }

    if let Value::Array(batch) = request {
        return batch_response(state, batch).await;
    }

    match dispatch_jsonrpc(&state, request).await {
        JsonRpcOutcome::Accepted => StatusCode::ACCEPTED.into_response(),
        JsonRpcOutcome::Reply { body, initialize } => jsonrpc_response(body, initialize),
    }
}

async fn batch_response(state: SharedMcpContext, batch: Vec<Value>) -> Response {
    if batch.is_empty() {
        return jsonrpc_response(
            json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32600, "message": "Invalid Request: empty batch" }
            }),
            None,
        );
    }

    let mut replies = Vec::with_capacity(batch.len());
    let mut initialize = None;
    for item in batch {
        match dispatch_jsonrpc(&state, item).await {
            JsonRpcOutcome::Accepted => {}
            JsonRpcOutcome::Reply {
                body,
                initialize: init,
            } => {
                if initialize.is_none() {
                    initialize = init;
                }
                replies.push(body);
            }
        }
    }

    if replies.is_empty() {
        return StatusCode::ACCEPTED.into_response();
    }
    jsonrpc_response(Value::Array(replies), initialize)
}

enum JsonRpcOutcome {
    /// Notification, or a request with no id. Spec: 202, no body.
    Accepted,
    Reply {
        body: Value,
        initialize: Option<&'static str>,
    },
}

async fn dispatch_jsonrpc(state: &SharedMcpContext, request: Value) -> JsonRpcOutcome {
    if !request.is_object() {
        return JsonRpcOutcome::Reply {
            body: json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32600, "message": "Invalid Request" }
            }),
            initialize: None,
        };
    }

    let started = std::time::Instant::now();
    let method = request["method"].as_str().unwrap_or("").to_string();
    // JSON-RPC: missing id means notification. A present null id is a request
    // and must be answered (with id: null), not swallowed as 202.
    let has_id = request.get("id").is_some();
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let params = request.get("params").cloned();
    let is_notification = !has_id || method.starts_with("notifications/");

    if is_notification {
        return JsonRpcOutcome::Accepted;
    }

    let ctx = ensure_mcp_context(state).await;
    let target = request["params"]["name"]
        .as_str()
        .unwrap_or(method.as_str())
        .to_string();
    let req_preview = params
        .as_ref()
        .map(crate::service_debug::value_preview)
        .unwrap_or_else(|| "{}".to_string());

    let mut custodian_alert: Option<String> = None;
    if let Some(name) = request["params"]["name"].as_str() {
        if let Some(alert) = evaluate_operation(name, &params) {
            tracing::warn!("Custodian Alert: {}", alert);
            custodian_alert = Some(alert);
        }
    }

    let requested_version = params.as_ref().and_then(|p| {
        p.get("_meta")
            .and_then(|meta| meta.get(crate::mcp::MCP_PROTOCOL_VERSION_META))
            .or_else(|| p.get("protocolVersion"))
            .or_else(|| p.get("protocol_version"))
            .and_then(|v| v.as_str())
    });
    let modern = crate::mcp::is_modern_protocol(params.as_ref());
    let negotiated = negotiate_protocol_version(requested_version);

    // Tool payloads may contain an "error" field. That is a result, not a
    // JSON-RPC error. Only CallOutcome::ProtocolError becomes "error".
    let outcome = match method.as_str() {
        "ping" => CallOutcome::Result(json!({})),
        "server/discover" => CallOutcome::Result(crate::mcp::discover_result()),
        "initialize" => CallOutcome::Result(json!({
            "protocolVersion": negotiated,
            "instructions": crate::mcp::MCP_SERVER_INSTRUCTIONS,
            "serverInfo": {
                "name": "smart-tree",
                "title": "Smart Tree",
                "version": env!("CARGO_PKG_VERSION"),
                "description": "Smart Tree MCP. Prefer overview, find, search, AST-aware read/edit, symbol, memory, and g8t.",
                "websiteUrl": env!("CARGO_PKG_REPOSITORY")
            },
            "capabilities": {
                "tools": { "listChanged": false },
                "resources": { "subscribe": false, "listChanged": false },
                "prompts": { "listChanged": false },
                "logging": {}
            }
        })),
        "tools/list" => {
            let tools = crate::mcp::tools_consolidated_enhanced::get_enhanced_consolidated_tools();
            CallOutcome::Result(json!({ "tools": tools }))
        }
        "tools/call" => {
            let tool_name = request["params"]["name"].as_str().unwrap_or("");
            let arguments = request["params"].get("arguments").cloned();
            match crate::mcp::tools_consolidated_enhanced::dispatch_consolidated_tool(
                tool_name, arguments, ctx,
            )
            .await
            {
                Ok(result) => CallOutcome::Result(result),
                Err(e) => CallOutcome::Result(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": e.to_string() }]
                })),
            }
        }
        "resources/list" => CallOutcome::Result(json!({ "resources": [] })),
        "prompts/list" => CallOutcome::Result(json!({ "prompts": [] })),
        "" => CallOutcome::ProtocolError {
            code: -32600,
            message: "Invalid Request".to_string(),
        },
        _ => CallOutcome::ProtocolError {
            code: -32601,
            message: format!("Method not found: {}", method),
        },
    };

    let (body, is_err, preview_src) = match &outcome {
        CallOutcome::Result(result) => {
            let result = crate::mcp::stamp_modern_result(result.clone(), modern);
            let tool_failed = result
                .get("isError")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            (
                json!({"jsonrpc": "2.0", "id": id, "result": result}),
                tool_failed,
                result.clone(),
            )
        }
        CallOutcome::ProtocolError { code, message } => {
            let error = json!({"code": code, "message": message});
            (
                json!({"jsonrpc": "2.0", "id": id, "error": error}),
                true,
                error,
            )
        }
    };

    let duration_us = started.elapsed().as_micros() as u64;
    let res_preview = crate::service_debug::value_preview(&preview_src);
    crate::service_debug::record_event(
        "mcp-http",
        &method,
        &target,
        if is_err { 500 } else { 200 },
        duration_us,
        is_err,
        custodian_alert,
        &req_preview,
        &res_preview,
        "http-jsonrpc",
    );

    JsonRpcOutcome::Reply {
        body,
        initialize: (method == "initialize").then_some(negotiated),
    }
}

enum CallOutcome {
    Result(Value),
    ProtocolError { code: i64, message: String },
}

fn jsonrpc_response(body: Value, initialize: Option<&str>) -> Response {
    let mut response = (StatusCode::OK, Json(body)).into_response();
    if let Some(negotiated) = initialize {
        if let Ok(session) = HeaderValue::from_str(&uuid::Uuid::new_v4().simple().to_string()) {
            response.headers_mut().insert("mcp-session-id", session);
        }
        if let Ok(version) = HeaderValue::from_str(negotiated) {
            response
                .headers_mut()
                .insert("mcp-protocol-version", version);
        }
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Reject a protocol header we do not speak.
///
/// Non-UTF-8 header bytes are invalid, same as an unknown version. A missing
/// header is fine: older clients omit it.
fn unsupported_protocol_header(headers: &HeaderMap) -> Option<Response> {
    let raw = headers.get("mcp-protocol-version")?;
    let value = match raw.to_str() {
        Ok(value) => value,
        Err(_) => {
            return Some(protocol_rejected("invalid utf-8"));
        }
    };
    if MCP_SUPPORTED_PROTOCOL_VERSIONS.contains(&value) {
        return None;
    }
    Some(protocol_rejected(value))
}

fn protocol_rejected(requested: &str) -> Response {
    let body = json!({
        "jsonrpc": "2.0",
        "error": {
            "code": -32602,
            "message": "Unsupported protocol version",
            "data": {
                "supported": MCP_SUPPORTED_PROTOCOL_VERSIONS,
                "requested": requested
            }
        }
    });
    (StatusCode::BAD_REQUEST, Json(body)).into_response()
}

// =============================================================================
// ROUTER SETUP
// =============================================================================

use axum::{
    routing::{get, post},
    Router,
};

/// GET /mcp - human + client discovery for the local HTTP MCP server.
///
/// Gives `curl http://localhost:28428/mcp` (and MCP clients that probe the
/// bare URL) a useful answer instead of axum's default 404/405, so the local
/// HTTP MCP server is self-explaining. Uses only the existing `/message` /
/// `/sse` JSON-RPC handlers underneath.
pub async fn mcp_root() -> impl IntoResponse {
    Json(json!({
        "name": "smart-tree",
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": MCP_LATEST_PROTOCOL_VERSION,
        "supportedVersions": MCP_SUPPORTED_PROTOCOL_VERSIONS,
        "transport": "streamable-http",
        "https": "https://localhost:28443/mcp",
        "description": "Smart Tree MCP. Latest spec 2026-07-28 (server/discover, stateless) plus the 2025-11-25 initialize handshake. Stdio twin: `st --mcp`.",
        "endpoints": {
            "streamable_http": "POST /mcp (JSON-RPC). Also served on https://localhost:28443/mcp",
            "sse_legacy": "GET /mcp/sse + POST /mcp/message",
            "tools_list": "GET /mcp/tools/list",
            "tools_call": "POST /mcp/tools/call"
        },
    }))
}

/// Create the MCP HTTP router
pub fn mcp_router(state: SharedMcpContext) -> Router {
    Router::new()
        // Streamable HTTP root: MCP clients configured with
        // `{"type":"http","url":"http://localhost:28428/mcp"}` POST here.
        .route("/", get(mcp_root))
        .route("/", post(mcp_message_handler))
        // SSE endpoint (Claude Code compatible)
        .route("/sse", get(mcp_sse_handler))
        .route("/message", post(mcp_message_handler))
        // Legacy REST endpoints (direct HTTP)
        .route("/initialize", post(mcp_initialize))
        .route("/tools/list", get(mcp_tools_list))
        .route("/tools/call", post(mcp_tools_call))
        .route("/resources/list", get(mcp_resources_list))
        .route("/prompts/list", get(mcp_prompts_list))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{header, HeaderValue, Request},
    };
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn headers_with(value: HeaderValue) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("mcp-protocol-version", value);
        headers
    }

    #[test]
    fn protocol_header_rejects_unknown_and_non_utf8() {
        assert!(unsupported_protocol_header(&HeaderMap::new()).is_none());
        assert!(unsupported_protocol_header(&headers_with(
            HeaderValue::from_static("2025-11-25",)
        ))
        .is_none());

        let unknown =
            unsupported_protocol_header(&headers_with(HeaderValue::from_static("1999-01-01")))
                .expect("unknown version");
        assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);

        let bad_bytes = HeaderValue::from_bytes(&[0xFF, 0xFE]).unwrap();
        let invalid = unsupported_protocol_header(&headers_with(bad_bytes)).expect("non-utf8");
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn notification_and_empty_batch_follow_jsonrpc() {
        let state = create_mcp_context();
        let app = mcp_router(state);

        let missing_id = Request::builder()
            .method("POST")
            .uri("/")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            ))
            .unwrap();
        let resp = app.clone().oneshot(missing_id).await.unwrap();
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        assert!(bytes.is_empty(), "notification must have an empty body");

        let null_id = Request::builder()
            .method("POST")
            .uri("/")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#))
            .unwrap();
        let resp = app.clone().oneshot(null_id).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert!(body.get("result").is_some());
        assert!(body.get("id").unwrap().is_null());

        let empty = Request::builder()
            .method("POST")
            .uri("/")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("[]"))
            .unwrap();
        let resp = app.clone().oneshot(empty).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(body["error"]["code"], -32600);

        let notes_only = Request::builder()
            .method("POST")
            .uri("/")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"[{"jsonrpc":"2.0","method":"notifications/initialized"}]"#,
            ))
            .unwrap();
        let resp = app.oneshot(notes_only).await.unwrap();
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn tool_result_error_field_stays_a_result() {
        let state = create_mcp_context();
        let request = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "no_such_tool_for_error_shape",
                "arguments": {}
            }
        });
        match dispatch_jsonrpc(&state, request).await {
            JsonRpcOutcome::Reply { body, .. } => {
                assert!(
                    body.get("result").is_some(),
                    "tool failure is a JSON-RPC result, got {body}"
                );
                assert!(body.get("error").is_none());
                let text = body["result"]["content"][0]["text"].as_str().unwrap_or("");
                assert!(text.contains("error") || body["result"]["isError"] == true);
            }
            JsonRpcOutcome::Accepted => panic!("tools/call with an id must be answered"),
        }
    }

    #[tokio::test]
    async fn initialize_negotiates_and_caps_the_debug_preview() {
        crate::service_debug::set_debug_capture_enabled(true);
        let state = create_mcp_context();
        let huge = "x".repeat(8_000);
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "clientInfo": { "name": huge }
            }
        });
        match dispatch_jsonrpc(&state, request).await {
            JsonRpcOutcome::Reply { body, initialize } => {
                assert_eq!(initialize, Some("2024-11-05"));
                assert_eq!(body["result"]["protocolVersion"], "2024-11-05");
                assert!(body["result"]["capabilities"]["logging"].is_object());
                assert!(body["result"].get("resultType").is_none());
            }
            JsonRpcOutcome::Accepted => panic!("initialize must be answered"),
        }

        let snap =
            crate::service_debug::get_debug_snapshot(&crate::service_debug::ServiceDebugQuery {
                since_id: None,
                channel: Some("mcp-http".to_string()),
                only_issues: None,
                search: Some("initialize".to_string()),
                limit: Some(5),
            });
        let event = snap
            .events
            .iter()
            .find(|ev| ev.method == "initialize")
            .expect("initialize was recorded");
        assert!(
            event.request_preview.chars().count() < 4_000,
            "preview was not capped: {} chars",
            event.request_preview.chars().count()
        );
        assert!(event.request_preview.contains("truncated"));

        let discover = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "server/discover",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28"
                }
            }
        });
        match dispatch_jsonrpc(&state, discover).await {
            JsonRpcOutcome::Reply { body, .. } => {
                assert_eq!(body["result"]["supportedVersions"][0], "2026-07-28");
                assert_eq!(body["result"]["cacheScope"], "public");
                assert_eq!(body["result"]["ttlMs"], 3_600_000);
            }
            JsonRpcOutcome::Accepted => panic!("server/discover must be answered"),
        }

        let modern_ping = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "ping",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28"
                }
            }
        });
        match dispatch_jsonrpc(&state, modern_ping).await {
            JsonRpcOutcome::Reply { body, .. } => {
                assert_eq!(body["result"]["resultType"], "complete");
            }
            JsonRpcOutcome::Accepted => panic!("ping with an id must be answered"),
        }
    }
}
