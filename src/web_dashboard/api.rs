//! REST API endpoints for file browser and system state

use super::{FileTreeNode, SharedState};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Deserialize)]
pub struct PathQuery {
    path: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TreeQuery {
    path: Option<String>,
    depth: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    status: String,
    version: String,
    connections: usize,
    git_branch: Option<String>,
    cwd: String,
}

#[derive(Debug, Serialize)]
pub struct FileContent {
    path: String,
    content: String,
    is_binary: bool,
    size: u64,
    mime_type: String,
}

#[derive(Debug, Deserialize)]
pub struct WriteFileRequest {
    path: String,
    content: String,
}

/// Health check endpoint
pub async fn health(State(state): State<SharedState>) -> Json<HealthResponse> {
    let state_guard = state.read().await;
    let connections = state_guard.connections;
    let cwd = state_guard.cwd.clone();
    drop(state_guard);

    // Try to get git branch
    let git_branch = get_git_branch(&cwd);

    Json(HealthResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        connections,
        git_branch,
        cwd: cwd.to_string_lossy().to_string(),
    })
}

/// Get current git branch by reading .git/HEAD
fn get_git_branch(cwd: &std::path::Path) -> Option<String> {
    // Walk up to find .git directory
    let mut current = cwd.to_path_buf();
    loop {
        let git_dir = current.join(".git");
        if git_dir.exists() {
            let head_path = git_dir.join("HEAD");
            if let Ok(content) = fs::read_to_string(&head_path) {
                let content = content.trim();
                // ref: refs/heads/branch-name
                if let Some(branch) = content.strip_prefix("ref: refs/heads/") {
                    return Some(branch.to_string());
                }
                // Detached HEAD - return short hash
                if content.len() >= 7 {
                    return Some(format!("({})", &content[..7]));
                }
            }
            break;
        }
        if !current.pop() {
            break;
        }
    }
    None
}

/// Maximum file size served by web dashboard read/markdown endpoints (1 MiB).
const MAX_WEB_FILE_READ_BYTES: u64 = 1_000_000;

/// Resolve `requested` relative to `base` and enforce strict canonicalized containment
/// inside `base` (blocking `../` traversal, external absolute paths, and symlink escapes).
/// When `allow_nonexistent_leaf` is `true` (used by `write_file`), resolves the deepest
/// existing ancestor and validates that all trailing components are normal (no `..` or
/// dangling symlinks).
pub fn resolve_contained_path(
    base: &std::path::Path,
    requested: &str,
    allow_nonexistent_leaf: bool,
) -> Result<PathBuf, (StatusCode, String)> {
    let base_canon = base.canonicalize().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Workspace root inaccessible: {}", e),
        )
    })?;

    let req_path = std::path::Path::new(requested);
    let candidate = if req_path.is_absolute() {
        req_path.to_path_buf()
    } else {
        base_canon.join(req_path)
    };

    if !allow_nonexistent_leaf {
        let target_canon = candidate
            .canonicalize()
            .map_err(|e| (StatusCode::NOT_FOUND, format!("Path not found: {}", e)))?;
        if !target_canon.starts_with(&base_canon) {
            return Err((
                StatusCode::FORBIDDEN,
                "Path outside workspace root denied".to_string(),
            ));
        }
        return Ok(target_canon);
    }

    // For writes: if the target already exists, canonicalize directly and check containment.
    if candidate.exists() {
        let target_canon = candidate
            .canonicalize()
            .map_err(|e| (StatusCode::BAD_REQUEST, format!("Invalid path: {}", e)))?;
        if !target_canon.starts_with(&base_canon) {
            return Err((
                StatusCode::FORBIDDEN,
                "Path outside workspace root denied".to_string(),
            ));
        }
        return Ok(target_canon);
    }

    // Reject dangling symlinks at the target path so writes cannot escape via symlink creation.
    if candidate.symlink_metadata().is_ok() {
        return Err((
            StatusCode::FORBIDDEN,
            "Writing through dangling symlink denied".to_string(),
        ));
    }

    // Walk up to the deepest existing ancestor, collecting trailing path components.
    let mut current = candidate.as_path();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    while !current.exists() {
        if current.symlink_metadata().is_ok() {
            return Err((
                StatusCode::FORBIDDEN,
                "Path contains dangling symlink".to_string(),
            ));
        }
        let Some(name) = current.file_name() else {
            return Err((
                StatusCode::FORBIDDEN,
                "Path outside workspace root denied".to_string(),
            ));
        };
        if name == ".." || name == "." {
            return Err((
                StatusCode::FORBIDDEN,
                "Path traversal in nonexistent path denied".to_string(),
            ));
        }
        suffix.push(name.to_os_string());
        let Some(parent) = current.parent() else {
            return Err((
                StatusCode::FORBIDDEN,
                "Path outside workspace root denied".to_string(),
            ));
        };
        current = parent;
    }

    let mut resolved = current.canonicalize().map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            format!("Invalid parent path: {}", e),
        )
    })?;
    if !resolved.starts_with(&base_canon) {
        return Err((
            StatusCode::FORBIDDEN,
            "Path outside workspace root denied".to_string(),
        ));
    }
    for comp in suffix.into_iter().rev() {
        resolved.push(comp);
    }
    if !resolved.starts_with(&base_canon) {
        return Err((
            StatusCode::FORBIDDEN,
            "Path outside workspace root denied".to_string(),
        ));
    }
    Ok(resolved)
}

