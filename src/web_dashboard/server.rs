//! Axum HTTP server for the web dashboard

use super::{
    api, assets, collab, providers, state_sync, voice, websocket, DashboardState, SharedState,
};
use crate::in_memory_logger::InMemoryLogStore;
use anyhow::Result;
use axum::{
    body::Body,
    extract::{ConnectInfo, State},
    http::{header, HeaderName, HeaderValue, Method, Request, StatusCode},
    middleware::Next,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Router,
};
use ipnet::IpNet;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;
use tower_http::cors::{AllowOrigin, CorsLayer};

/// Allowed networks for connection filtering
#[derive(Clone)]
pub(crate) struct AllowedNetworks {
    networks: Vec<IpNet>,
    allow_all: bool,
}

impl AllowedNetworks {
    pub(crate) fn new(cidrs: Vec<String>) -> Self {
        if cidrs.is_empty() {
            // Default: localhost only
            return Self {
                networks: vec!["127.0.0.0/8".parse().unwrap(), "::1/128".parse().unwrap()],
                allow_all: false,
            };
        }

        let mut networks = Vec::new();
        let mut allow_all = false;

        for cidr in cidrs {
            if cidr == "0.0.0.0/0" || cidr == "::/0" || cidr == "any" {
                allow_all = true;
                break;
            }
            if let Ok(net) = cidr.parse::<IpNet>() {
                networks.push(net);
            } else {
                eprintln!("Warning: Invalid CIDR '{}', ignoring", cidr);
            }
        }

        Self {
            networks,
            allow_all,
        }
    }

    pub(crate) fn is_loopback_only(&self) -> bool {
        !self.allow_all && self.networks.iter().all(|net| net.addr().is_loopback())
    }

    pub(crate) fn is_allowed(&self, ip: IpAddr) -> bool {
        if self.allow_all {
            return true;
        }
        // Always allow localhost
        if ip.is_loopback() {
            return true;
        }
        self.networks.iter().any(|net| net.contains(&ip))
    }

    /// Strict `Origin` allowlist for CORS and WebSocket upgrades.
    /// Defaults to loopback-only (`http(s)://localhost`, `127.x.x.x`, `[::1]`).
    /// Never permits `Origin: null` or arbitrary public domains.
    pub(crate) fn is_origin_allowed(&self, origin: &str) -> bool {
        if crate::daemon::is_loopback_origin(origin) {
            return true;
        }
        if self.is_loopback_only() {
            return false;
        }
        let Some(rest) = origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
        else {
            return false;
        };
        if rest.bytes().any(|b| {
            b.is_ascii_whitespace()
                || b.is_ascii_control()
                || matches!(b, b'/' | b'\\' | b'?' | b'#' | b'@')
        }) {
            return false;
        }
        let host_part = if let Some(bracketed) = rest.strip_prefix('[') {
            let Some(close) = bracketed.find(']') else {
                return false;
            };
            let tail = &bracketed[close + 1..];
            if !tail.is_empty() {
                let Some(port) = tail.strip_prefix(':') else {
                    return false;
                };
                if port.parse::<u16>().is_err() {
                    return false;
                }
            }
            &bracketed[..close]
        } else if let Some((h, port)) = rest.split_once(':') {
            if port.contains(':') || port.parse::<u16>().is_err() {
                return false;
            }
            h
        } else {
            rest
        };

        if let Ok(ip) = host_part.parse::<IpAddr>() {
            return self.is_allowed(ip);
        }
        false
    }
}

