//! Offline chat with the PQTRN Triad and PQTRN-Gem models, straight from `st`.
//!
//! `st` does not run the model itself: it finds the newest checkpoint and the
//! `pqtrn-sleep` binary, optionally writes a short summary of the target directory to a
//! private temp file, and hands the terminal to `pqtrn-sleep chat-v2`. `--triad-list`
//! shows the checkpoints on disk from their headers alone. Nothing here touches the
//! network. All arithmetic is integer.

use anyhow::{bail, Context, Result};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Fixed fallback list under `~/.cache/pqtrn-triad-models/`, newest and best first. It is
/// consulted only when no `gem-*` and no versioned `triad-vNN-<kind>.pqtt` is found.
pub const MODEL_CANDIDATES: [&str; 5] = [
    "triad-v04-phoenix2-qat.pqtt",
    "triad-v04-spqt1.pqtt",
    "triad-v03b-phoenix2-qat.pqtt",
    "triad-v03b-spqt1.pqtt",
    "triad-v02-absmean.pqtt",
];
/// Checkpoint kinds picked up for any version, best first within one version.
pub const MODEL_KINDS: [&str; 4] = ["phoenix2-qat", "phoenix2", "spqt1-qat", "spqt1"];
/// The named PQTRN-Gem 1.7B checkpoints, best first. A versioned `gem-vNN` beats them.
pub const GEM_NAMED: [&str; 4] = [
    "gem-1.7b-phoenix2-qat.pqtt",
    "gem-1.7b-phoenix2.pqtt",
    "gem-1.7b-spqt1-qat.pqtt",
    "gem-1.7b-spqt1.pqtt",
];
const GEM_PREFIX: &str = "gem-v";
const TRIAD_PREFIX: &str = "triad-v";
pub const MODEL_DIR: &str = ".cache/pqtrn-triad-models";
pub const BIN_NAME: &str = "pqtrn-sleep";
pub const BIN_ENV: &str = "PQTRN_SLEEP_BIN";
const BIN_HOME_FALLBACKS: [&str; 2] = [
    ".local/bin/pqtrn-sleep",
    "source/8t-is/.worktree-codex-pqtrn-triad-train/target/release/pqtrn-sleep",
];
/// The offline Wikipedia / world index names `--triad-wiki` looks for under `$HOME` first.
pub const WIKI_FILE_NAME: &str = "enwik8.pqwk";
pub const SIMPLE_WIKI_FILE_NAME: &str = "simplewiki.pqwk";
pub const WIKI_HOME_DIR: &str = ".cache/pqtrn-triad";
pub const WIKI_SYSTEM_PATH: &str = "/data/corpus/enwik8.pqwk";
pub const SIMPLE_WIKI_SYSTEM_PATH: &str = "/data/corpus/simplewiki.pqwk";
pub const MEMORY_M8_REL: &str = ".st/memories.m8";
pub const WAVE_FILE_NAME: &str = "experience.pqwv";
/// Default runtime KV window for ChatML checkpoints (`flags == 2`) via integer RoPE extension.
pub const DEFAULT_CHATML_CTX: usize = 2048;
/// The directory summary never exceeds this many bytes.
pub const CONTEXT_MAX_BYTES: usize = 2048;
/// The line taken from `Cargo.toml` never exceeds this many bytes.
pub const PACKAGE_LINE_MAX_BYTES: usize = 160;
/// `Cargo.toml` is read no further than this.
const MANIFEST_READ_BYTES: u64 = 64 * 1024;

/// Who the model answers as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
#[value(rename_all = "UPPER")]
pub enum TriadSpeaker {
    #[default]
    Assistant,
    Gemini,
    Claude,
    Codex,
    Triad,
}

impl TriadSpeaker {
    pub const fn as_arg(self) -> &'static str {
        match self {
            TriadSpeaker::Assistant => "ASSISTANT",
            TriadSpeaker::Gemini => "GEMINI",
            TriadSpeaker::Claude => "CLAUDE",
            TriadSpeaker::Codex => "CODEX",
            TriadSpeaker::Triad => "TRIAD",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct TriadOptions {
    /// `Some` for a one-shot reply, `None` for an interactive session.
    pub once: Option<String>,
    pub model: Option<PathBuf>,
    pub speaker: TriadSpeaker,
    /// Directory to summarise for the model, when context was asked for.
    pub context_dir: Option<PathBuf>,
    /// Look up chained offline reference indexes (newest `gem-vNN.pqwk` + world wiki).
    pub wiki: bool,
    /// An explicit reference index (.pqwk); turns retrieval on by itself.
    pub wiki_file: Option<PathBuf>,
    /// Attach Smart Tree's MEM|8 wave memories (`~/.st/memories.m8`) for associative recall.
    pub memory: bool,
    /// An explicit `.m8` bank or `.pqwk` memory index; turns memory recall on by itself.
    pub memory_file: Option<PathBuf>,
    /// Optional runtime KV context length override (`1..=4096`).
    pub ctx: Option<usize>,
    /// Attach the PQWV01 temporal-spatial wave memory (`~/.cache/pqtrn-triad/experience.pqwv`).
    pub wave: bool,
    /// Explicit PQWV01 wave memory file; turns wave recall on by itself.
    pub wave_file: Option<PathBuf>,
}

// --- discovery ---------------------------------------------------------------------------

/// Splits `<prefix><digits><letters>-<kind>.pqtt` into (version number, revision letters,
/// rank of the kind in [`MODEL_KINDS`]). Any other name gives `None`.
fn parse_versioned<'a>(name: &'a str, prefix: &str) -> Option<(u64, &'a str, usize)> {
    let rest = name.strip_prefix(prefix)?.strip_suffix(".pqtt")?;
    let (version, kind) = rest.split_once('-')?;
    let digits = version.bytes().take_while(u8::is_ascii_digit).count();
    let (number, revision) = version.split_at(digits);
    if digits == 0 || !revision.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    let rank = MODEL_KINDS.iter().position(|k| *k == kind)?;
    Some((number.parse().ok()?, revision, rank))
}

/// The checkpoint named `<prefix>NN…` with the highest version in `dir`: v05 beats v04,
/// v03b beats v03, and within one version the earlier entry of [`MODEL_KINDS`] wins.
fn newest_versioned(dir: &Path, prefix: &str) -> Option<PathBuf> {
    let mut best: Option<((u64, String), usize, PathBuf)> = None;
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let file_name = entry.file_name();
        let Some((number, revision, rank)) =
            (file_name.to_str()).and_then(|n| parse_versioned(n, prefix))
        else {
            continue;
        };
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let version = (number, revision.to_string());
        let better = match &best {
            None => true,
            Some((v, r, _)) => version > *v || (version == *v && rank < *r),
        };
        if better {
            best = Some((version, rank, path));
        }
    }
    best.map(|(_, _, path)| path)
}

/// The checkpoint a chat loads from `dir` when none is named: the newest `gem-vNN`, then
/// the named Gem 1.7B files, then the newest `triad-vNN`, then [`MODEL_CANDIDATES`].
pub fn default_model(dir: &Path) -> Option<PathBuf> {
    let first_present =
        |names: &[&str]| (names.iter().map(|name| dir.join(name))).find(|path| path.is_file());
    newest_versioned(dir, GEM_PREFIX)
        .or_else(|| first_present(&GEM_NAMED))
        .or_else(|| newest_versioned(dir, TRIAD_PREFIX))
        .or_else(|| first_present(&MODEL_CANDIDATES))
}

/// The checkpoint to load: the override if given, else [`default_model`].
pub fn find_model(home: &Path, override_path: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = override_path {
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
        bail!(
            "Triad model not found: {} (from --triad-model)",
            path.display()
        );
    }
    let dir = home.join(MODEL_DIR);
    if let Some(found) = default_model(&dir) {
        return Ok(found);
    }
    let kinds = MODEL_KINDS.join(",");
    bail!(
        "No Triad or Gem checkpoint found in {}.\n  Looked for, in order: the highest gem-vNN-{{{kinds}}}.pqtt; {}; the highest triad-vNN-{{{kinds}}}.pqtt; {}\n  Train or copy one there, or point at a file with --triad-model <PATH>.",
        dir.display(),
        GEM_NAMED.join(", "),
        MODEL_CANDIDATES.join(", ")
    )
}

/// Splits `<prefix><digits><letters>.pqwk` into (version number, revision letters).
fn parse_versioned_wiki<'a>(name: &'a str, prefix: &str) -> Option<(u64, &'a str)> {
    let version = name.strip_prefix(prefix)?.strip_suffix(".pqwk")?;
    let digits = version.bytes().take_while(u8::is_ascii_digit).count();
    let (number, revision) = version.split_at(digits);
    if digits == 0 || !revision.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    Some((number.parse().ok()?, revision))
}

/// Highest versioned `gem-vNN.pqwk` under `~/.cache/pqtrn-triad/` or
/// `~/.cache/gem-vNN-corpus/`. Within the same version, `~/.cache/pqtrn-triad/` wins.
fn newest_versioned_wiki(home: &Path) -> Option<PathBuf> {
    let mut best: Option<((u64, String), u8, PathBuf)> = None;
    let mut consider = |path: PathBuf, priority: u8| {
        if !path.is_file() {
            return;
        }
        let Some((number, revision)) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| parse_versioned_wiki(n, GEM_PREFIX))
        else {
            return;
        };
        let version = (number, revision.to_string());
        let better = match &best {
            None => true,
            Some((v, p, _)) => version > *v || (version == *v && priority < *p),
        };
        if better {
            best = Some((version, priority, path));
        }
    };
    let triad_dir = home.join(WIKI_HOME_DIR);
    if let Ok(entries) = fs::read_dir(&triad_dir) {
        for entry in entries.flatten() {
            consider(entry.path(), 0);
        }
    }
    let cache_dir = home.join(".cache");
    if let Ok(entries) = fs::read_dir(&cache_dir) {
        for entry in entries.flatten() {
            let dir_name = entry.file_name();
            let Some(name) = dir_name.to_str() else {
                continue;
            };
            let Some(stem) = name.strip_suffix("-corpus") else {
                continue;
            };
            if !stem.starts_with(GEM_PREFIX) {
                continue;
            }
            consider(entry.path().join(format!("{stem}.pqwk")), 1);
        }
    }
    best.map(|(_, _, path)| path)
}

/// Where `--triad-wiki` looks for the index, in order: newest `gem-vNN.pqwk` under
/// `$HOME/.cache/pqtrn-triad` (or `$HOME/.cache/gem-vNN-corpus`), then `enwik8.pqwk`
/// under `$HOME/.cache/pqtrn-triad`, then `/data/corpus/enwik8.pqwk`.
pub fn wiki_candidates(home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(3);
    if let Some(gem_wiki) = newest_versioned_wiki(home) {
        out.push(gem_wiki);
    }
    out.push(home.join(WIKI_HOME_DIR).join(WIKI_FILE_NAME));
    out.push(PathBuf::from(WIKI_SYSTEM_PATH));
    out
}

/// The Wikipedia index to hand to the model, if retrieval was asked for: the override
/// when given (which asks for it by itself), else the first of `candidates` that exists.
/// Asking for retrieval without an index on disk is an error, never a silent "off".
pub fn find_wiki(
    candidates: &[PathBuf],
    override_path: Option<&Path>,
    enabled: bool,
) -> Result<Option<PathBuf>> {
    if let Some(path) = override_path {
        if path.is_file() {
            return Ok(Some(path.to_path_buf()));
        }
        bail!(
            "Wikipedia index not found: {} is not a regular file (from --triad-wiki-file)",
            path.display()
        );
    }
    if !enabled {
        return Ok(None);
    }
    if let Some(found) = candidates.iter().find(|p| p.is_file()) {
        return Ok(Some(found.clone()));
    }
    let looked: Vec<String> = (candidates.iter().map(|p| p.display().to_string())).collect();
    let target = candidates
        .first()
        .map_or_else(|| WIKI_FILE_NAME.to_string(), |p| p.display().to_string());
    bail!(
        "No offline Wikipedia index found for --triad-wiki.\n  Looked for, in order: {}\n  Build one from the Hutter Prize enwik8 file with `{BIN_NAME} build-wiki-index` (see `{BIN_NAME} build-wiki-index --help` for its arguments) and save it as {target},\n  or point at an existing index with --triad-wiki-file <PATH>.",
        looked.join(", ")
    )
}