/// List files in a directory
pub async fn list_files(
    State(state): State<SharedState>,
    Query(query): Query<PathQuery>,
) -> Result<Json<Vec<FileTreeNode>>, (StatusCode, String)> {
    let base_path = {
        let s = state.read().await;
        s.cwd.clone()
    };

    let path = match &query.path {
        Some(p) => resolve_contained_path(&base_path, p, false)?,
        None => base_path
            .canonicalize()
            .map_err(|e| (StatusCode::NOT_FOUND, format!("Path not found: {}", e)))?,
    };

    let mut entries = Vec::new();

    let read_dir = fs::read_dir(&path).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to read directory: {}", e),
        )
    })?;

    for entry in read_dir.flatten() {
        let metadata = entry.metadata().ok();
        let is_dir = metadata.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
        let modified = metadata
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let name = entry.file_name().to_string_lossy().to_string();
        let file_type = if is_dir {
            "directory".to_string()
        } else {
            get_file_type(&name)
        };

        entries.push(FileTreeNode {
            name,
            path: entry.path().to_string_lossy().to_string(),
            is_dir,
            size,
            modified,
            file_type,
        });
    }

    // Sort: directories first, then alphabetically
    entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    });

    Ok(Json(entries))
}

/// Read file content
pub async fn read_file(
    State(state): State<SharedState>,
    Query(query): Query<PathQuery>,
) -> Result<Json<FileContent>, (StatusCode, String)> {
    let requested = query.path.ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "Missing path parameter".to_string(),
        )
    })?;

    let base_path = {
        let s = state.read().await;
        s.cwd.clone()
    };

    let path = resolve_contained_path(&base_path, &requested, false)?;

    let metadata = fs::metadata(&path)
        .map_err(|e| (StatusCode::NOT_FOUND, format!("File not found: {}", e)))?;

    if metadata.is_dir() {
        return Err((StatusCode::BAD_REQUEST, "Path is a directory".to_string()));
    }

    let size = metadata.len();

    // Check if binary
    let is_binary = is_binary_file(&path);

    let content = if is_binary {
        "[Binary file]".to_string()
    } else if size > MAX_WEB_FILE_READ_BYTES {
        "[File too large to display]".to_string()
    } else {
        fs::read_to_string(&path).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to read file: {}", e),
            )
        })?
    };

    let mime_type = get_mime_type(&path);

    Ok(Json(FileContent {
        path: path.to_string_lossy().to_string(),
        content,
        is_binary,
        size,
        mime_type,
    }))
}