/// Middleware to enforce network allowlist and loopback DNS-rebinding Host checks.
async fn check_allowed_network(
    State(allowed): State<AllowedNetworks>,
    req: Request<Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    let peer_allowed = match req.extensions().get::<ConnectInfo<SocketAddr>>() {
        Some(ConnectInfo(addr)) => allowed.is_allowed(addr.ip()),
        None => allowed.allow_all,
    };

    if !peer_allowed {
        return Err(StatusCode::FORBIDDEN);
    }

    // When bound loopback-only (default), enforce strict loopback Host header
    // to defend against browser DNS rebinding.
    if allowed.is_loopback_only() {
        let mut hosts = req.headers().get_all(header::HOST).iter();
        let host = match (hosts.next(), hosts.next()) {
            (Some(_), Some(_)) => return Err(StatusCode::FORBIDDEN),
            (Some(h), None) => match h.to_str() {
                Ok(s) => Some(s),
                Err(_) => return Err(StatusCode::FORBIDDEN),
            },
            (None, _) => req.uri().authority().map(|a| a.as_str()),
        };
        if !host.is_some_and(crate::daemon::is_loopback_host) {
            return Err(StatusCode::FORBIDDEN);
        }
    }

    Ok(next.run(req).await)
}

/// Capture non-polling dashboard API calls and errors into the Realtime Service Debug ring.
async fn dashboard_debug_middleware(req: Request<Body>, next: Next) -> Response {
    let started = std::time::Instant::now();
    let method = req.method().to_string();
    let path = req.uri().path().to_string();
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{}", q))
        .unwrap_or_default();

    let res = next.run(req).await;
    let status = res.status().as_u16();
    let duration_us = started.elapsed().as_micros() as u64;
    let is_err = status >= 400;

    let is_static_or_poll = path == "/"
        || path == "/favicon.ico"
        || path.ends_with(".js")
        || path.ends_with(".css")
        || path.starts_with("/api/debug")
        || path == "/api/health"
        || path == "/api/prompt"
        || path.starts_with("/ws/");

    // Favicon misses are browser chrome, not a service failure.
    if path != "/favicon.ico" && (!is_static_or_poll || is_err) {
        let method_label = format!("{} {}", method, path);
        let req_preview = if query.is_empty() {
            method_label.clone()
        } else {
            format!("{}{}", method_label, query)
        };
        let issue = if is_err {
            Some(format!("Dashboard HTTP {} on {}", status, req_preview))
        } else {
            None
        };
        crate::service_debug::record_event(
            "http-api",
            &method_label,
            &path,
            status,
            duration_us,
            is_err,
            issue,
            &req_preview,
            &format!("HTTP {}", status),
            "web-dashboard",
        );
    }

    res
}