/// Ordered list of offline reference indexes to chain for `--triad-wiki`:
/// 1. Explicit `--triad-wiki-file <PATH>` alone when specified.
/// 2. Otherwise when `enabled`: newest `gem-vNN.pqwk` (8b-is / Flyxion / g8t.is) followed by
///    a world Wikipedia index (`simplewiki.pqwk` preferred, else `enwik8.pqwk`).
pub fn find_wiki_chain(
    home: &Path,
    override_path: Option<&Path>,
    enabled: bool,
) -> Result<Vec<PathBuf>> {
    if let Some(path) = override_path {
        if path.is_file() {
            return Ok(vec![path.to_path_buf()]);
        }
        bail!(
            "Wikipedia index not found: {} is not a regular file (from --triad-wiki-file)",
            path.display()
        );
    }
    if !enabled {
        return Ok(Vec::new());
    }
    let mut chain = Vec::new();
    if let Some(gem_wiki) = newest_versioned_wiki(home) {
        chain.push(gem_wiki);
    }
    let world_candidates = [
        home.join(WIKI_HOME_DIR).join(SIMPLE_WIKI_FILE_NAME),
        PathBuf::from(SIMPLE_WIKI_SYSTEM_PATH),
        home.join(WIKI_HOME_DIR).join(WIKI_FILE_NAME),
        PathBuf::from(WIKI_SYSTEM_PATH),
    ];
    if let Some(world) = world_candidates.iter().find(|p| p.is_file()) {
        if !chain.iter().any(|existing| existing == world) {
            chain.push(world.clone());
        }
    }
    if !chain.is_empty() {
        return Ok(chain);
    }
    let fallback = wiki_candidates(home);
    find_wiki(&fallback, None, true)?;
    Ok(Vec::new())
}

/// Locate the PQWV01 temporal-spatial wave memory file (`--triad-wave-file` or
/// `~/.cache/pqtrn-triad/experience.pqwv` when `--triad-wave` is set).
pub fn find_wave_memory(
    home: &Path,
    override_path: Option<&Path>,
    enabled: bool,
) -> Result<Option<PathBuf>> {
    if let Some(path) = override_path {
        if path.is_file() {
            return Ok(Some(path.to_path_buf()));
        }
        bail!(
            "Wave memory not found: {} is not a regular file (from --triad-wave-file)",
            path.display()
        );
    }
    if !enabled {
        return Ok(None);
    }
    let default_path = home.join(WIKI_HOME_DIR).join(WAVE_FILE_NAME);
    if default_path.is_file() {
        return Ok(Some(default_path));
    }
    bail!(
        "No PQWV01 wave memory found at {} for --triad-wave.\n  Build one with `pqtrn-sleep build-wave-memory --tsv <FILE> --out {}` or pass --triad-wave-file <PATH>.",
        default_path.display(),
        default_path.display()
    )
}

/// Effective runtime KV window (`--ctx`) for `model`: honors explicit overrides (`1..=4096`),
/// or automatically lifts ChatML (`flags == 2`) checkpoints from `ctx < 2048` up to `2048`
/// via integer RoPE extension when KV cache fits within 1 GiB.
pub fn effective_ctx(model: &Path, requested: Option<usize>) -> Result<Option<usize>> {
    if let Some(n) = requested {
        if !(1..=4096).contains(&n) {
            bail!("--triad-ctx must be between 1 and 4096 tokens (got {n})");
        }
        return Ok(Some(n));
    }
    let Some(hdr) = PqttHeader::from_path(model) else {
        return Ok(None);
    };
    if hdr.flags == 2
        && (hdr.ctx as usize) < DEFAULT_CHATML_CTX
        && hdr
            .kv_bytes(DEFAULT_CHATML_CTX as u32)
            .is_some_and(|n| n <= 1 << 30)
    {
        return Ok(Some(DEFAULT_CHATML_CTX));
    }
    Ok(None)
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// The `pqtrn-sleep` binary: the env override, then `PATH`, then the usual places under
/// `home`. A set-but-wrong env override is an error rather than a silent fallback.
pub fn find_binary(
    env_override: Option<&OsStr>,
    path_var: Option<&OsStr>,
    home: &Path,
) -> Result<PathBuf> {
    if let Some(given) = env_override.filter(|v| !v.is_empty()) {
        let path = PathBuf::from(given);
        if is_executable(&path) {
            return Ok(path);
        }
        bail!(
            "{BIN_ENV} points at {}, which is not an executable file.",
            path.display()
        );
    }
    let on_path = path_var
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(BIN_NAME));
    let fallbacks = BIN_HOME_FALLBACKS.iter().map(|rel| home.join(rel));
    if let Some(found) = on_path.chain(fallbacks).find(|p| is_executable(p)) {
        return Ok(found);
    }
    bail!(
        "Could not find the `{BIN_NAME}` binary.\n  Looked in: ${BIN_ENV}, PATH, {}\n  Build it with `cargo build --release -p pqtrn-sleep` in the pqtrn repo, or set {BIN_ENV}=/path/to/{BIN_NAME}.",
        BIN_HOME_FALLBACKS.map(|rel| format!("~/{rel}")).join(", ")
    )
}

// --- directory context -------------------------------------------------------------------

/// Names that must never be shown to the model, even as a bare file name.
pub fn is_sensitive_name(name: &str) -> bool {
    const PARTS: [&str; 12] = [
        "secret",
        "credential",
        "password",
        "passwd",
        "token",
        "apikey",
        "api_key",
        "private",
        "id_rsa",
        "id_ed25519",
        "id_ecdsa",
        "keystore",
    ];
    const ENDS: [&str; 9] = [
        ".pem", ".key", ".p12", ".pfx", ".kdbx", ".jks", ".gpg", ".asc", ".env",
    ];
    let lower = name.to_lowercase();
    // Every dotfile is skipped: .env, .envrc, .netrc, .npmrc, .ssh, .aws and friends.
    lower.starts_with('.')
        || lower.starts_with("env.")
        || PARTS.iter().any(|p| lower.contains(p))
        || ENDS.iter().any(|e| lower.ends_with(e))
}

fn human_size(bytes: u64) -> String {
    match bytes {
        0..=1023 => format!("{bytes} B"),
        1024..=1_048_575 => format!("{} KB", bytes / 1024),
        _ => format!("{} MB", bytes / 1_048_576),
    }
}

/// The checked-out branch, read from `.git/HEAD` (following a work tree's `gitdir:` file).
fn git_branch(dir: &Path) -> Option<String> {
    let dot_git = dir
        .ancestors()
        .map(|a| a.join(".git"))
        .find(|p| p.exists())?;
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        let pointer = fs::read_to_string(&dot_git).ok()?;
        let target = pointer.trim().strip_prefix("gitdir:")?.trim();
        dot_git.parent()?.join(target)
    };
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let branch = head.trim().strip_prefix("ref: refs/heads/")?;
    let printable = branch.chars().all(|c| !c.is_control()) && branch.len() <= 80;
    (printable && !branch.is_empty()).then(|| branch.to_string())
}

fn printable_name(name: &OsStr) -> Option<String> {
    let name = name.to_str()?;
    (name.len() <= 60 && !name.chars().any(char::is_control)).then(|| name.to_string())
}

/// The value of a single-line TOML string (`"basic"` or `'literal'`), without control
/// characters. Multi-line strings, tables and anything else give `None`.
fn toml_string(value: &str) -> Option<String> {
    let value = value.trim();
    let mut out = String::new();
    if let Some(rest) = value.strip_prefix('"') {
        if rest.starts_with('"') {
            return None; // empty, or the start of a multi-line string
        }
        let mut chars = rest.chars();
        loop {
            match chars.next()? {
                '"' => break,
                '\\' => match chars.next()? {
                    'n' | 't' | 'r' => out.push(' '),
                    c @ ('"' | '\\') => out.push(c),
                    _ => return None,
                },
                c => out.push(c),
            }
        }
    } else {
        let rest = value.strip_prefix('\'')?;
        out.push_str(&rest[..rest.find('\'')?]);
    }
    let clean: String = (out.chars().filter(|c| !c.is_control())).collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    (!clean.is_empty()).then_some(clean)
}

/// One line naming the Cargo package in `manifest` text: its `[package]` `name` and
/// `description`, at most [`PACKAGE_LINE_MAX_BYTES`] bytes. Nothing else is taken.
pub fn package_summary(manifest: &str) -> Option<String> {
    let (mut in_package, mut name, mut description) = (false, None, None);
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "name" if in_package && name.is_none() => name = toml_string(value),
            "description" if in_package && description.is_none() => {
                description = toml_string(value);
            }
            _ => {}
        }
    }
    let mut line = format!("Cargo package: {}", name?);
    if let Some(description) = description {
        line.push_str(" - ");
        line.push_str(&description);
    }
    let mut cut = line.len().min(PACKAGE_LINE_MAX_BYTES);
    while !line.is_char_boundary(cut) {
        cut -= 1;
    }
    line.truncate(cut);
    Some(line)
}

/// The package line for `dir`, when it holds a regular (not linked) `Cargo.toml`.
fn package_line(dir: &Path) -> Option<String> {
    let path = dir.join("Cargo.toml");
    if !fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    (fs::File::open(&path).ok()?.take(MANIFEST_READ_BYTES))
        .read_to_end(&mut bytes)
        .ok()?;
    package_summary(&String::from_utf8_lossy(&bytes))
}

/// A short plain-text summary of `dir` for the model: its name, git branch, Cargo package
/// name and description, and its largest directories and files by name and size. The
/// only project metadata read is the Git branch and Cargo package name and description.
/// Hidden and secret-looking entries and linked project files are left out.
/// The result is at most [`CONTEXT_MAX_BYTES`] bytes.
pub fn build_context(dir: &Path) -> String {
    try_build_context(dir).unwrap_or_else(|_| "Directory unavailable\n".into())
}