/// Write file content
pub async fn write_file(
    State(state): State<SharedState>,
    Json(request): Json<WriteFileRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let base_path = {
        let s = state.read().await;
        s.cwd.clone()
    };

    let path = resolve_contained_path(&base_path, &request.path, true)?;

    fs::write(&path, &request.content).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to write file: {}", e),
        )
    })?;

    Ok((StatusCode::OK, "File saved"))
}

/// Get directory tree
pub async fn get_tree(
    State(state): State<SharedState>,
    Query(query): Query<TreeQuery>,
) -> Result<Json<Vec<FileTreeNode>>, (StatusCode, String)> {
    let base_path = {
        let s = state.read().await;
        s.cwd.clone()
    };

    let path = match &query.path {
        Some(p) => resolve_contained_path(&base_path, p, false)?,
        None => base_path
            .canonicalize()
            .map_err(|e| (StatusCode::NOT_FOUND, format!("Path not found: {}", e)))?,
    };

    let depth = query.depth.unwrap_or(3);

    let nodes = collect_tree(&path, depth, 0)?;

    Ok(Json(nodes))
}

fn collect_tree(
    path: &PathBuf,
    max_depth: usize,
    current_depth: usize,
) -> Result<Vec<FileTreeNode>, (StatusCode, String)> {
    if current_depth >= max_depth {
        return Ok(Vec::new());
    }

    let mut entries = Vec::new();

    let read_dir = fs::read_dir(path).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to read directory: {}", e),
        )
    })?;

    for entry in read_dir.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();

        // Skip hidden files and common ignored directories
        if name.starts_with('.')
            || name == "node_modules"
            || name == "target"
            || name == "__pycache__"
        {
            continue;
        }

        let metadata = entry.metadata().ok();
        let is_dir = metadata.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
        let modified = metadata
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let file_type = if is_dir {
            "directory".to_string()
        } else {
            get_file_type(&name)
        };

        entries.push(FileTreeNode {
            name,
            path: entry.path().to_string_lossy().to_string(),
            is_dir,
            size,
            modified,
            file_type,
        });
    }

    entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    });

    Ok(entries)
}

/// Render markdown to HTML
pub async fn render_markdown(
    State(state): State<SharedState>,
    Query(query): Query<PathQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let requested = query.path.ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "Missing path parameter".to_string(),
        )
    })?;

    let base_path = {
        let s = state.read().await;
        s.cwd.clone()
    };

    let path = resolve_contained_path(&base_path, &requested, false)?;
    let metadata = fs::metadata(&path)
        .map_err(|e| (StatusCode::NOT_FOUND, format!("File not found: {}", e)))?;
    if metadata.is_dir() {
        return Err((StatusCode::BAD_REQUEST, "Path is a directory".to_string()));
    }
    if metadata.len() > MAX_WEB_FILE_READ_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "Markdown file exceeds maximum display size".to_string(),
        ));
    }

    let content = fs::read_to_string(&path)
        .map_err(|e| (StatusCode::NOT_FOUND, format!("File not found: {}", e)))?;

    // Return raw markdown - client will render with marked.js
    Ok(content)
}

fn get_file_type(name: &str) -> String {
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    match ext.as_str() {
        "rs" => "rust",
        "py" => "python",
        "js" => "javascript",
        "ts" => "typescript",
        "tsx" | "jsx" => "react",
        "html" | "htm" => "html",
        "css" | "scss" | "sass" => "css",
        "json" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "md" | "markdown" => "markdown",
        "sh" | "bash" | "zsh" => "shell",
        "go" => "go",
        "c" | "h" => "c",
        "cpp" | "hpp" | "cc" => "cpp",
        "java" => "java",
        "rb" => "ruby",
        "php" => "php",
        "sql" => "sql",
        "txt" => "text",
        "lock" => "lock",
        "gitignore" | "dockerignore" => "ignore",
        _ => "file",
    }
    .to_string()
}

