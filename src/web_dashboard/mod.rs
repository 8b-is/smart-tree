//! Web Dashboard - Browser-based terminal + file browser
//!
//! A lightweight alternative to egui that runs in any browser.
//! Features:
//! - Real PTY terminal (bash/zsh with colors, vim support)
//! - File browser with navigation
//! - Markdown preview
//! - Cool terminal aesthetic
//! - Real-time MCP activity visualization (Wave Compass)
//! - User hints/nudges for AI collaboration
//! - HTTP MCP endpoints (The Custodian watches all operations)

mod api;
mod assets;
mod collab;
pub mod mcp_http;
pub mod providers;
mod pty;
mod server;
pub mod state_sync;
pub mod voice;
mod websocket;

pub use assets::FAVICON_ICO;
pub use mcp_http::{create_mcp_context, mcp_router, SharedMcpContext};
pub use server::start_server;
pub use state_sync::{McpActivityState, UserHintsQueue};

use crate::collaboration::{create_hub, SharedCollabHub};
use crate::in_memory_logger::InMemoryLogStore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use tokio::sync::{oneshot, RwLock};

#[derive(Debug)]
pub struct PromptManager {
    pub next_id: AtomicUsize,
    pub pending: Arc<RwLock<HashMap<String, oneshot::Sender<String>>>>,
    pub active_prompts: Arc<RwLock<HashMap<String, String>>>, // id -> question
}

impl Default for PromptManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PromptManager {
    pub fn new() -> Self {
        Self {
            next_id: AtomicUsize::new(1),
            pending: Arc::new(RwLock::new(HashMap::new())),
            active_prompts: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

/// Shared MCP activity state (thread-safe access from MCP and dashboard)
pub type SharedMcpActivity = Arc<RwLock<McpActivityState>>;

/// Shared user hints queue (browser → MCP)
pub type SharedUserHints = Arc<RwLock<UserHintsQueue>>;

/// Shared state for the web dashboard
#[derive(Debug)]
pub struct DashboardState {
    /// Current working directory for file browser
    pub cwd: PathBuf,
    /// Active PTY sessions
    pub pty_sessions: HashMap<String, pty::PtyHandle>,
    /// Number of active WebSocket connections
    pub connections: usize,
    /// In-memory store for recent log entries
    pub log_store: InMemoryLogStore,
    /// Real-time MCP activity tracking (for Wave Compass)
    pub mcp_activity: SharedMcpActivity,
    /// User hints queue (from browser to AI)
    pub user_hints: SharedUserHints,
    /// Collaboration hub for dashboard sessions
    pub collab_hub: SharedCollabHub,
    /// Pending AI prompts waiting for user answers
    pub prompt_manager: PromptManager,
    /// Per-instance 256-bit random session token required for terminal WebSocket auth
    pub session_token: String,
}

fn generate_session_token() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let bytes: [u8; 32] = rng.gen();
    hex::encode(bytes)
}

/// Extract a dashboard session/auth token from `Authorization: Bearer <token>`,
/// `X-Dashboard-Token: <token>`, or `Cookie: st_dashboard_session=<token>`.
pub(crate) fn extract_dashboard_token(headers: &axum::http::HeaderMap) -> Option<String> {
    if let Some(auth) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(tok) = auth.strip_prefix("Bearer ") {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    if let Some(tok) = headers
        .get("x-dashboard-token")
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    for value in headers.get_all(axum::http::header::COOKIE) {
        if let Ok(raw) = value.to_str() {
            for part in raw.split(';') {
                if let Some(tok) = part.trim().strip_prefix("st_dashboard_session=") {
                    if !tok.is_empty() {
                        return Some(tok.to_string());
                    }
                }
            }
        }
    }
    None
}

impl DashboardState {
    pub fn new(cwd: PathBuf, log_store: InMemoryLogStore) -> Self {
        Self {
            cwd,
            pty_sessions: HashMap::new(),
            connections: 0,
            log_store,
            mcp_activity: Arc::new(RwLock::new(McpActivityState::default())),
            user_hints: Arc::new(RwLock::new(UserHintsQueue::default())),
            collab_hub: create_hub(),
            prompt_manager: PromptManager::new(),
            session_token: generate_session_token(),
        }
    }

    /// Get a clone of the MCP activity state for sharing with MCP context
    pub fn mcp_activity_handle(&self) -> SharedMcpActivity {
        Arc::clone(&self.mcp_activity)
    }

    /// Get a clone of the user hints queue for sharing with MCP context
    pub fn user_hints_handle(&self) -> SharedUserHints {
        Arc::clone(&self.user_hints)
    }
}

/// Message types for terminal WebSocket
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalMessage {
    /// Input from client to PTY
    Input { data: String },
    /// Resize terminal
    Resize { cols: u16, rows: u16 },
    /// Output from PTY to client
    Output { data: String },
    /// A system message (e.g., connection info)
    System { message: String },
    /// PTY process exited
    Exit { code: i32 },
    /// Error occurred
    Error { message: String },
    /// Keepalive ping
    Ping,
    /// Keepalive pong
    Pong,
}

/// File tree node for API responses
#[derive(Debug, Serialize, Deserialize)]
pub struct FileTreeNode {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: i64,
    pub file_type: String,
}

pub type SharedState = Arc<RwLock<DashboardState>>;