/// Build the hardened web dashboard Axum router with network allowlist middleware,
/// strict loopback Origin CORS policy, and authenticated WebSocket/file routes.
pub(crate) fn build_dashboard_router(state: SharedState, allowed: AllowedNetworks) -> Router {
    let cors_allowed = allowed.clone();
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin: &HeaderValue, _| {
            origin
                .to_str()
                .is_ok_and(|o| cors_allowed.is_origin_allowed(o))
        }))
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            HeaderName::from_static("x-dashboard-token"),
        ])
        .allow_credentials(true);

    Router::new()
        // Static assets
        .route("/", get(serve_index))
        .route("/style.css", get(serve_css))
        .route("/app.js", get(serve_js))
        .route("/xterm.min.js", get(serve_xterm_js))
        .route("/xterm.css", get(serve_xterm_css))
        .route("/xterm-addon-fit.min.js", get(serve_xterm_fit_js))
        .route("/marked.min.js", get(serve_marked_js))
        .route("/favicon.ico", get(serve_favicon))
        // API endpoints
        .route("/api/health", get(api::health))
        .route("/api/files", get(api::list_files))
        .route("/api/file", get(api::read_file))
        .route("/api/file", post(api::write_file))
        .route("/api/tree", get(api::get_tree))
        .route("/api/markdown", get(api::render_markdown))
        .route("/api/logs", get(api::get_logs))
        // Config endpoints
        .route(
            "/api/config/layout",
            get(api::get_layout_config).post(api::save_layout_config),
        )
        .route(
            "/api/config/theme",
            get(api::get_theme_config).post(api::save_theme_config),
        )
        // Prompt endpoints
        .route(
            "/api/prompt",
            get(api::get_active_prompts).post(api::ask_prompt),
        )
        .route("/api/prompt/:prompt_id/answer", post(api::answer_prompt))
        // Universal AI Providers, OAuth Hub & Grandma's 1-Click Website Maker
        .route("/api/providers", get(providers::get_providers))
        .route(
            "/api/providers/discover",
            post(providers::discover_providers),
        )
        .route("/api/providers/toggle", post(providers::toggle_provider))
        .route(
            "/api/providers/configure",
            post(providers::configure_provider),
        )
        .route(
            "/api/providers/disconnect",
            post(providers::disconnect_provider),
        )
        .route(
            "/api/providers/oauth/start",
            post(providers::start_oauth_flow),
        )
        .route(
            "/api/providers/oauth/status",
            get(providers::get_oauth_status),
        )
        .route(
            "/api/providers/import-opencode",
            post(providers::import_opencode_auth),
        )
        .route(
            "/api/providers/pq-bench",
            post(providers::run_pq_bench_endpoint),
        )
        .route(
            "/api/website/generate",
            post(providers::generate_grandma_website),
        )
        .route(
            "/api/website/preview/:slug",
            get(providers::preview_website),
        )
        // WebSocket endpoints
        .route("/ws/terminal", get(websocket::terminal_handler))
        .route("/ws/state", get(state_sync::state_handler))
        .route("/ws/collab", get(collab::collab_handler))
        // Voice API endpoints (stub handlers if feature disabled)
        .route("/api/voice/transcribe", post(voice::transcribe))
        .route("/api/voice/register", post(voice::register_speaker))
        .route("/api/voice/speak", post(voice::speak))
        // Realtime Service Debug Mode API + Visual Studio Live Diff /flow Broadcaster
        .route("/flow", get(api::serve_flow_page))
        .route("/api/flow/feed", get(api::get_flow_feed))
        .route("/api/debug/events", get(api::get_debug_events))
        .route("/api/debug/clear", post(api::clear_debug_events))
        .route("/api/debug/toggle", post(api::toggle_debug_capture))
        .route("/api/debug/test", post(api::inject_debug_test))
        .route("/api/debug/comment", post(api::post_debug_comment))
        .layer(axum::middleware::from_fn(dashboard_debug_middleware))
        .layer(axum::Extension(allowed.clone()))
        .layer(cors)
        .layer(axum::middleware::from_fn_with_state(
            allowed,
            check_allowed_network,
        ))
        .with_state(state)
}

/// Start the web dashboard server
pub async fn start_server(
    port: u16,
    open_browser: bool,
    allow_networks: Vec<String>,
    log_store: InMemoryLogStore,
) -> Result<()> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let state: SharedState = Arc::new(RwLock::new(DashboardState::new(cwd, log_store)));

    let has_explicit_networks = !allow_networks.is_empty();
    let allowed = AllowedNetworks::new(allow_networks.clone());
    let bind_all = has_explicit_networks || allowed.allow_all;

    let app = build_dashboard_router(state, allowed.clone());

    // Bind to all interfaces if networks specified, localhost otherwise
    let bind_addr: IpAddr = if bind_all {
        [0, 0, 0, 0].into()
    } else {
        [127, 0, 0, 1].into()
    };
    let addr = SocketAddr::from((bind_addr, port));

    println!("\x1b[32m");
    println!("  ╔══════════════════════════════════════════════════════╗");
    println!("  ║        Smart Tree Web Dashboard                      ║");
    println!("  ╠══════════════════════════════════════════════════════╣");
    if bind_all {
        println!(
            "  ║  http://0.0.0.0:{}                                ║",
            port
        );
        println!("  ║                                                      ║");
        println!("  ║  Allowed networks:                                   ║");
        if allowed.allow_all {
            println!("  ║    ANY (0.0.0.0/0)                                   ║");
        } else {
            for net in &allowed.networks {
                if !net.addr().is_loopback() {
                    println!("  ║    {}                                       ║", net);
                }
            }
        }
    } else {
        println!(
            "  ║  http://127.0.0.1:{}                              ║",
            port
        );
        println!("  ║                                                      ║");
        println!("  ║  Localhost only (use --allow for network access)     ║");
    }
    println!("  ║                                                      ║");
    println!("  ║  Terminal: Real PTY with bash/zsh                    ║");
    println!("  ║  Files: Browse and edit                              ║");
    println!("  ║  Preview: Markdown rendering                         ║");
    println!("  ╚══════════════════════════════════════════════════════╝");
    println!("\x1b[0m");

    if open_browser {
        let url = format!("http://127.0.0.1:{}", port);
        if let Err(e) = open::that(&url) {
            eprintln!("Failed to open browser: {}", e);
        }
    }

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;

    Ok(())
}