fn get_mime_type(path: &std::path::Path) -> String {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    match ext.as_str() {
        "rs" | "py" | "js" | "ts" | "go" | "c" | "cpp" | "java" | "rb" | "php" => "text/plain",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "json" => "application/json",
        "md" => "text/markdown",
        "txt" => "text/plain",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
    .to_string()
}

fn is_binary_file(path: &std::path::Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    matches!(
        ext.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "ico"
            | "webp"
            | "mp3"
            | "mp4"
            | "wav"
            | "avi"
            | "mkv"
            | "zip"
            | "tar"
            | "gz"
            | "bz2"
            | "xz"
            | "7z"
            | "exe"
            | "dll"
            | "so"
            | "dylib"
            | "pdf"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ttf"
            | "woff"
            | "woff2"
            | "eot"
            | "sqlite"
            | "db"
    )
}

// ----- Config Handling -----

#[derive(Serialize, Deserialize, Debug)]
pub struct LayoutConfig {
    sidebar_width: f64,
    terminal_height: f64,
    preview_width: f64,
    layout_mode: String,
}

#[derive(Serialize, Deserialize, Debug, Default)]
pub struct ThemeConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    bg_primary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bg_secondary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accent_primary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accent_secondary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fg_primary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fg_secondary: Option<String>,
}

async fn get_project_st_dir(state: &SharedState) -> Result<PathBuf, String> {
    let cwd = state.read().await.cwd.clone();
    Ok(cwd.join(".st"))
}

async fn ensure_project_st_dir_exists(state: &SharedState) -> Result<PathBuf, String> {
    let config_dir = get_project_st_dir(state).await?;
    if !config_dir.exists() {
        fs::create_dir_all(&config_dir)
            .map_err(|e| format!("Failed to create project .st directory: {}", e))?;
    }
    Ok(config_dir)
}

async fn get_layout_config_path(state: &SharedState) -> Result<PathBuf, String> {
    get_project_st_dir(state)
        .await
        .map(|dir| dir.join("layout.json"))
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            sidebar_width: 25.0,
            terminal_height: 33.3,
            preview_width: 33.3,
            layout_mode: "default".to_string(),
        }
    }
}

pub async fn get_layout_config(
    State(state): State<SharedState>,
) -> Result<Json<LayoutConfig>, (StatusCode, String)> {
    let path = get_layout_config_path(&state)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if !path.exists() {
        return Ok(Json(LayoutConfig::default()));
    }
    let content = fs::read_to_string(&path).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to read layout config: {}", e),
        )
    })?;
    let config: LayoutConfig = serde_json::from_str(&content).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to parse layout config: {}", e),
        )
    })?;
    Ok(Json(config))
}

pub async fn save_layout_config(
    State(state): State<SharedState>,
    Json(payload): Json<LayoutConfig>,
) -> Result<StatusCode, (StatusCode, String)> {
    ensure_project_st_dir_exists(&state)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let path = get_layout_config_path(&state)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let content = serde_json::to_string_pretty(&payload).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to serialize layout config: {}", e),
        )
    })?;
    fs::write(&path, content).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to write layout config: {}", e),
        )
    })?;
    Ok(StatusCode::OK)
}

// --- Theme Config ---

fn get_user_st_dir() -> Result<PathBuf, String> {
    dirs::home_dir()
        .map(|home| home.join(".st"))
        .ok_or_else(|| "Could not find home directory".to_string())
}

fn ensure_user_st_dir_exists() -> Result<PathBuf, String> {
    let config_dir = get_user_st_dir()?;
    if !config_dir.exists() {
        fs::create_dir_all(&config_dir)
            .map_err(|e| format!("Failed to create user .st directory: {}", e))?;
    }
    Ok(config_dir)
}

fn get_theme_config_path() -> Result<PathBuf, String> {
    get_user_st_dir().map(|dir| dir.join("theme.json"))
}