fn try_build_context(dir: &Path) -> std::io::Result<String> {
    let dir = dir.canonicalize()?;
    let name = (dir.file_name().and_then(printable_name)).unwrap_or_else(|| "directory".into());
    let mut dirs: Vec<(String, u64)> = Vec::new();
    let mut files: Vec<(String, u64)> = Vec::new();
    for entry in fs::read_dir(&dir)?.flatten() {
        let Some(entry_name) = printable_name(&entry.file_name()) else {
            continue;
        };
        if is_sensitive_name(&entry_name) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if meta.is_dir() {
            let children = fs::read_dir(entry.path()).map_or(0, |r| r.count() as u64);
            dirs.push((entry_name, children));
        } else if meta.is_file() {
            files.push((entry_name, meta.len()));
        }
    }
    // Biggest first, names breaking ties, so the summary is the same on every run.
    dirs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut lines = vec![
        "Smart Tree context (directory outline and project metadata)".to_string(),
        format!("Directory: {name}"),
    ];
    lines.extend(git_branch(&dir).map(|b| format!("Git branch: {b}")));
    lines.extend(package_line(&dir));
    lines.push(format!(
        "Contains: {} directories, {} files",
        dirs.len(),
        files.len()
    ));
    let dir_lines = dirs
        .iter()
        .take(12)
        .map(|(n, c)| format!("  {n}/ ({c} entries)"));
    let file_lines = files
        .iter()
        .take(16)
        .map(|(n, s)| format!("  {n} ({})", human_size(*s)));
    if !dirs.is_empty() {
        lines.push("Top directories:".into());
        lines.extend(dir_lines);
    }
    if !files.is_empty() {
        lines.push("Top files:".into());
        lines.extend(file_lines);
    }

    let mut out = String::new();
    for line in lines {
        if out.len() + line.len() + 1 > CONTEXT_MAX_BYTES {
            break;
        }
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

/// A private temp file that is deleted when this value is dropped.
#[derive(Debug)]
pub struct ContextFile {
    path: PathBuf,
}

impl ContextFile {
    /// Write `text` to a new owner-only file in `dir`. An existing file is never reused.
    pub fn create_in(dir: &Path, text: &str) -> Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let path = dir.join(format!(
            "st-triad-context-{}-{nanos}.txt",
            std::process::id()
        ));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options
            .open(&path)
            .with_context(|| format!("cannot create context file {}", path.display()))?;
        let guard = Self { path };
        file.write_all(text.as_bytes())
            .context("cannot write the context file")?;
        Ok(guard)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ContextFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Where the context file goes: the per-user runtime directory when there is one.
fn private_temp_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

// --- MEM|8 associative memory bridge -----------------------------------------------------

/// Active memory store handed to `pqtrn-sleep --memory`. When built from a `.m8` bank, the
/// temporary owner-only `PQWK01` file is removed automatically on drop.
#[derive(Debug)]
pub struct MemoryDeck {
    path: PathBuf,
    label: String,
    anchors: Option<usize>,
    temp_guard: Option<ContextFile>,
}

impl MemoryDeck {
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn label(&self) -> &str {
        &self.label
    }
    pub fn anchors(&self) -> Option<usize> {
        self.anchors
    }
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn sanitize_pqwk_field(raw: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_bytes));
    let mut prev_space = true;
    for ch in raw.chars() {
        let c = if ch.is_control()
            || matches!(
                ch,
                '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            ) {
            ' '
        } else {
            ch
        };
        if c.is_whitespace() {
            if !prev_space {
                if out.len() + 1 > max_bytes {
                    break;
                }
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        if out.len() + c.len_utf8() > max_bytes {
            break;
        }
        out.push(c);
        prev_space = false;
    }
    let cleaned = out.trim().replace("<|", "< |");
    if cleaned.len() <= max_bytes {
        cleaned
    } else {
        let mut end = max_bytes;
        while end > 0 && !cleaned.is_char_boundary(end) {
            end -= 1;
        }
        cleaned[..end].trim_end().to_string()
    }
}

/// Encode `(title, body)` records into a verified `PQWK01` payload (zero floats, CRC32).
fn encode_pqwk(records: impl IntoIterator<Item = (String, String)>) -> (Vec<u8>, usize) {
    const MAGIC: &[u8; 8] = b"PQWK01\0\0";
    const VERSION: u32 = 1;
    const CAP: usize = 16 << 20;
    let mut bytes = Vec::with_capacity(4096);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&VERSION.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    let mut count = 0u32;
    for (raw_title, raw_body) in records {
        let title = sanitize_pqwk_field(&raw_title, 256);
        let body = sanitize_pqwk_field(&raw_body, 480);
        if title.is_empty() || body.len() < 60 {
            continue;
        }
        if bytes.len() + title.len() + body.len() + 8 > CAP {
            break;
        }
        for s in [&title, &body] {
            bytes.extend_from_slice(&(s.len() as u16).to_le_bytes());
            bytes.extend_from_slice(s.as_bytes());
        }
        count += 1;
    }
    bytes[12..16].copy_from_slice(&count.to_le_bytes());
    bytes.extend_from_slice(&crc32_ieee(&bytes).to_le_bytes());
    (bytes, count as usize)
}

fn write_private_pqwk(dir: &Path, bytes: &[u8]) -> Result<ContextFile> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let path = dir.join(format!("st-triad-mem-{}-{nanos}.pqwk", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(&path)
        .with_context(|| format!("cannot create memory deck {}", path.display()))?;
    let guard = ContextFile { path };
    file.write_all(bytes)
        .context("cannot write temporary memory deck")?;
    Ok(guard)
}

/// Convert Smart Tree's own `.m8` memory bank into an owner-only `PQWK01` memory deck
/// using the owning [`crate::memory_manager::MemoryManager`] reader.
pub fn build_m8_memory_deck_in(bank_path: &Path, temp_dir: &Path) -> Result<Option<MemoryDeck>> {
    // Writers publish complete banks by atomic rename. Recall needs one read-only
    // snapshot, without the writer's zero-length quarantine or lock side effects.
    let bank = crate::memory_manager::MemoryManager::load_m8(bank_path)
        .with_context(|| format!("cannot read MEM|8 bank {}", bank_path.display()))?;
    let records = bank.memories.into_iter().filter_map(|mem| {
        if is_sensitive_name(&mem.origin) {
            return None;
        }
        let kw_joined = mem
            .keywords
            .iter()
            .filter(|k| !is_sensitive_name(k))
            .take(12)
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        let date = mem.timestamp.format("%Y-%m-%d");
        let title = if kw_joined.is_empty() {
            format!("{} ({date})", mem.anchor_type)
        } else {
            format!("{} ({date}) — {kw_joined}", mem.anchor_type)
        };
        let body = if mem.context.len() < 60 {
            format!("[{}] {} — {}", mem.anchor_type, kw_joined, mem.context)
        } else {
            mem.context
        };
        Some((title, body))
    });
    let (bytes, count) = encode_pqwk(records);
    if count == 0 {
        return Ok(None);
    }
    let guard = write_private_pqwk(temp_dir, &bytes)?;
    let path = guard.path().to_path_buf();
    let label = bank_path.file_name().map_or_else(
        || bank_path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    Ok(Some(MemoryDeck {
        path,
        label,
        anchors: Some(count),
        temp_guard: Some(guard),
    }))
}

/// Resolve `--triad-memory` / `--triad-memory-file`: accepts either an existing `.pqwk`
/// archive directly or a Smart Tree `.m8` bank bridged into a private temporary `PQWK01` deck.
pub fn prepare_memory(
    home: &Path,
    override_path: Option<&Path>,
    enabled: bool,
    temp_dir: &Path,
) -> Result<Option<MemoryDeck>> {
    let target = if let Some(path) = override_path {
        if !path.is_file() {
            bail!(
                "Memory store not found: {} is not a regular file (from --triad-memory-file)",
                path.display()
            );
        }
        path.to_path_buf()
    } else if enabled {
        let default_m8 = home.join(MEMORY_M8_REL);
        if !default_m8.is_file() {
            bail!(
                "No MEM|8 bank found at {} for --triad-memory.\n  Anchor memories with `st --memory-anchor` or point at a `.m8` / `.pqwk` file with --triad-memory-file <PATH>.",
                default_m8.display()
            );
        }
        default_m8
    } else {
        return Ok(None);
    };

    if target.extension().and_then(OsStr::to_str) == Some("pqwk") {
        let label = target.file_name().map_or_else(
            || target.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        return Ok(Some(MemoryDeck {
            path: target,
            label,
            anchors: None,
            temp_guard: None,
        }));
    }
    let deck = build_m8_memory_deck_in(&target, temp_dir)?
        .context("No eligible MEM|8 entries. Choose another bank or omit memory recall.")?;
    Ok(Some(deck))
}

// --- launch ------------------------------------------------------------------------------

/// The arguments handed to `pqtrn-sleep`.
pub fn chat_args(
    model: &Path,
    speaker: TriadSpeaker,
    once: Option<&str>,
    context_file: Option<&Path>,
    wiki: Option<&Path>,
) -> Vec<OsString> {
    let wikis: Vec<PathBuf> = wiki.into_iter().map(Path::to_path_buf).collect();
    chat_args_full(model, speaker, once, context_file, &wikis, None, None)
}

/// Full argument builder supporting runtime `--ctx`, chained `--wiki` indexes, and `--memory`.
pub fn chat_args_full(
    model: &Path,
    speaker: TriadSpeaker,
    once: Option<&str>,
    context_file: Option<&Path>,
    wikis: &[PathBuf],
    memory: Option<&Path>,
    ctx: Option<usize>,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "chat-v2".into(),
        "--model".into(),
        model.into(),
        "--speaker".into(),
        speaker.as_arg().into(),
    ];
    if let Some(tokens) = ctx {
        args.extend(["--ctx".into(), tokens.to_string().into()]);
    }
    if let Some(file) = context_file {
        args.extend(["--context-file".into(), file.into()]);
    }
    for index in wikis {
        args.extend(["--wiki".into(), index.into()]);
    }
    if let Some(mem) = memory {
        args.extend(["--memory".into(), mem.into()]);
    }
    if let Some(prompt) = once {
        args.extend(["--once".into(), prompt.into()]);
    }
    args
}

/// Complete argument builder including `--wave-memory`.
#[allow(clippy::too_many_arguments)]
pub fn chat_args_with_wave(
    model: &Path,
    speaker: TriadSpeaker,
    once: Option<&str>,
    context_file: Option<&Path>,
    wikis: &[PathBuf],
    memory: Option<&Path>,
    wave_memory: Option<&Path>,
    ctx: Option<usize>,
) -> Vec<OsString> {
    let mut args = chat_args_full(model, speaker, None, context_file, wikis, memory, ctx);
    if let Some(wave) = wave_memory {
        args.extend(["--wave-memory".into(), wave.into()]);
    }
    if let Some(prompt) = once {
        args.extend(["--once".into(), prompt.into()]);
    }
    args
}

const CYAN: &str = "\x1b[38;2;78;205;196m"; // #4ecdc4
const EMERALD: &str = "\x1b[38;2;46;204;113m"; // #2ecc71
const AMBER: &str = "\x1b[38;2;243;156;18m"; // #f39c12
const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";

/// The session banner. Plain text when `color` is false. The `wiki` line appears only
/// when an index is in use.
pub fn banner(
    model: &Path,
    speaker: TriadSpeaker,
    context_bytes: Option<usize>,
    wiki: Option<&Path>,
    color: bool,
) -> String {
    let wikis: Vec<PathBuf> = wiki.into_iter().map(Path::to_path_buf).collect();
    banner_full(model, speaker, context_bytes, &wikis, None, None, color)
}

/// Full session banner including optional runtime `ctx`, chained `wikis`, and `.m8` memory deck.
pub fn banner_full(
    model: &Path,
    speaker: TriadSpeaker,
    context_bytes: Option<usize>,
    wikis: &[PathBuf],
    memory: Option<&MemoryDeck>,
    ctx: Option<usize>,
    color: bool,
) -> String {
    let paint = |code: &'static str| if color { code } else { "" };
    let (c, e, a, b, r) = (
        paint(CYAN),
        paint(EMERALD),
        paint(AMBER),
        paint(BOLD),
        paint(RESET),
    );
    let model_name = model.file_name().map_or_else(
        || model.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let context = match context_bytes {
        Some(n) => format!("directory summary, {n} bytes"),
        None => "none (add --triad-context to share this directory's outline)".to_string(),
    };
    let family = if model_name.starts_with("gem-") {
        "PQTRN-Gem"
    } else {
        "PQTRN Triad"
    };
    let wiki_line = if wikis.is_empty() {
        None
    } else if wikis.len() == 1 {
        let index = &wikis[0];
        let name: String = index.file_name().map_or_else(
            || index.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let name: String = name.chars().filter(|ch| !ch.is_control()).collect();
        let kind = if name == WIKI_FILE_NAME {
            "offline Hutter wiki"
        } else if name == SIMPLE_WIKI_FILE_NAME {
            "offline Simple Wikipedia"
        } else if parse_versioned_wiki(&name, GEM_PREFIX).is_some() {
            "offline Gem reference index"
        } else {
            "offline wiki index"
        };
        Some(format!("{e}  wiki     {r}{name} ({kind})"))
    } else {
        let names: Vec<String> = wikis
            .iter()
            .map(|index| {
                let n = index.file_name().map_or_else(
                    || index.display().to_string(),
                    |s| s.to_string_lossy().into_owned(),
                );
                n.chars().filter(|ch| !ch.is_control()).collect()
            })
            .collect();
        Some(format!(
            "{e}  wiki     {r}{} (chained offline indexes)",
            names.join(" → ")
        ))
    };
    let memory_line = memory.map(|deck| {
        let clean: String = deck.label().chars().filter(|ch| !ch.is_control()).collect();
        match deck.anchors() {
            Some(n) => format!("{e}  memory   {r}{clean} ({n} MEM|8 anchors, per-turn recall)"),
            None => format!("{e}  memory   {r}{clean} (offline associative memory)"),
        }
    });
    let ctx_line = ctx.map(|tokens| format!("{e}  ctx      {r}{tokens} tokens (integer RoPE)"));
    let mut lines = vec![
        format!("{c}{b}  Smart Tree × {family}{r}{c}  ·  offline chat, zero floats{r}"),
        format!("{e}  model    {r}{model_name}"),
        format!("{e}  speaker  {r}{}", speaker.as_arg()),
        format!("{e}  context  {r}{context}"),
    ];
    lines.extend(ctx_line);
    lines.extend(wiki_line);
    lines.extend(memory_line);
    lines.push(format!(
        "{a}  Runs on this machine only. Ctrl-D or Ctrl-C ends the chat.{r}"
    ));
    lines.push(String::new());
    lines.join("\n")
}

// --- checkpoint listing ------------------------------------------------------------------

/// The fixed-size start of a `PQTT02` checkpoint file.
pub const HEADER_BYTES: usize = 48;
const HEADER_MAGIC: &[u8; 8] = b"PQTT02\0\0";

const WIDE_MAGIC: &[u8; 8] = b"PQTT03\0\0";
const MAX_LAYERS: usize = 80;
const ROPE_MASK: u32 = 4;

/// PQTT03 fields that follow the common 48-byte header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PqttExtension {
    pub kv_heads: u32,
    pub head_dim: u32,
    pub eps_den: u32,
    pub options: u32,
    pub llama_scale: u32,
    pub tokenizer_variant: u32,
    pub tokenizer_word_count: u32,
}

/// Checkpoint metadata available before reading the vocabulary or weights.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PqttHeader {
    pub version: u32,
    pub vocab: u32,
    pub d: u32,
    pub layers: u32,
    pub heads: u32,
    pub ff: u32,
    pub ctx: u32,
    pub planes: u32,
    pub rope_theta: u32,
    pub flags: u32,
    pub extension: Option<PqttExtension>,
}

impl PqttHeader {
    /// Parses the common header, version-specific fields and optional layer mask.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        Self::read(bytes)
    }

    fn from_path(path: &Path) -> Option<Self> {
        Self::read(fs::File::open(path).ok()?)
    }

    fn read(mut reader: impl Read) -> Option<Self> {
        fn words<const N: usize>(reader: &mut impl Read) -> Option<[u32; N]> {
            let mut fields = [[0; 4]; N];
            reader.read_exact(fields.as_flattened_mut()).ok()?;
            Some(fields.map(u32::from_le_bytes))
        }

        let mut magic = [0; 8];
        reader.read_exact(&mut magic).ok()?;
        let [version, vocab, d, layers, heads, ff, ctx, planes, rope_theta, flags] =
            words(&mut reader)?;
        let extension = match (&magic, version) {
            (HEADER_MAGIC, 2) => None,
            (WIDE_MAGIC, 3) => {
                let [kv_heads, head_dim, eps_den, options, llama_scale, tokenizer_variant, tokenizer_word_count] =
                    words(&mut reader)?;
                Some(PqttExtension {
                    kv_heads,
                    head_dim,
                    eps_den,
                    options,
                    llama_scale,
                    tokenizer_variant,
                    tokenizer_word_count,
                })
            }
            _ => return None,
        };
        let header = Self {
            version,
            vocab,
            d,
            layers,
            heads,
            ff,
            ctx,
            planes,
            rope_theta,
            flags,
            extension,
        };
        if let Some(ext) = extension {
            if !header.valid_wide(ext) {
                return None;
            }
            if ext.options & ROPE_MASK != 0 {
                let mut buf = [0; MAX_LAYERS];
                let mask = buf.get_mut(..layers as usize)?;
                reader.read_exact(mask).ok()?;
                if mask.iter().any(|&v| v > 1) {
                    return None;
                }
            }
        }
        Some(header)
    }

    // Match pqtrn-sleep's PQTT03 Shape::validate and Model::decode header checks.
    fn valid_wide(&self, ext: PqttExtension) -> bool {
        (1..=262144).contains(&self.vocab)
            && (1..=8192).contains(&self.d)
            && (1..=MAX_LAYERS as u32).contains(&self.layers)
            && (1..=32768).contains(&self.ff)
            && (1..=4096).contains(&self.ctx)
            && matches!(ext.head_dim, 64 | 128)
            && self.heads.checked_mul(ext.head_dim) == Some(self.d)
            && ext.kv_heads != 0
            && self.heads.is_multiple_of(ext.kv_heads)
            && self.kv_bytes(self.ctx).is_some_and(|n| n <= 1 << 30)
            && matches!(ext.eps_den, 100_000 | 1_000_000)
            && (1..=2).contains(&self.planes)
            && (1..=10_000_000).contains(&self.rope_theta)
            && (1..=2).contains(&self.flags)
            && ext.options & !(1 | 2 | ROPE_MASK) == 0
            && matches!(ext.llama_scale, 0 | 8 | 32)
            && ext.tokenizer_variant <= 2
            && (1..=self.vocab).contains(&ext.tokenizer_word_count)
            && (self.flags != 1 || (ext.tokenizer_word_count >= 256 && ext.tokenizer_variant == 0))
    }

    fn kv_bytes(&self, ctx: u32) -> Option<u64> {
        let width = self.extension.map_or(u64::from(self.d), |ext| {
            u64::from(ext.kv_heads) * u64::from(ext.head_dim)
        });
        width
            .checked_mul(u64::from(self.layers))?
            .checked_mul(u64::from(ctx))?
            .checked_mul(8)
    }

    /// Weight packing and prompt format, such as `Phoenix-2 ChatML`.
    pub fn format(&self) -> String {
        let planes = match self.planes {
            1 => "SPQT-1".to_string(),
            2 => "Phoenix-2".to_string(),
            n => format!("{n} planes"),
        };
        match self.flags {
            0 => planes,
            1 => format!("{planes} Triad"),
            2 if self.extension.is_some_and(|ext| ext.tokenizer_variant == 2) => {
                format!("{planes} Llama tokenizer")
            }
            2 => format!("{planes} ChatML"),
            n => format!("{planes} flags={n}"),
        }
    }

    /// Model size, such as `L24 d2048 v49152 ctx1024`.
    pub fn shape(&self) -> String {
        format!(
            "L{} d{} v{} ctx{}",
            self.layers, self.d, self.vocab, self.ctx
        )
    }
}

/// One `.pqtt` file found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelEntry {
    pub name: String,
    pub bytes: u64,
    /// `None` for an unreadable, incomplete or unsupported header.
    pub header: Option<PqttHeader>,
}

/// Every regular `.pqtt` file in `dir`, by name. Reads only the header and optional mask.
pub fn scan_models(dir: &Path) -> Vec<ModelEntry> {
    let mut entries: Vec<ModelEntry> = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let Some(name) = printable_name(&entry.file_name()) else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !name.ends_with(".pqtt") || !meta.is_file() {
            continue;
        }
        entries.push(ModelEntry {
            name,
            bytes: meta.len(),
            header: PqttHeader::from_path(&path),
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries
}

/// The `--triad-list` table. `default_name` is the file a chat would load; it gets the
/// `*` marker. Plain text when `color` is false.
pub fn render_model_list(
    dir_label: &str,
    entries: &[ModelEntry],
    default_name: Option<&str>,
    color: bool,
) -> String {
    let paint = |code: &'static str| if color { code } else { "" };
    let (c, e, a, b, r) = (
        paint(CYAN),
        paint(EMERALD),
        paint(AMBER),
        paint(BOLD),
        paint(RESET),
    );
    let mut out = format!("{c}{b}  Smart Tree × PQTRN checkpoints{r}{c}  ·  {dir_label}{r}\n");
    if entries.is_empty() {
        out.push_str(&format!(
            "{a}  No .pqtt checkpoints here yet. Train or copy one in, or use --triad-model <PATH>.{r}\n"
        ));
        return out;
    }
    let rows: Vec<[String; 4]> = entries
        .iter()
        .map(|entry| {
            let (format, shape) = match &entry.header {
                Some(header) => (header.format(), header.shape()),
                None => ("(invalid header)".to_string(), String::new()),
            };
            [entry.name.clone(), human_size(entry.bytes), format, shape]
        })
        .collect();
    let titles = ["MODEL", "SIZE", "FORMAT", "SHAPE"];
    let width = |column: usize| {
        (rows.iter().map(|row| row[column].chars().count()))
            .chain([titles[column].len()])
            .max()
            .unwrap_or(0)
    };
    let (w_name, w_size, w_format) = (width(0), width(1), width(2));
    out.push_str(&format!(
        "{c}    {:<w_name$}  {:>w_size$}  {:<w_format$}  {}{r}\n",
        titles[0], titles[1], titles[2], titles[3]
    ));
    for (entry, [name, size, format, shape]) in entries.iter().zip(&rows) {
        let marker = if default_name == Some(entry.name.as_str()) {
            format!("{e}{b}*{r}")
        } else {
            " ".to_string()
        };
        let tint = if entry.header.is_some() { "" } else { a };
        let line = format!(
            "  {marker} {name:<w_name$}  {size:>w_size$}  {tint}{format:<w_format$}  {shape}"
        );
        out.push_str(line.trim_end());
        out.push_str(if entry.header.is_some() { "" } else { r });
        out.push('\n');
    }
    out.push_str(&match default_name {
        Some(_) => format!("{e}  * loaded by default by --triad-chat and --triad-once{r}\n"),
        None => {
            format!("{a}  None of these is a default; pick one with --triad-model <PATH>.{r}\n")
        }
    });
    out
}

/// Print the checkpoints under `~/.cache/pqtrn-triad-models/` to standard output.
pub fn list() -> Result<()> {
    let dir = home_dir()?.join(MODEL_DIR);
    let entries = scan_models(&dir);
    let default = default_model(&dir);
    let default_name = default
        .as_deref()
        .and_then(Path::file_name)
        .and_then(OsStr::to_str);
    let stdout = std::io::stdout();
    let color = stdout.is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let table = render_model_list(&format!("~/{MODEL_DIR}"), &entries, default_name, color);
    // A closed pipe (`st --triad-list | head -1`) is not an error worth reporting.
    let _ = stdout.lock().write_all(table.as_bytes());
    Ok(())
}

fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
        .context("cannot tell where your home directory is (HOME is not set)")
}

/// Run a chat session or a one-shot reply and return the child's exit code. The child
/// inherits this terminal, so replies stream as the model writes them.
pub fn run(options: &TriadOptions) -> Result<i32> {
    let home = home_dir()?;
    let model = find_model(&home, options.model.as_deref())?;
    let wikis = find_wiki_chain(&home, options.wiki_file.as_deref(), options.wiki)?;
    let ctx = effective_ctx(&model, options.ctx)?;
    let temp_dir = private_temp_dir();
    let memory = prepare_memory(
        &home,
        options.memory_file.as_deref(),
        options.memory,
        &temp_dir,
    )?;
    let wave = find_wave_memory(&home, options.wave_file.as_deref(), options.wave)?;
    let binary = find_binary(
        std::env::var_os(BIN_ENV).as_deref(),
        std::env::var_os("PATH").as_deref(),
        &home,
    )?;

    let context = match &options.context_dir {
        Some(dir) => {
            let text = try_build_context(dir).with_context(|| {
                format!("cannot read directory for --triad-context: {}", dir.display())
            })?;
            Some((text.len(), ContextFile::create_in(&temp_dir, &text)?))
        }
        None => None,
    };
    let context_path = context.as_ref().map(|(_, file)| file.path());
    let memory_path = memory.as_ref().map(MemoryDeck::path);

    if options.once.is_none() {
        let stderr = std::io::stderr();
        let color = stderr.is_terminal() && std::env::var_os("NO_COLOR").is_none();
        let bytes = context.as_ref().map(|(n, _)| *n);
        let mut rendered = banner_full(
            &model,
            options.speaker,
            bytes,
            &wikis,
            memory.as_ref(),
            ctx,
            color,
        );
        if let Some(wp) = &wave {
            let name = wp.file_name().map_or_else(
                || wp.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            let clean: String = name.chars().filter(|ch| !ch.is_control()).collect();
            let (e, r) = if color { (EMERALD, RESET) } else { ("", "") };
            let line = format!("{e}  wave     {r}{clean} (PQWV01 temporal-spatial wave memory)\n");
            if let Some(pos) = rendered.rfind("  Runs on this machine only.") {
                let line_start = rendered[..pos].rfind('\n').map_or(0, |i| i + 1);
                rendered.insert_str(line_start, &line);
            } else {
                rendered.push_str(&line);
            }
        }
        eprintln!("{rendered}");
    }

    // Ctrl-C goes to the child as well as to us. Holding these handlers keeps `st`
    // alive through it, so temp files are removed when the child has finished.
    #[cfg(unix)]
    let _signals = tokio::runtime::Handle::try_current().ok().map(|_| {
        use tokio::signal::unix::{signal, SignalKind};
        [
            SignalKind::interrupt(),
            SignalKind::terminate(),
            SignalKind::hangup(),
        ]
        .map(|k| signal(k).ok())
    });

    let status = Command::new(&binary)
        .args(chat_args_with_wave(
            &model,
            options.speaker,
            options.once.as_deref(),
            context_path,
            &wikis,
            memory_path,
            wave.as_deref(),
            ctx,
        ))
        .status()
        .with_context(|| format!("could not start {}", binary.display()))?;
    drop(context);
    drop(memory);
    Ok(status.code().unwrap_or(130))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use clap::Parser;

    fn touch(path: &Path, executable: bool) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if executable { 0o755 } else { 0o644 };
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }
        let _ = executable;
    }

    #[test]
    fn the_newest_checkpoint_present_wins() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(MODEL_DIR);
        assert!(find_model(home.path(), None).is_err());
        // Add checkpoints oldest first: each newer one must take over.
        for name in MODEL_CANDIDATES.iter().rev() {
            touch(&dir.join(name), false);
            assert_eq!(find_model(home.path(), None).unwrap(), dir.join(name));
        }
        // An unknown kind is never picked, whatever its version.
        touch(&dir.join("triad-v99-unknown.pqtt"), false);
        assert_eq!(
            find_model(home.path(), None).unwrap(),
            dir.join(MODEL_CANDIDATES[0])
        );
    }

    #[test]
    fn future_versions_are_discovered_without_a_code_change() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(MODEL_DIR);
        // Each step adds a file that must take over from everything before it.
        for name in [
            "triad-v02-absmean.pqtt",
            "triad-v04-spqt1.pqtt",
            "triad-v04-phoenix2-qat.pqtt",
            "triad-v05-spqt1.pqtt",
            "triad-v05-phoenix2-qat.pqtt",
            "triad-v05b-spqt1.pqtt",
            "triad-v9-spqt1.pqtt",
            "triad-v10-spqt1.pqtt",
            "triad-v10-phoenix2-qat.pqtt",
            "triad-v123-spqt1.pqtt",
        ] {
            touch(&dir.join(name), false);
            assert_eq!(find_model(home.path(), None).unwrap(), dir.join(name));
        }
        // None of these may displace the winner.
        for name in [
            "triad-v999-showdown.json",
            "triad-v999-absmean-phoenix2.pqtt",
            "triad-v999-phoenix2-qat.pqtt.tmp",
            "triad-vX-spqt1.pqtt",
            "triad-v999B-spqt1.pqtt",
            "baby-v999-spqt1.pqtt",
        ] {
            touch(&dir.join(name), false);
        }
        fs::create_dir_all(dir.join("triad-v998-phoenix2-qat.pqtt")).unwrap();
        assert_eq!(
            find_model(home.path(), None).unwrap(),
            dir.join("triad-v123-spqt1.pqtt")
        );
    }

    #[test]
    fn versioned_names_parse_into_number_revision_and_kind() {
        let triad = |name| parse_versioned(name, TRIAD_PREFIX);
        assert_eq!(triad("triad-v05-phoenix2-qat.pqtt"), Some((5, "", 0)));
        assert_eq!(triad("triad-v05-phoenix2.pqtt"), Some((5, "", 1)));
        assert_eq!(triad("triad-v05-spqt1-qat.pqtt"), Some((5, "", 2)));
        assert_eq!(triad("triad-v03b-spqt1.pqtt"), Some((3, "b", 3)));
        assert_eq!(triad("triad-v02-absmean.pqtt"), None);
        assert_eq!(triad("triad-v-spqt1.pqtt"), None);
        assert_eq!(triad("triad-v05-spqt1.json"), None);
        assert_eq!(triad("gem-v05-spqt1.pqtt"), None);
        let gem = |name| parse_versioned(name, GEM_PREFIX);
        assert_eq!(gem("gem-v2b-phoenix2.pqtt"), Some((2, "b", 1)));
        assert_eq!(gem("gem-1.7b-phoenix2.pqtt"), None);
        assert_eq!(gem("triad-v05-spqt1.pqtt"), None);
    }

    #[test]
    fn kinds_rank_within_one_version() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(MODEL_DIR);
        for kind in MODEL_KINDS.iter().rev() {
            let name = format!("triad-v06-{kind}.pqtt");
            touch(&dir.join(&name), false);
            assert_eq!(find_model(home.path(), None).unwrap(), dir.join(&name));
        }
    }

    #[test]
    fn gem_checkpoints_come_before_every_triad_one() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(MODEL_DIR);
        // Each step adds a file that must take over from everything before it.
        for name in [
            "triad-v06-phoenix2-qat.pqtt",
            "triad-v99-phoenix2-qat.pqtt",
            "gem-1.7b-spqt1.pqtt",
            "gem-1.7b-spqt1-qat.pqtt",
            "gem-1.7b-phoenix2.pqtt",
            "gem-1.7b-phoenix2-qat.pqtt",
            "gem-v01-spqt1.pqtt",
            "gem-v01-phoenix2-qat.pqtt",
            "gem-v02-spqt1.pqtt",
            "gem-v02b-spqt1.pqtt",
            "gem-v10-spqt1-qat.pqtt",
        ] {
            touch(&dir.join(name), false);
            assert_eq!(find_model(home.path(), None).unwrap(), dir.join(name));
        }
        // None of these may displace the winner.
        for name in [
            "gem-v99-phoenix2-qat.pqtt.tmp",
            "gem-v99-phoenix2-qat.json",
            "gem-v99-unknown.pqtt",
            "gem-9.9b-phoenix2-qat.pqtt",
            "triad-v999-phoenix2-qat.pqtt",
        ] {
            touch(&dir.join(name), false);
        }
        fs::create_dir_all(dir.join("gem-v98-phoenix2-qat.pqtt")).unwrap();
        assert_eq!(
            find_model(home.path(), None).unwrap(),
            dir.join("gem-v10-spqt1-qat.pqtt")
        );
    }

    #[test]
    fn a_named_gem_directory_or_temp_file_is_not_a_model() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(MODEL_DIR);
        touch(&dir.join("triad-v06-phoenix2-qat.pqtt"), false);
        fs::create_dir_all(dir.join(GEM_NAMED[0])).unwrap();
        touch(&dir.join(format!("{}.tmp", GEM_NAMED[1])), false);
        assert_eq!(
            find_model(home.path(), None).unwrap(),
            dir.join("triad-v06-phoenix2-qat.pqtt")
        );
    }

    /// A header with the given fields, followed by `extra` bytes of weights.
    fn header_bytes(fields: [u32; 10], extra: usize) -> Vec<u8> {
        let mut bytes = HEADER_MAGIC.to_vec();
        for field in fields {
            bytes.extend(field.to_le_bytes());
        }
        bytes.extend(vec![0xAB; extra]);
        bytes
    }

    const TRIAD_FIELDS: [u32; 10] = [2, 16384, 768, 12, 12, 2048, 512, 2, 10000, 1];
    const GEM_FIELDS: [u32; 10] = [2, 49152, 2048, 24, 32, 8192, 1024, 2, 10000, 2];

    #[test]
    fn a_pqtt02_header_is_read_little_endian_from_48_bytes() {
        let triad = PqttHeader::parse(&header_bytes(TRIAD_FIELDS, 0)).unwrap();
        assert_eq!(
            triad,
            PqttHeader {
                version: 2,
                extension: None,
                vocab: 16384,
                d: 768,
                layers: 12,
                heads: 12,
                ff: 2048,
                ctx: 512,
                planes: 2,
                rope_theta: 10000,
                flags: 1,
            }
        );
        assert_eq!(triad.format(), "Phoenix-2 Triad");
        assert_eq!(triad.shape(), "L12 d768 v16384 ctx512");

        // Bytes after the header are ignored.
        let gem = PqttHeader::parse(&header_bytes(GEM_FIELDS, 500)).unwrap();
        assert_eq!(gem.format(), "Phoenix-2 ChatML");
        assert_eq!(gem.shape(), "L24 d2048 v49152 ctx1024");

        let mut spqt = TRIAD_FIELDS;
        (spqt[7], spqt[9]) = (1, 0);
        assert_eq!(
            PqttHeader::parse(&header_bytes(spqt, 0)).unwrap().format(),
            "SPQT-1"
        );
        (spqt[7], spqt[9]) = (7, 9);
        assert_eq!(
            PqttHeader::parse(&header_bytes(spqt, 0)).unwrap().format(),
            "7 planes flags=9"
        );
        // The largest values do not overflow anything.
        let mut fields = [u32::MAX; 10];
        fields[0] = 2;
        let max = PqttHeader::parse(&header_bytes(fields, 0)).unwrap();
        assert!(max.shape().contains("ctx4294967295"));
    }

    #[test]
    fn a_short_or_foreign_header_is_rejected() {
        let good = header_bytes(TRIAD_FIELDS, 0);
        assert_eq!(good.len(), HEADER_BYTES);
        for cut in [0, 1, 7, 8, 47] {
            assert_eq!(PqttHeader::parse(&good[..cut]), None, "{cut} bytes");
        }
        for magic in [
            &b"PQTT01\0\0"[..],
            b"PQTT02\0\x01",
            b"pqtt02\0\0",
            b"GGUF\0\0\0\0",
        ] {
            let mut bad = good.clone();
            bad[..8].copy_from_slice(magic);
            assert_eq!(PqttHeader::parse(&bad), None, "{magic:?}");
        }
    }

    // Grouped attention, padded embedding vocabulary, optional QKV bias and untied head.
    const WIDE_FIELDS: [u32; 17] = [
        3, 131072, 4096, 32, 32, 12288, 1024, 2, 500000, 2, 8, 128, 1000000, 3, 32, 1, 130000,
    ];

    fn wide_bytes(fields: [u32; 17]) -> Vec<u8> {
        let mut bytes = WIDE_MAGIC.to_vec();
        bytes.extend(fields.into_iter().flat_map(u32::to_le_bytes));
        bytes
    }

    #[test]
    fn pqtt03_extension_and_mask_end_at_the_vocabulary() {
        for masked in [false, true] {
            let mut fields = WIDE_FIELDS;
            if masked {
                fields[13] |= ROPE_MASK;
            }
            let mut bytes = wide_bytes(fields);
            if masked {
                bytes.extend((0..fields[3]).map(|i| (i % 2) as u8));
            }
            for cut in 0..bytes.len() {
                assert_eq!(PqttHeader::parse(&bytes[..cut]), None, "length {cut}");
            }
            bytes.extend(b"vocabulary");
            let mut reader = bytes.as_slice();
            let hdr = PqttHeader::read(&mut reader).unwrap();
            assert_eq!(reader, b"vocabulary");
            assert_eq!(hdr.version, 3);
            assert_eq!(
                hdr.extension,
                Some(PqttExtension {
                    kv_heads: 8,
                    head_dim: 128,
                    eps_den: 1_000_000,
                    options: fields[13],
                    llama_scale: 32,
                    tokenizer_variant: 1,
                    tokenizer_word_count: 130000,
                })
            );
            if masked {
                bytes[76 + fields[3] as usize - 1] = 2;
                assert_eq!(PqttHeader::parse(&bytes), None);
            }
        }
    }

    #[test]
    fn magic_and_version_must_agree_and_wide_fields_must_be_consistent() {
        let mut v2 = header_bytes(TRIAD_FIELDS, 100);
        v2[8..12].copy_from_slice(&3u32.to_le_bytes());
        assert_eq!(PqttHeader::parse(&v2), None);
        for (index, invalid) in [
            (0, 2),
            (1, 262145),
            (2, 4095),
            (3, 81),
            (4, u32::MAX),
            (5, 0),
            (6, 4097),
            (7, 3),
            (8, 0),
            (9, 0),
            (10, 0),
            (10, 3),
            (11, 32),
            (12, 10),
            (13, 8),
            (14, 16),
            (15, 3),
            (16, 0),
            (16, 131073),
            (9, 1), // Tagged prompts require the Smol tokenizer.
        ] {
            let mut fields = WIDE_FIELDS;
            fields[index] = invalid;
            assert_eq!(
                PqttHeader::parse(&wide_bytes(fields)),
                None,
                "field {index} = {invalid}"
            );
        }
        let mut fields = WIDE_FIELDS;
        fields[10] = fields[4];
        fields[6] = 1025; // One position over the 1 GiB KV budget.
        assert_eq!(PqttHeader::parse(&wide_bytes(fields)), None);
        fields = WIDE_FIELDS;
        fields[9] = 1;
        fields[15] = 0;
        fields[16] = 255;
        assert_eq!(PqttHeader::parse(&wide_bytes(fields)), None);
        fields[16] = 256;
        assert!(PqttHeader::parse(&wide_bytes(fields)).is_some());
    }

    #[test]
    fn listing_and_context_selection_read_the_full_grouped_header() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("grouped.pqtt");
        let mut fields = WIDE_FIELDS;
        fields[13] |= ROPE_MASK;
        let checkpoint = |fields: [u32; 17]| {
            let mut bytes = wide_bytes(fields);
            bytes.extend(vec![1; fields[3] as usize]);
            bytes
        };
        fs::write(&path, checkpoint(fields)).unwrap();
        let entries = scan_models(root.path());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].header.unwrap().format(), "Phoenix-2 ChatML");
        assert_eq!(
            effective_ctx(&path, None).unwrap(),
            Some(DEFAULT_CHATML_CTX)
        );

        fields[10] = fields[4]; // Full attention fits at 1024 but not at 2048.
        fs::write(&path, checkpoint(fields)).unwrap();
        assert!(scan_models(root.path())[0].header.is_some());
        assert_eq!(effective_ctx(&path, None).unwrap(), None);

        fs::write(&path, wide_bytes(fields)).unwrap(); // Missing the promised mask.
        assert!(scan_models(root.path())[0].header.is_none());
        assert_eq!(effective_ctx(&path, None).unwrap(), None);
    }

    fn sample_models(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("gem-1.7b-phoenix2-qat.pqtt"),
            header_bytes(GEM_FIELDS, 3 * 1_048_576),
        )
        .unwrap();
        fs::write(
            dir.join("triad-v06-phoenix2-qat.pqtt"),
            header_bytes(TRIAD_FIELDS, 2048),
        )
        .unwrap();
        fs::write(dir.join("triad-v01-truncated.pqtt"), &HEADER_MAGIC[..]).unwrap();
        fs::write(dir.join("triad-v01-garbage.pqtt"), vec![0x5A; 4096]).unwrap();
        fs::write(dir.join("triad-v01-empty.pqtt"), b"").unwrap();
        // Not checkpoints: these must not be listed.
        fs::write(dir.join("train_receipt.json"), b"{}").unwrap();
        fs::write(
            dir.join("gem-v9-spqt1.pqtt.tmp"),
            header_bytes(GEM_FIELDS, 0),
        )
        .unwrap();
        fs::create_dir_all(dir.join("folder.pqtt")).unwrap();
    }

    #[test]
    fn the_scan_lists_pqtt_files_and_survives_damaged_ones() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(MODEL_DIR);
        assert!(scan_models(&dir).is_empty(), "a missing directory is empty");
        sample_models(&dir);
        let found = scan_models(&dir);
        let names: Vec<&str> = found.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "gem-1.7b-phoenix2-qat.pqtt",
                "triad-v01-empty.pqtt",
                "triad-v01-garbage.pqtt",
                "triad-v01-truncated.pqtt",
                "triad-v06-phoenix2-qat.pqtt",
            ]
        );
        assert_eq!(found[0].bytes, 48 + 3 * 1_048_576);
        assert_eq!(found[0].header.unwrap().layers, 24);
        assert!(found[1..4].iter().all(|m| m.header.is_none()));
        assert_eq!(found[4].header.unwrap().flags, 1);
    }

    #[test]
    fn the_model_list_is_an_aligned_plain_table_without_colour() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(MODEL_DIR);
        sample_models(&dir);
        let default = default_model(&dir).unwrap();
        let default_name = default.file_name().unwrap().to_str().unwrap();
        assert_eq!(default_name, "gem-1.7b-phoenix2-qat.pqtt");
        let text = render_model_list("~/models", &scan_models(&dir), Some(default_name), false);
        assert!(!text.contains('\x1b'), "{text}");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines,
            [
                "  Smart Tree × PQTRN checkpoints  ·  ~/models",
                "    MODEL                        SIZE  FORMAT            SHAPE",
                "  * gem-1.7b-phoenix2-qat.pqtt   3 MB  Phoenix-2 ChatML  L24 d2048 v49152 ctx1024",
                "    triad-v01-empty.pqtt          0 B  (invalid header)",
                "    triad-v01-garbage.pqtt       4 KB  (invalid header)",
                "    triad-v01-truncated.pqtt      8 B  (invalid header)",
                "    triad-v06-phoenix2-qat.pqtt  2 KB  Phoenix-2 Triad   L12 d768 v16384 ctx512",
                "  * loaded by default by --triad-chat and --triad-once",
            ]
        );
    }

    #[test]
    fn the_model_list_in_colour_marks_the_default_in_emerald_and_is_never_purple() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(MODEL_DIR);
        sample_models(&dir);
        let entries = scan_models(&dir);
        let coloured =
            render_model_list("~/m", &entries, Some("triad-v06-phoenix2-qat.pqtt"), true);
        assert!(coloured.contains(&format!("{EMERALD}{BOLD}*{RESET} triad-v06")));
        assert_eq!(coloured.matches("*\x1b").count(), 1, "one marker only");
        assert!(coloured.contains(&format!("{AMBER}(invalid header)")));
        // Every colour sequence is one of the three Constellation colours, bold or reset.
        for piece in coloured.split('\x1b').skip(1) {
            let code = &piece[..=piece.find('m').unwrap()];
            assert!(
                [CYAN, EMERALD, AMBER, BOLD, RESET].contains(&format!("\x1b{code}").as_str()),
                "unexpected colour {code:?}"
            );
        }
        // Without the colour codes it is the plain table.
        let mut stripped = coloured.clone();
        for code in [CYAN, EMERALD, AMBER, BOLD, RESET] {
            stripped = stripped.replace(code, "");
        }
        assert_eq!(
            stripped,
            render_model_list("~/m", &entries, Some("triad-v06-phoenix2-qat.pqtt"), false)
        );
    }

    #[test]
    fn an_empty_or_default_less_list_says_what_to_do() {
        let none = render_model_list("~/m", &[], None, false);
        assert!(none.contains("No .pqtt checkpoints") && none.contains("--triad-model"));
        let odd = [ModelEntry {
            name: "odd.pqtt".into(),
            bytes: 748 * 1_048_576,
            header: PqttHeader::parse(&header_bytes(GEM_FIELDS, 0)),
        }];
        let text = render_model_list("~/m", &odd, None, false);
        assert!(
            text.contains("    odd.pqtt  748 MB  Phoenix-2 ChatML"),
            "{text}"
        );
        assert!(!text.contains('*') && text.contains("None of these is a default"));
    }

    #[test]
    fn the_package_line_is_the_cargo_name_and_description_only() {
        let manifest = r#"
[workspace]
members = ["a"]
name = "not-the-package"

[package]
name = "smart-tree" # the crate
version = "24.4.3"
description = "A fast, \"AI-friendly\" tree\tviewer"
authors = ["Someone Private <someone@example.org>"]
repository = "https://example.org/private"

[dependencies]
name = "also-not-it"
description = "nor this"
"#;
        assert_eq!(
            package_summary(manifest).unwrap(),
            "Cargo package: smart-tree - A fast, \"AI-friendly\" tree viewer"
        );
        assert_eq!(
            package_summary("[package]\nname = 'lit'\ndescription = 'it''s'").unwrap(),
            "Cargo package: lit - it"
        );
        assert_eq!(
            package_summary("[package]\nname = \"solo\"\ndescription.workspace = true").unwrap(),
            "Cargo package: solo"
        );
        // Multi-line descriptions are skipped rather than half-read.
        assert_eq!(
            package_summary("[package]\nname=\"m\"\ndescription = \"\"\"\nlong\n\"\"\"").unwrap(),
            "Cargo package: m"
        );
        for nothing in [
            "",
            "[workspace]\nmembers = []",
            "[package]\nversion = \"1\"",
            "[package]\nname = 7",
        ] {
            assert_eq!(package_summary(nothing), None, "{nothing:?}");
        }
    }

    #[test]
    fn the_package_line_is_bounded_and_free_of_control_characters() {
        let long = format!(
            "[package]\nname = \"p\"\ndescription = \"{}\\u0007\"",
            "héllo wörld ".repeat(60)
        );
        // An escape we do not decode drops the description, never lets it through raw.
        assert_eq!(package_summary(&long).unwrap(), "Cargo package: p");
        let long = format!(
            "[package]\nname = \"p\"\ndescription = \"a\u{1b}[35mb {}\"",
            "héllo wörld ".repeat(60)
        );
        let line = package_summary(&long).unwrap();
        assert!(
            line.len() <= PACKAGE_LINE_MAX_BYTES && line.len() > 150,
            "{}",
            line.len()
        );
        assert!(!line.chars().any(char::is_control), "{line:?}");
        assert!(line.starts_with("Cargo package: p - a[35mb héllo"));
    }

    #[cfg(unix)]
    #[test]
    fn the_context_takes_the_package_line_from_a_real_cargo_toml_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        fs::create_dir_all(&root).unwrap();
        let manifest = "[package]\nname = \"proj\"\ndescription = \"Counts trees\"\n\n[dependencies]\nsecret-sauce = \"1\"\n";
        fs::write(root.join("Cargo.toml"), manifest).unwrap();
        fs::write(root.join("README.md"), "README-CANARY").unwrap();
        let text = build_context(&root);
        assert!(
            text.contains("\nCargo package: proj - Counts trees\n"),
            "{text}"
        );
        assert!(
            !text.contains("sauce") && !text.contains("CANARY"),
            "{text}"
        );

        // A linked manifest is not followed.
        let linked = dir.path().join("linked");
        fs::create_dir_all(&linked).unwrap();
        std::os::unix::fs::symlink(root.join("Cargo.toml"), linked.join("Cargo.toml")).unwrap();
        assert!(!build_context(&linked).contains("Cargo package"));
    }

    #[test]
    fn a_model_override_is_used_or_reported_never_replaced() {
        let home = tempfile::tempdir().unwrap();
        touch(
            &home.path().join(MODEL_DIR).join(MODEL_CANDIDATES[0]),
            false,
        );
        let mine = home.path().join("mine.pqtt");
        let err = find_model(home.path(), Some(&mine))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("mine.pqtt") && err.contains("--triad-model"),
            "{err}"
        );
        touch(&mine, false);
        assert_eq!(find_model(home.path(), Some(&mine)).unwrap(), mine);
    }

    #[test]
    fn a_missing_model_names_every_place_it_looked() {
        let home = tempfile::tempdir().unwrap();
        let err = find_model(home.path(), None).unwrap_err().to_string();
        for name in MODEL_CANDIDATES {
            assert!(err.contains(name), "{err}");
        }
        assert!(err.contains("--triad-model"));
    }

    #[cfg(unix)]
    #[test]
    fn the_binary_is_resolved_env_then_path_then_home() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let (bin_a, bin_b) = (root.path().join("a"), root.path().join("b"));
        fs::create_dir_all(&bin_a).unwrap();
        fs::create_dir_all(&bin_b).unwrap();
        let path_var = std::env::join_paths([&bin_a, &bin_b]).unwrap();
        let find = |env: Option<&Path>| {
            find_binary(env.map(Path::as_os_str), Some(path_var.as_os_str()), &home)
        };

        let err = find(None).unwrap_err().to_string();
        assert!(err.contains(BIN_ENV) && err.contains("PATH"), "{err}");

        let codex = home.join(BIN_HOME_FALLBACKS[1]);
        touch(&codex, true);
        assert_eq!(find(None).unwrap(), codex);
        let local = home.join(BIN_HOME_FALLBACKS[0]);
        touch(&local, true);
        assert_eq!(find(None).unwrap(), local);

        // A file on PATH that is not executable is passed over.
        touch(&bin_a.join(BIN_NAME), false);
        assert_eq!(find(None).unwrap(), local);
        touch(&bin_b.join(BIN_NAME), true);
        assert_eq!(find(None).unwrap(), bin_b.join(BIN_NAME));
        touch(&bin_a.join(BIN_NAME), true);
        assert_eq!(find(None).unwrap(), bin_a.join(BIN_NAME));

        let chosen = root.path().join("chosen-sleep");
        touch(&chosen, true);
        assert_eq!(find(Some(&chosen)).unwrap(), chosen);
        // A wrong override is an error, not a quiet fall back to PATH.
        let err = find(Some(&root.path().join("nope")))
            .unwrap_err()
            .to_string();
        assert!(err.contains(BIN_ENV), "{err}");
        // An empty override counts as unset.
        let empty = find_binary(Some(OsStr::new("")), Some(path_var.as_os_str()), &home);
        assert_eq!(empty.unwrap(), bin_a.join(BIN_NAME));
    }

    #[test]
    fn the_context_leaves_out_env_files_and_secrets_and_never_reads_contents() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("my-project");
        for hidden in [
            ".env",
            ".env.local",
            ".envrc",
            ".netrc",
            "env.production",
            "prod.env",
            "secrets.toml",
            "aws_credentials.json",
            "server.pem",
            "deploy.key",
            "id_rsa",
            "api_token.txt",
            "passwords.kdbx",
            ".ssh/config",
            "private/notes.md",
        ] {
            fs::create_dir_all(root.join(hidden).parent().unwrap()).unwrap();
            fs::write(root.join(hidden), "CONTENT-CANARY hunter2").unwrap();
        }
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/main.rs"), "CONTENT-CANARY fn main() {}").unwrap();
        fs::write(root.join("README.md"), "CONTENT-CANARY ".repeat(200)).unwrap();
        fs::write(root.join("Cargo.toml"), "CONTENT-CANARY").unwrap();

        let text = build_context(&root);
        assert!(text.contains("Directory: my-project"));
        assert!(text.contains("  src/ (1 entries)"));
        assert!(text.contains("  README.md (2 KB)"));
        assert!(text.contains("  Cargo.toml (14 B)"));
        assert!(text.contains("Contains: 1 directories, 2 files"));
        let lower = text.to_lowercase();
        for gone in [
            "env",
            "netrc",
            "secret",
            "credential",
            "pem",
            "deploy",
            "id_rsa",
            "token",
            "kdbx",
            "ssh",
            "private",
            "canary",
            "hunter2",
        ] {
            assert!(!lower.contains(gone), "{gone} is in the context:\n{text}");
        }
        // The parent path (and with it the user name) is not included either.
        assert!(!text.contains(&dir.path().display().to_string()));
    }

    #[test]
    fn the_context_is_bounded_and_whole_lines_even_for_a_huge_directory() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..300 {
            let name = format!("a-rather-long-file-name-to-fill-the-budget-quickly-{i:03}.txt");
            fs::write(dir.path().join(name), vec![b'x'; i]).unwrap();
            fs::create_dir(
                dir.path()
                    .join(format!("directory-with-a-long-name-number-{i:03}")),
            )
            .unwrap();
        }
        let text = build_context(dir.path());
        assert!(text.len() <= CONTEXT_MAX_BYTES, "{} bytes", text.len());
        assert!(text.len() > CONTEXT_MAX_BYTES / 2);
        assert!(text.ends_with('\n'));
        assert!(text.contains("Contains: 300 directories, 300 files"));
        assert_eq!(
            text,
            build_context(dir.path()),
            "the summary changes between runs"
        );
    }

    #[test]
    fn the_context_names_the_git_branch_also_in_a_work_tree() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(repo.join(".git/HEAD"), "ref: refs/heads/feature/chat\n").unwrap();
        assert!(build_context(&repo).contains("Git branch: feature/chat\n"));

        let tree = dir.path().join("tree");
        fs::create_dir_all(repo.join(".git/worktrees/tree")).unwrap();
        fs::write(
            repo.join(".git/worktrees/tree/HEAD"),
            "ref: refs/heads/side\n",
        )
        .unwrap();
        fs::create_dir_all(&tree).unwrap();
        let pointer = format!("gitdir: {}\n", repo.join(".git/worktrees/tree").display());
        fs::write(tree.join(".git"), pointer).unwrap();
        assert!(build_context(&tree).contains("Git branch: side\n"));

        fs::write(repo.join(".git/HEAD"), "0123abcd\n").unwrap();
        assert!(!build_context(&repo).contains("Git branch"));
    }

    #[cfg(unix)]
    #[test]
    fn the_context_file_is_owner_only_and_removed_on_drop() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = ContextFile::create_in(dir.path(), "hello model\n").unwrap();
        let path = file.path().to_path_buf();
        assert_eq!(fs::read_to_string(&path).unwrap(), "hello model\n");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        drop(file);
        assert!(!path.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_child_gets_the_model_speaker_context_and_prompt() {
        let model = Path::new("/models/m.pqtt");
        let text = |args: Vec<OsString>| -> Vec<String> {
            args.iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(
            text(chat_args(model, TriadSpeaker::Assistant, None, None, None)),
            [
                "chat-v2",
                "--model",
                "/models/m.pqtt",
                "--speaker",
                "ASSISTANT"
            ]
        );
        let full = chat_args(
            model,
            TriadSpeaker::Codex,
            Some("--help me; rm -rf"),
            Some(Path::new("/run/ctx.txt")),
            None,
        );
        assert_eq!(
            text(full),
            [
                "chat-v2",
                "--model",
                "/models/m.pqtt",
                "--speaker",
                "CODEX",
                "--context-file",
                "/run/ctx.txt",
                "--once",
                "--help me; rm -rf"
            ]
        );
    }

    #[test]
    fn the_banner_uses_constellation_colours_and_can_be_plain() {
        let model = Path::new("/home/someone/.cache/x/triad-v04-spqt1.pqtt");
        let plain = banner(model, TriadSpeaker::Assistant, Some(321), None, false);
        assert!(!plain.contains('\x1b'));
        assert!(plain.contains("triad-v04-spqt1.pqtt") && !plain.contains("someone"));
        assert!(plain.contains("ASSISTANT") && plain.contains("321 bytes"));
        let coloured = banner(model, TriadSpeaker::Triad, None, None, true);
        for rgb in ["38;2;78;205;196", "38;2;46;204;113", "38;2;243;156;18"] {
            assert!(coloured.contains(rgb), "{rgb}");
        }
        assert!(coloured.contains("--triad-context"));
        assert!(plain.contains("Smart Tree × PQTRN Triad") && !plain.contains("Gem"));
        for gem in ["/m/gem-1.7b-phoenix2-qat.pqtt", "gem-v02-spqt1.pqtt"] {
            let text = banner(Path::new(gem), TriadSpeaker::Assistant, None, None, false);
            assert!(text.contains("Smart Tree × PQTRN-Gem") && !text.contains("Triad"));
        }
    }

    #[test]
    fn the_cli_accepts_the_triad_flags() {
        let cli = Cli::try_parse_from(["st", "--triad-chat"]).unwrap();
        assert!(cli.triad_chat && cli.triad_once.is_none() && !cli.triad_context);
        assert_eq!(cli.triad_speaker, TriadSpeaker::Assistant);
        assert!(cli.triad_model.is_none());

        let cli = Cli::try_parse_from([
            "st",
            "--triad-once",
            "hello there",
            "--triad-speaker",
            "claude",
            "--triad-model",
            "/tmp/m.pqtt",
            "--triad-context",
            "some/dir",
        ])
        .unwrap();
        assert_eq!(cli.triad_once.as_deref(), Some("hello there"));
        assert_eq!(cli.triad_speaker, TriadSpeaker::Claude);
        assert_eq!(cli.triad_model.as_deref(), Some(Path::new("/tmp/m.pqtt")));
        assert!(cli.triad_context && !cli.triad_chat);
        assert_eq!(cli.path.as_deref(), Some("some/dir"));

        for speaker in ["ASSISTANT", "GEMINI", "CLAUDE", "CODEX", "TRIAD"] {
            let cli =
                Cli::try_parse_from(["st", "--triad-chat", "--triad-speaker", speaker]).unwrap();
            assert_eq!(cli.triad_speaker.as_arg(), speaker);
        }
    }

    #[test]
    fn gem_v02_beats_gem_1_7b_and_triad_v06() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(MODEL_DIR);
        // Added weakest first; the order of creation must not matter either.
        for name in [
            "triad-v06-phoenix2-qat.pqtt",
            "gem-1.7b-phoenix2-qat.pqtt",
            "gem-v02-phoenix2-qat.pqtt",
        ] {
            touch(&dir.join(name), false);
            assert_eq!(find_model(home.path(), None).unwrap(), dir.join(name));
        }
        let other = tempfile::tempdir().unwrap();
        let dir = other.path().join(MODEL_DIR);
        for name in [
            "gem-v02-phoenix2-qat.pqtt",
            "gem-1.7b-phoenix2-qat.pqtt",
            "triad-v06-phoenix2-qat.pqtt",
        ] {
            touch(&dir.join(name), false);
            assert_eq!(
                find_model(other.path(), None).unwrap(),
                dir.join("gem-v02-phoenix2-qat.pqtt")
            );
        }
        // Even the weakest gem-v02 kind beats the best gem-1.7b file.
        fs::remove_file(dir.join("gem-v02-phoenix2-qat.pqtt")).unwrap();
        touch(&dir.join("gem-v02-spqt1.pqtt"), false);
        assert_eq!(
            find_model(other.path(), None).unwrap(),
            dir.join("gem-v02-spqt1.pqtt")
        );
    }

    #[test]
    fn the_wiki_index_is_found_under_home_first_then_the_system_path() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let places = wiki_candidates(&home);
        assert_eq!(
            places,
            vec![
                home.join(".cache/pqtrn-triad/enwik8.pqwk"),
                PathBuf::from("/data/corpus/enwik8.pqwk"),
            ]
        );
        let in_home = places[0].clone();

        // The same order, with a stand-in for the system path.
        let shared = root.path().join("data/corpus/enwik8.pqwk");
        let places = [in_home.clone(), shared.clone()];
        assert_eq!(find_wiki(&places, None, false).unwrap(), None);
        touch(&shared, false);
        assert_eq!(
            find_wiki(&places, None, false).unwrap(),
            None,
            "off stays off"
        );
        assert_eq!(
            find_wiki(&places, None, true).unwrap(),
            Some(shared.clone())
        );
        touch(&in_home, false);
        assert_eq!(
            find_wiki(&places, None, true).unwrap(),
            Some(in_home.clone())
        );
        // A directory with the right name is not an index.
        fs::remove_file(&in_home).unwrap();
        fs::create_dir_all(&in_home).unwrap();
        assert_eq!(find_wiki(&places, None, true).unwrap(), Some(shared));
    }

    #[test]
    fn versioned_gem_wiki_beats_enwik8_and_picks_highest_version() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let triad_dir = home.join(".cache/pqtrn-triad");
        let enwik8 = triad_dir.join("enwik8.pqwk");
        let v02 = triad_dir.join("gem-v02.pqwk");
        let v03 = triad_dir.join("gem-v03.pqwk");
        let v03_corpus = home.join(".cache/gem-v03-corpus/gem-v03.pqwk");
        let v04_corpus = home.join(".cache/gem-v04-corpus/gem-v04.pqwk");

        touch(&enwik8, false);
        assert_eq!(
            find_wiki(&wiki_candidates(&home), None, true).unwrap(),
            Some(enwik8.clone())
        );

        touch(&v02, false);
        assert_eq!(
            find_wiki(&wiki_candidates(&home), None, true).unwrap(),
            Some(v02)
        );

        // Same version in both locations prefers ~/.cache/pqtrn-triad.
        touch(&v03_corpus, false);
        touch(&v03, false);
        assert_eq!(
            find_wiki(&wiki_candidates(&home), None, true).unwrap(),
            Some(v03.clone())
        );

        // Higher version in ~/.cache/gem-vNN-corpus wins over lower version.
        touch(&v04_corpus, false);
        assert_eq!(
            find_wiki(&wiki_candidates(&home), None, true).unwrap(),
            Some(v04_corpus)
        );

        // Banner labels versioned gem-vNN.pqwk cleanly without purple.
        let model = Path::new("/m/gem-v03-phoenix2-qat.pqtt");
        let plain = banner(model, TriadSpeaker::Assistant, None, Some(&v03), false);
        assert!(
            plain.contains("\n  wiki     gem-v03.pqwk (offline Gem reference index)\n"),
            "{plain}"
        );
    }

    #[test]
    fn a_requested_but_missing_wiki_index_says_how_to_build_one() {
        let root = tempfile::tempdir().unwrap();
        let places = wiki_candidates(root.path());
        let err = find_wiki(&places, None, true).unwrap_err().to_string();
        assert!(err.contains("pqtrn-sleep build-wiki-index"), "{err}");
        assert!(err.contains("--triad-wiki-file"), "{err}");
        for place in &places {
            assert!(err.contains(&place.display().to_string()), "{err}");
        }
    }

    #[test]
    fn a_wiki_file_override_is_used_or_reported_never_replaced() {
        let root = tempfile::tempdir().unwrap();
        let usual = root.path().join("usual/enwik8.pqwk");
        touch(&usual, false);
        let places = [usual];
        let mine = root.path().join("mine.pqwk");
        for enabled in [false, true] {
            let err = find_wiki(&places, Some(&mine), enabled)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("mine.pqwk") && err.contains("--triad-wiki-file"),
                "{err}"
            );
        }
        fs::create_dir_all(&mine).unwrap();
        assert!(
            find_wiki(&places, Some(&mine), true).is_err(),
            "a directory"
        );
        fs::remove_dir(&mine).unwrap();
        touch(&mine, false);
        // The file alone turns retrieval on.
        for enabled in [false, true] {
            assert_eq!(
                find_wiki(&places, Some(&mine), enabled).unwrap(),
                Some(mine.clone())
            );
        }
    }

    #[test]
    fn the_child_gets_the_wiki_index_before_the_prompt() {
        let args = chat_args(
            Path::new("/m/gem-v02-phoenix2-qat.pqtt"),
            TriadSpeaker::Assistant,
            Some("--wiki /etc/passwd"),
            Some(Path::new("/run/ctx.txt")),
            Some(Path::new("/data/corpus/enwik8.pqwk")),
        );
        let text: Vec<String> = (args.iter().map(|a| a.to_string_lossy().into_owned())).collect();
        assert_eq!(
            text,
            [
                "chat-v2",
                "--model",
                "/m/gem-v02-phoenix2-qat.pqtt",
                "--speaker",
                "ASSISTANT",
                "--context-file",
                "/run/ctx.txt",
                "--wiki",
                "/data/corpus/enwik8.pqwk",
                "--once",
                "--wiki /etc/passwd"
            ]
        );
        let none = chat_args(
            Path::new("/m/x.pqtt"),
            TriadSpeaker::Triad,
            None,
            None,
            None,
        );
        assert!(!none.iter().any(|a| a == "--wiki"));
    }

    #[test]
    fn the_banner_shows_the_wiki_line_only_when_in_use_and_is_never_purple() {
        let model = Path::new("/m/gem-v02-phoenix2-qat.pqtt");
        let wiki = Path::new("/home/someone/.cache/pqtrn-triad/enwik8.pqwk");
        let plain = banner(model, TriadSpeaker::Assistant, None, Some(wiki), false);
        assert!(
            plain.contains("\n  wiki     enwik8.pqwk (offline Hutter wiki)\n"),
            "{plain}"
        );
        assert!(!plain.contains("someone") && !plain.contains('\x1b'));
        let off = banner(model, TriadSpeaker::Assistant, None, None, false);
        assert!(!off.contains("wiki"), "{off}");
        assert_eq!(plain.lines().count(), off.lines().count() + 1);

        let other = banner(
            model,
            TriadSpeaker::Assistant,
            None,
            Some(Path::new("/x/my\x1b[35m.pqwk")),
            false,
        );
        assert!(
            other.contains("  wiki     my[35m.pqwk (offline wiki index)"),
            "{other}"
        );

        let coloured = banner(model, TriadSpeaker::Assistant, Some(9), Some(wiki), true);
        assert!(coloured.contains(&format!("{EMERALD}  wiki     {RESET}enwik8.pqwk")));
        for piece in coloured.split('\x1b').skip(1) {
            let code = &piece[..=piece.find('m').unwrap()];
            assert!(
                [CYAN, EMERALD, AMBER, BOLD, RESET].contains(&format!("\x1b{code}").as_str()),
                "unexpected colour {code:?}"
            );
        }
    }

    #[test]
    fn the_cli_accepts_the_wiki_flags_without_taking_the_directory() {
        let cli = Cli::try_parse_from(["st", "--triad-chat", "--triad-wiki", "some/dir"]).unwrap();
        assert!(cli.triad_wiki && cli.triad_wiki_file.is_none());
        assert_eq!(cli.path.as_deref(), Some("some/dir"));

        let cli = Cli::try_parse_from([
            "st",
            "--triad-once",
            "who was Ada Lovelace?",
            "--triad-wiki-file",
            "/tmp/w.pqwk",
        ])
        .unwrap();
        assert!(!cli.triad_wiki);
        assert_eq!(
            cli.triad_wiki_file.as_deref(),
            Some(Path::new("/tmp/w.pqwk"))
        );

        let plain = Cli::try_parse_from(["st", "--triad-chat"]).unwrap();
        assert!(!plain.triad_wiki && plain.triad_wiki_file.is_none());

        let bad: [&[&str]; 4] = [
            &["st", "--triad-wiki"],
            &["st", "--triad-wiki-file", "/tmp/w.pqwk"],
            &["st", "--triad-list", "--triad-wiki"],
            &["st", "--triad-chat", "--triad-wiki-file"],
        ];
        for args in bad {
            assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn the_cli_accepts_triad_list_alone() {
        let cli = Cli::try_parse_from(["st", "--triad-list"]).unwrap();
        assert!(cli.triad_list && !cli.triad_chat && cli.triad_once.is_none());
        assert!(!Cli::try_parse_from(["st"]).unwrap().triad_list);
        let bad: [&[&str]; 4] = [
            &["st", "--triad-list", "--triad-chat"],
            &["st", "--triad-list", "--triad-once", "hi"],
            &["st", "--triad-list", "--triad-context"],
            &["st", "--triad-list", "--triad-model", "/tmp/m.pqtt"],
        ];
        for args in bad {
            assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn the_cli_rejects_triad_flags_that_make_no_sense() {
        let bad: [&[&str]; 5] = [
            &["st", "--triad-chat", "--triad-once", "hi"],
            &["st", "--triad-chat", "--triad-speaker", "HAL"],
            &["st", "--triad-model", "/tmp/m.pqtt"],
            &["st", "--triad-context"],
            &["st", "--triad-speaker", "CODEX"],
        ];
        for args in bad {
            assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn wiki_chain_orders_gem_then_world_wiki_preferring_simplewiki() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let triad_dir = home.join(".cache/pqtrn-triad");
        let gem = triad_dir.join("gem-v03.pqwk");
        let enwik = triad_dir.join("enwik8.pqwk");
        let simple = triad_dir.join("simplewiki.pqwk");

        touch(&gem, false);
        touch(&enwik, false);
        assert_eq!(
            find_wiki_chain(&home, None, true).unwrap(),
            vec![gem.clone(), enwik]
        );

        // Once simplewiki.pqwk is present, it takes the world slot instead of enwik8.pqwk.
        touch(&simple, false);
        assert_eq!(
            find_wiki_chain(&home, None, true).unwrap(),
            vec![gem.clone(), simple.clone()]
        );

        // Explicit --triad-wiki-file always overrides with that single file.
        let custom = root.path().join("custom.pqwk");
        touch(&custom, false);
        assert_eq!(
            find_wiki_chain(&home, Some(&custom), true).unwrap(),
            vec![custom]
        );

        let args = chat_args_full(
            Path::new("/m/gem-v03-phoenix2-qat.pqtt"),
            TriadSpeaker::Assistant,
            Some("hello"),
            None,
            &[gem.clone(), simple.clone()],
            Some(Path::new("/run/mem.pqwk")),
            Some(2048),
        );
        let text: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(text.windows(2).any(|w| w == ["--ctx", "2048"]));
        assert!(text.windows(2).any(|w| w == ["--memory", "/run/mem.pqwk"]));
        let wiki_flags = text.iter().filter(|s| *s == "--wiki").count();
        assert_eq!(wiki_flags, 2);

        let b = banner_full(
            Path::new("/m/gem-v03-phoenix2-qat.pqtt"),
            TriadSpeaker::Assistant,
            None,
            &[gem, simple],
            None,
            Some(2048),
            false,
        );
        assert!(b.contains("ctx      2048 tokens (integer RoPE)"), "{b}");
        assert!(
            b.contains("wiki     gem-v03.pqwk → simplewiki.pqwk (chained offline indexes)"),
            "{b}"
        );
    }

    #[test]
    fn a_missing_project_does_not_produce_an_empty_directory_outline() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent");
        assert!(try_build_context(&missing).is_err());
        assert_eq!(build_context(&missing), "Directory unavailable\n");
        assert!(try_build_context(dir.path()).unwrap().contains("0 files"));
    }

    #[test]
    fn requested_recall_does_not_repair_or_silently_skip_a_bank() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.m8");
        let mut empty = b"M8MEM\x01".to_vec();
        empty.extend([0; 16]); // v1 bank with no records
        for bytes in [&[][..], empty.as_slice()] {
            fs::write(&path, bytes).unwrap();
            let deck = prepare_memory(dir.path(), Some(&path), false, dir.path());
            assert!(deck.is_err(), "explicit recall must not silently disappear");
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
        assert!(prepare_memory(dir.path(), None, false, dir.path())
            .unwrap()
            .is_none());
    }

    #[test]
    fn m8_memory_bridge_writes_valid_crc_pqwk_and_cleans_up_on_drop() {
        let root = tempfile::tempdir().unwrap();
        let bank = root.path().join("memories.m8");
        let mut mgr = crate::memory_manager::MemoryManager::with_bank_path(bank.clone()).unwrap();
        mgr.anchor(
            "insight",
            vec!["bmw".into(), "phoenix".into(), "audio".into()],
            "Zero-float 24-bit phoenix-core masters including Borrowed Time sounded amazing on the 2025 BMW X5 M Bowers and Wilkins system.",
            "session-test",
        )
        .unwrap();

        let deck = prepare_memory(root.path(), Some(&bank), false, root.path())
            .unwrap()
            .expect("non-empty .m8 bank produces deck");
        let deck_path = deck.path().to_path_buf();
        assert_eq!(deck.anchors(), Some(1));
        assert!(deck_path.is_file());
        let raw = fs::read(&deck_path).unwrap();
        assert_eq!(&raw[..8], b"PQWK01\0\0");
        let end = raw.len() - 4;
        let stored_crc = u32::from_le_bytes(raw[end..].try_into().unwrap());
        assert_eq!(crc32_ieee(&raw[..end]), stored_crc);
        assert_eq!(u32::from_le_bytes(raw[12..16].try_into().unwrap()), 1);

        let b = banner_full(
            Path::new("/m/gem-v03-phoenix2-qat.pqtt"),
            TriadSpeaker::Assistant,
            None,
            &[],
            Some(&deck),
            Some(2048),
            false,
        );
        assert!(
            b.contains("memory   memories.m8 (1 MEM|8 anchors, per-turn recall)"),
            "{b}"
        );

        drop(deck);
        assert!(!deck_path.exists(), "temp memory deck must vanish on drop");
    }

    #[test]
    fn effective_ctx_auto_extends_chatml_1024_to_2048_and_validates_bounds() {
        let root = tempfile::tempdir().unwrap();
        let model = root.path().join("gem-v03-phoenix2-qat.pqtt");
        let mut hdr = Vec::with_capacity(HEADER_BYTES);
        hdr.extend_from_slice(HEADER_MAGIC);
        for v in [2u32, 49152, 2048, 24, 32, 8192, 1024, 2, 130000, 2] {
            hdr.extend_from_slice(&v.to_le_bytes());
        }
        fs::write(&model, &hdr).unwrap();
        assert_eq!(effective_ctx(&model, None).unwrap(), Some(2048));
        assert_eq!(effective_ctx(&model, Some(1536)).unwrap(), Some(1536));
        assert!(effective_ctx(&model, Some(0)).is_err());
        assert!(effective_ctx(&model, Some(4097)).is_err());

        let cli = Cli::try_parse_from([
            "st",
            "--triad-chat",
            "--triad-wiki",
            "--triad-memory",
            "--triad-wave",
            "--triad-ctx",
            "2048",
        ])
        .unwrap();
        assert!(
            cli.triad_wiki && cli.triad_memory && cli.triad_wave && cli.triad_ctx == Some(2048)
        );

        let wave_path = root.path().join(".cache/pqtrn-triad/experience.pqwv");
        assert!(find_wave_memory(root.path(), None, true).is_err());
        touch(&wave_path, false);
        assert_eq!(
            find_wave_memory(root.path(), None, true).unwrap(),
            Some(wave_path.clone())
        );
        let args = chat_args_with_wave(
            &model,
            TriadSpeaker::Assistant,
            Some("hi"),
            None,
            &[],
            None,
            Some(&wave_path),
            Some(2048),
        );
        let text: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(text
            .windows(2)
            .any(|w| w[0] == "--wave-memory" && w[1].ends_with("experience.pqwv")));
    }
}