// Static asset handlers
async fn serve_index(State(state): State<SharedState>) -> impl IntoResponse {
    let token = state.read().await.session_token.clone();
    let cookie = format!(
        "st_dashboard_session={}; Path=/; HttpOnly; SameSite=Strict",
        token
    );
    let mut resp = Html(assets::INDEX_HTML).into_response();
    if let Ok(cookie_val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, cookie_val);
    }
    resp.headers_mut()
        .insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    resp.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'none'"),
    );
    resp
}

async fn serve_css() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/css")], assets::STYLE_CSS)
}

async fn serve_js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/javascript")],
        assets::APP_JS,
    )
}

async fn serve_xterm_js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/javascript")],
        assets::XTERM_JS,
    )
}

async fn serve_xterm_css() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/css")], assets::XTERM_CSS)
}

async fn serve_xterm_fit_js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/javascript")],
        assets::XTERM_FIT_JS,
    )
}

async fn serve_marked_js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/javascript")],
        assets::MARKED_JS,
    )
}

async fn serve_favicon() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "image/x-icon"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        assets::FAVICON_ICO,
    )
}

#[cfg(test)]
mod security_tests {
    use super::*;
    use crate::in_memory_logger::InMemoryLogStore;

    #[test]
    fn allowed_networks_and_origin_policy_reject_external_hosts() {
        let local_only = AllowedNetworks::new(vec![]);
        assert!(local_only.is_loopback_only());
        assert!(local_only.is_allowed("127.0.0.1".parse().unwrap()));
        assert!(!local_only.is_allowed("192.168.1.10".parse().unwrap()));
        assert!(!local_only.is_allowed("8.8.8.8".parse().unwrap()));

        assert!(local_only.is_origin_allowed("http://127.0.0.1:28429"));
        assert!(local_only.is_origin_allowed("http://localhost:28429"));
        assert!(local_only.is_origin_allowed("http://[::1]:28429"));
        assert!(!local_only.is_origin_allowed("https://evil.com"));
        assert!(!local_only.is_origin_allowed("http://localhost.evil.com"));
        assert!(!local_only.is_origin_allowed("null"));
        assert!(!local_only.is_origin_allowed("http://192.168.1.10:28429"));

        let lan_allowed = AllowedNetworks::new(vec!["10.0.0.0/8".to_string()]);
        assert!(!lan_allowed.is_loopback_only());
        assert!(lan_allowed.is_allowed("10.1.2.3".parse().unwrap()));
        assert!(!lan_allowed.is_allowed("8.8.8.8".parse().unwrap()));
        assert!(lan_allowed.is_origin_allowed("http://10.1.2.3:28429"));
        assert!(!lan_allowed.is_origin_allowed("https://evil.com"));
    }