pub async fn get_theme_config() -> Result<Json<ThemeConfig>, (StatusCode, String)> {
    let path = get_theme_config_path().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if !path.exists() {
        return Ok(Json(ThemeConfig::default()));
    }

    let content = fs::read_to_string(&path).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to read theme config: {}", e),
        )
    })?;

    if content.is_empty() {
        return Ok(Json(ThemeConfig::default()));
    }

    let config: ThemeConfig = serde_json::from_str(&content).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to parse theme config: {}", e),
        )
    })?;

    Ok(Json(config))
}

pub async fn save_theme_config(
    Json(payload): Json<ThemeConfig>,
) -> Result<StatusCode, (StatusCode, String)> {
    ensure_user_st_dir_exists().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let path = get_theme_config_path().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    // Merge with existing config
    let mut current_config = if path.exists() {
        let content = fs::read_to_string(&path).unwrap_or_default();
        if content.is_empty() {
            ThemeConfig::default()
        } else {
            serde_json::from_str(&content).unwrap_or_default()
        }
    } else {
        ThemeConfig::default()
    };

    if let Some(val) = payload.bg_primary {
        current_config.bg_primary = Some(val);
    }
    if let Some(val) = payload.bg_secondary {
        current_config.bg_secondary = Some(val);
    }
    if let Some(val) = payload.accent_primary {
        current_config.accent_primary = Some(val);
    }
    if let Some(val) = payload.accent_secondary {
        current_config.accent_secondary = Some(val);
    }
    if let Some(val) = payload.fg_primary {
        current_config.fg_primary = Some(val);
    }
    if let Some(val) = payload.fg_secondary {
        current_config.fg_secondary = Some(val);
    }

    let content = serde_json::to_string_pretty(&current_config).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to serialize theme config: {}", e),
        )
    })?;

    fs::write(&path, content).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to write theme config: {}", e),
        )
    })?;

    Ok(StatusCode::OK)
}

// ----- Log Handling -----

#[derive(Debug, Deserialize)]
pub struct LogQuery {
    level: Option<String>,
}

/// Get recent logs from the in-memory store
pub async fn get_logs(
    State(state): State<SharedState>,
    Query(query): Query<LogQuery>,
) -> Result<Json<Vec<crate::in_memory_logger::LogEntry>>, StatusCode> {
    let state_guard = state.read().await;
    let entries = state_guard.log_store.entries.lock().unwrap();

    let filtered_logs: Vec<crate::in_memory_logger::LogEntry> =
        if let Some(min_level_str) = query.level {
            let min_level = match min_level_str.to_uppercase().as_str() {
                "ERROR" => Some(tracing::Level::ERROR),
                "WARN" => Some(tracing::Level::WARN),
                "INFO" => Some(tracing::Level::INFO),
                "DEBUG" => Some(tracing::Level::DEBUG),
                "TRACE" => Some(tracing::Level::TRACE),
                _ => None,
            };

            if let Some(min_level) = min_level {
                entries
                    .iter()
                    .filter(|entry| {
                        entry
                            .level
                            .parse::<tracing::Level>()
                            .unwrap_or(tracing::Level::TRACE)
                            <= min_level
                    })
                    .cloned()
                    .collect()
            } else {
                entries.iter().cloned().collect()
            }
        } else {
            entries.iter().cloned().collect()
        };

    Ok(Json(filtered_logs))
}

// ----- Prompt Handling -----

#[derive(Debug, Deserialize)]
pub struct PromptRequest {
    pub question: String,
}

#[derive(Debug, Serialize)]
pub struct PromptResponse {
    pub answer: String,
}

#[derive(Debug, Deserialize)]
pub struct PromptAnswer {
    pub answer: String,
}

#[derive(Debug, Serialize)]
pub struct PromptListResponse {
    pub id: String,
    pub question: String,
}

/// AI requests a prompt to be answered by the user
pub async fn ask_prompt(
    State(state): State<SharedState>,
    Json(request): Json<PromptRequest>,
) -> Result<Json<PromptResponse>, (StatusCode, String)> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let prompt_id = {
        let dashboard = state.read().await;
        let id = dashboard
            .prompt_manager
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .to_string();

        dashboard
            .prompt_manager
            .pending
            .write()
            .await
            .insert(id.clone(), tx);
        dashboard
            .prompt_manager
            .active_prompts
            .write()
            .await
            .insert(id.clone(), request.question.clone());
        dashboard
            .collab_hub
            .read()
            .await
            .announce_prompt(id.clone(), request.question.clone());
        id
    };

    // Wait for the answer
    match rx.await {
        Ok(answer) => {
            // Clean up active prompt
            let dashboard = state.read().await;
            dashboard
                .prompt_manager
                .active_prompts
                .write()
                .await
                .remove(&prompt_id);

            Ok(Json(PromptResponse { answer }))
        }
        Err(_) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Prompt cancelled or server shutting down".to_string(),
        )),
    }
}

/// User provides an answer to a prompt
pub async fn answer_prompt(
    State(state): State<SharedState>,
    Path(prompt_id): Path<String>,
    Json(answer): Json<PromptAnswer>,
) -> Result<StatusCode, (StatusCode, String)> {
    let dashboard = state.read().await;
    let mut pending = dashboard.prompt_manager.pending.write().await;

    if let Some(tx) = pending.remove(&prompt_id) {
        let _ = tx.send(answer.answer);

        // Also cleanup active prompts
        dashboard
            .prompt_manager
            .active_prompts
            .write()
            .await
            .remove(&prompt_id);

        Ok(StatusCode::OK)
    } else {
        Err((StatusCode::NOT_FOUND, "Prompt ID not found".to_string()))
    }
}

/// Get all active prompts (fallback in case UI wants to fetch)
pub async fn get_active_prompts(State(state): State<SharedState>) -> Json<Vec<PromptListResponse>> {
    let dashboard = state.read().await;
    let prompts = dashboard.prompt_manager.active_prompts.read().await;

    let list: Vec<PromptListResponse> = prompts
        .iter()
        .map(|(id, q)| PromptListResponse {
            id: id.clone(),
            question: q.clone(),
        })
        .collect();

    Json(list)
}

// ----- Realtime Service Debug Mode Endpoints -----

pub async fn get_debug_events(
    Query(query): Query<crate::service_debug::ServiceDebugQuery>,
) -> Json<crate::service_debug::ServiceDebugSnapshot> {
    Json(crate::service_debug::get_debug_snapshot(&query))
}

pub async fn clear_debug_events() -> Json<serde_json::Value> {
    crate::service_debug::clear_debug_events();
    Json(serde_json::json!({ "cleared": true }))
}

#[derive(Debug, Deserialize)]
pub struct DebugToggleRequest {
    pub enabled: bool,
}

pub async fn toggle_debug_capture(Json(req): Json<DebugToggleRequest>) -> Json<serde_json::Value> {
    crate::service_debug::set_debug_capture_enabled(req.enabled);
    Json(serde_json::json!({
        "debug_enabled": crate::service_debug::is_debug_capture_enabled()
    }))
}

#[derive(Debug, Deserialize, Default)]
pub struct DebugTestRequest {
    #[serde(default)]
    pub simulate_error: bool,
}

pub async fn inject_debug_test(
    Json(req): Json<DebugTestRequest>,
) -> Json<crate::service_debug::ServiceDebugEvent> {
    let ev = if req.simulate_error {
        crate::service_debug::record_event(
            "mcp-http",
            "tools/call",
            "read",
            500,
            1920000,
            true,
            Some(
                "Simulated issue: Tool 'read' timed out after 1920ms on locked resource"
                    .to_string(),
            ),
            r#"{"name":"read","arguments":{"file_path":"src/locked_module.rs"}}"#,
            r#"{"isError":true,"error":"Resource temporarily unavailable (os error 11)"}"#,
            "dashboard-debug",
        )
    } else {
        crate::service_debug::record_event(
            "mcp-stdio",
            "tools/call",
            "helper",
            200,
            3400,
            false,
            None,
            r#"{"name":"helper","arguments":{"whats_the_situation":"Realtime service debug check from Smart Tree Dashboard"}}"#,
            r#"{"selection_mode":"documents_desktop_downloads_default","mechanic":"Aye + The Cheet","status":"ok"}"#,
            "dashboard-debug",
        )
    };
    Json(ev)
}