    #[tokio::test]
    async fn dashboard_blocks_cswsh_cors_dns_rebinding_and_api_file_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        let work_dir = tmp.path().join("workspace");
        let outside_dir = tmp.path().join("outside");
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();
        std::fs::write(work_dir.join("inside.txt"), "safe content").unwrap();
        std::fs::write(outside_dir.join("secret.txt"), "top secret").unwrap();
        // Create oversized file (> MAX_API_READ_BYTES)
        std::fs::write(
            work_dir.join("huge.txt"),
            vec![b'A'; (api::MAX_API_READ_BYTES as usize) + 64],
        )
        .unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                outside_dir.join("secret.txt"),
                work_dir.join("escape_link.txt"),
            )
            .unwrap();
            std::os::unix::fs::symlink(
                outside_dir.join("dangling_target.txt"),
                work_dir.join("dangling_link.txt"),
            )
            .unwrap();
        }

        let state: SharedState = Arc::new(RwLock::new(DashboardState::new(
            work_dir.clone(),
            InMemoryLogStore::new(),
        )));
        let session_token = state.read().await.session_token.clone();
        assert_eq!(session_token.len(), 64);

        let app = build_dashboard_router(state, AllowedNetworks::new(vec![]));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{addr}");

        // 1. Index sets HttpOnly SameSite=Strict session cookie and anti-framing headers
        let idx = client.get(format!("{base}/")).send().await.unwrap();
        assert_eq!(idx.status(), StatusCode::OK);
        let set_cookie = idx.headers().get("set-cookie").unwrap().to_str().unwrap();
        assert!(set_cookie.contains(&format!("st_dashboard_session={session_token}")));
        assert!(set_cookie.contains("HttpOnly"));
        assert!(set_cookie.contains("SameSite=Strict"));
        assert_eq!(idx.headers().get("x-frame-options").unwrap(), "DENY");

        // 2. DNS rebinding Host rejected by check_allowed_network middleware
        let rebind = client
            .get(format!("{base}/api/health"))
            .header("Host", "evil.com:28429")
            .send()
            .await
            .unwrap();
        assert_eq!(rebind.status(), StatusCode::FORBIDDEN);

        // 3. CORS refuses evil Origin (no Access-Control-Allow-Origin echoed)
        let evil_cors = client
            .get(format!("{base}/api/health"))
            .header("Origin", "https://evil.com")
            .send()
            .await
            .unwrap();
        assert!(evil_cors
            .headers()
            .get("access-control-allow-origin")
            .is_none());

        // Loopback Origin IS permitted by CORS
        let local_origin = format!("http://127.0.0.1:{}", addr.port());
        let ok_cors = client
            .get(format!("{base}/api/health"))
            .header("Origin", &local_origin)
            .send()
            .await
            .unwrap();
        assert_eq!(
            ok_cors
                .headers()
                .get("access-control-allow-origin")
                .unwrap(),
            local_origin.as_str()
        );

        // 4. `/ws/terminal` rejects missing Origin, evil Origin (even with valid token),
        //    and missing/invalid session token BEFORE WebSocket upgrade.
        let ws_no_origin = client
            .get(format!("{base}/ws/terminal"))
            .header("Authorization", format!("Bearer {session_token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(ws_no_origin.status(), StatusCode::FORBIDDEN);

        let ws_evil_origin = client
            .get(format!("{base}/ws/terminal"))
            .header("Origin", "https://evil.com")
            .header("Authorization", format!("Bearer {session_token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(ws_evil_origin.status(), StatusCode::FORBIDDEN);

        let ws_no_token = client
            .get(format!("{base}/ws/terminal"))
            .header("Origin", &local_origin)
            .send()
            .await
            .unwrap();
        assert_eq!(ws_no_token.status(), StatusCode::UNAUTHORIZED);

        let ws_wrong_token = client
            .get(format!("{base}/ws/terminal"))
            .header("Origin", &local_origin)
            .header("Authorization", "Bearer wrong_token")
            .send()
            .await
            .unwrap();
        assert_eq!(ws_wrong_token.status(), StatusCode::UNAUTHORIZED);

        // Valid Origin + valid token passes Origin/Auth gates (fails only WS upgrade headers -> 400)
        let ws_authed_non_upgrade = client
            .get(format!("{base}/ws/terminal"))
            .header("Origin", &local_origin)
            .header("Authorization", format!("Bearer {session_token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(ws_authed_non_upgrade.status(), StatusCode::BAD_REQUEST);

        // 5. `/api/file` rejects traversal, absolute outside paths, escaping symlinks, and oversized payloads
        let abs_read = client
            .get(format!("{base}/api/file"))
            .query(&[(
                "path",
                outside_dir.join("secret.txt").to_string_lossy().as_ref(),
            )])
            .send()
            .await
            .unwrap();
        assert_eq!(abs_read.status(), StatusCode::FORBIDDEN);

        let rel_read = client
            .get(format!("{base}/api/file"))
            .query(&[("path", "../outside/secret.txt")])
            .send()
            .await
            .unwrap();
        assert_eq!(rel_read.status(), StatusCode::FORBIDDEN);

        let huge_read = client
            .get(format!("{base}/api/file"))
            .query(&[("path", "huge.txt")])
            .send()
            .await
            .unwrap();
        assert_eq!(huge_read.status(), StatusCode::PAYLOAD_TOO_LARGE);

        let good_read = client
            .get(format!("{base}/api/file"))
            .query(&[("path", "inside.txt")])
            .send()
            .await
            .unwrap();
        assert_eq!(good_read.status(), StatusCode::OK);

        let trav_write = client
            .post(format!("{base}/api/file"))
            .json(&serde_json::json!({
                "path": "../outside/pwned.txt",
                "content": "pwned"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(trav_write.status(), StatusCode::FORBIDDEN);
        assert!(!outside_dir.join("pwned.txt").exists());

        #[cfg(unix)]
        {
            let sym_read = client
                .get(format!("{base}/api/file"))
                .query(&[("path", "escape_link.txt")])
                .send()
                .await
                .unwrap();
            assert_eq!(sym_read.status(), StatusCode::FORBIDDEN);

            let sym_write = client
                .post(format!("{base}/api/file"))
                .json(&serde_json::json!({
                    "path": "escape_link.txt",
                    "content": "overwrite"
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(sym_write.status(), StatusCode::FORBIDDEN);
            assert_eq!(
                std::fs::read_to_string(outside_dir.join("secret.txt")).unwrap(),
                "top secret"
            );

            let dangling_write = client
                .post(format!("{base}/api/file"))
                .json(&serde_json::json!({
                    "path": "dangling_link.txt",
                    "content": "create outside"
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(dangling_write.status(), StatusCode::FORBIDDEN);
            assert!(!outside_dir.join("dangling_target.txt").exists());
        }

        // Legitimate create inside workspace works
        let good_write = client
            .post(format!("{base}/api/file"))
            .json(&serde_json::json!({
                "path": "created.txt",
                "content": "clean write"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(good_write.status(), StatusCode::OK);
        assert_eq!(
            std::fs::read_to_string(work_dir.join("created.txt")).unwrap(),
            "clean write"
        );

        // Oversized write rejected with 413 Payload Too Large (using small limit test via DefaultBodyLimit or direct handler check)
        let oversized = "x".repeat(api::MAX_API_WRITE_BYTES + 16);
        let big_write = client
            .post(format!("{base}/api/file"))
            .json(&serde_json::json!({
                "path": "too_big.txt",
                "content": oversized
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(big_write.status(), StatusCode::PAYLOAD_TOO_LARGE);

        drop(client);
        server.abort();
        let _ = server.await;
    }
}

#[cfg(test)]
mod favicon_tests {
    use super::*;

    #[tokio::test]
    async fn favicon_is_the_embedded_ico() {
        let state = Arc::new(tokio::sync::RwLock::new(DashboardState::new(
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            InMemoryLogStore::new(),
        )));
        let app = build_dashboard_router(state, AllowedNetworks::new(vec![]));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client
            .get(format!("http://{addr}/favicon.ico"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("image/x-icon")
        );
        let bytes = resp.bytes().await.unwrap();
        assert_eq!(bytes.as_ref(), crate::web_dashboard::FAVICON_ICO);
        assert_eq!(bytes.len(), 1150);
        assert_eq!(&bytes[..4], &[0x00, 0x00, 0x01, 0x00]);

        server.abort();
    }
}