#[derive(Debug, Deserialize)]
pub struct DebugStreamCommentRequest {
    #[serde(default)]
    pub author: String,
    pub comment: String,
    #[serde(default)]
    pub related_event_id: Option<u64>,
}

pub async fn post_debug_comment(
    Json(req): Json<DebugStreamCommentRequest>,
) -> Json<crate::service_debug::StreamPartnershipNote> {
    Json(crate::service_debug::add_stream_comment(
        &req.author,
        &req.comment,
        req.related_event_id,
    ))
}

pub async fn serve_flow_page() -> axum::response::Html<&'static str> {
    axum::response::Html(crate::flow_broadcaster::render_flow_page_html())
}

pub async fn get_flow_feed(
    State(state): State<SharedState>,
) -> Json<crate::flow_broadcaster::FlowFeedResponse> {
    let cwd = state.read().await.cwd.clone();
    Json(crate::flow_broadcaster::build_flow_feed(cwd.as_path()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_contained_path_rejects_traversal_and_symlinks() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();

        let inside_file = root.path().join("notes.md");
        fs::write(&inside_file, "# hello").unwrap();

        let secret_file = outside.path().join("secret.txt");
        fs::write(&secret_file, "top-secret").unwrap();

        // Valid relative file inside root
        let ok = resolve_contained_path(root.path(), "notes.md", false).unwrap();
        assert_eq!(ok, inside_file.canonicalize().unwrap());

        // Valid new file write inside root
        let ok_new = resolve_contained_path(root.path(), "sub/new.txt", true).unwrap();
        assert!(ok_new.starts_with(root.path().canonicalize().unwrap()));

        // Reject ../ traversal for reads
        let err = resolve_contained_path(root.path(), "../secret.txt", false).unwrap_err();
        assert!(err.0 == StatusCode::FORBIDDEN || err.0 == StatusCode::NOT_FOUND);

        // Reject absolute path outside root for reads & writes
        let err_abs_read =
            resolve_contained_path(root.path(), secret_file.to_str().unwrap(), false).unwrap_err();
        assert_eq!(err_abs_read.0, StatusCode::FORBIDDEN);
        let err_abs_write =
            resolve_contained_path(root.path(), secret_file.to_str().unwrap(), true).unwrap_err();
        assert_eq!(err_abs_write.0, StatusCode::FORBIDDEN);

        // Reject ../ traversal on nonexistent write target
        let err_write_trav =
            resolve_contained_path(root.path(), "nonexistent/../../escape.txt", true).unwrap_err();
        assert_eq!(err_write_trav.0, StatusCode::FORBIDDEN);

        // Reject symlink inside root pointing outside root
        #[cfg(unix)]
        {
            let link_path = root.path().join("escape_link");
            std::os::unix::fs::symlink(&secret_file, &link_path).unwrap();

            let err_sym_read =
                resolve_contained_path(root.path(), "escape_link", false).unwrap_err();
            assert_eq!(err_sym_read.0, StatusCode::FORBIDDEN);

            let err_sym_write =
                resolve_contained_path(root.path(), "escape_link", true).unwrap_err();
            assert_eq!(err_sym_write.0, StatusCode::FORBIDDEN);

            // Reject dangling symlink pointing outside root
            let dangling_link = root.path().join("dangling_escape");
            std::os::unix::fs::symlink(outside.path().join("new_pwn.txt"), &dangling_link).unwrap();
            let err_dangling =
                resolve_contained_path(root.path(), "dangling_escape", true).unwrap_err();
            assert_eq!(err_dangling.0, StatusCode::FORBIDDEN);
        }
    }
}
