//! Offline chat with the PQTRN Triad model, straight from `st`.
//!
//! `st` does not run the model itself: it finds the newest checkpoint and the
//! `pqtrn-sleep` binary, optionally writes a short summary of the target directory to a
//! private temp file, and hands the terminal to `pqtrn-sleep chat-v2`. Nothing here
//! touches the network. All arithmetic is integer.

use anyhow::{bail, Context, Result};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Fixed fallback list under `~/.cache/pqtrn-triad-models/`, newest and best first. It is
/// consulted only when no versioned `triad-vNN-<kind>.pqtt` checkpoint is found.
pub const MODEL_CANDIDATES: [&str; 5] = [
    "triad-v04-phoenix2-qat.pqtt",
    "triad-v04-spqt1.pqtt",
    "triad-v03b-phoenix2-qat.pqtt",
    "triad-v03b-spqt1.pqtt",
    "triad-v02-absmean.pqtt",
];
/// Checkpoint kinds picked up for any version, best first within one version.
pub const MODEL_KINDS: [&str; 2] = ["phoenix2-qat", "spqt1"];
pub const MODEL_DIR: &str = ".cache/pqtrn-triad-models";
pub const BIN_NAME: &str = "pqtrn-sleep";
pub const BIN_ENV: &str = "PQTRN_SLEEP_BIN";
const BIN_HOME_FALLBACKS: [&str; 2] = [
    ".local/bin/pqtrn-sleep",
    "source/8t-is/.worktree-codex-pqtrn-triad-train/target/release/pqtrn-sleep",
];
/// The directory summary never exceeds this many bytes.
pub const CONTEXT_MAX_BYTES: usize = 1200;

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
}

// --- discovery ---------------------------------------------------------------------------

/// Splits `triad-v<digits><letters>-<kind>.pqtt` into (version number, revision letters,
/// rank of the kind in [`MODEL_KINDS`]). Any other name gives `None`.
fn parse_versioned(name: &str) -> Option<(u64, &str, usize)> {
    let rest = name.strip_prefix("triad-v")?.strip_suffix(".pqtt")?;
    let (version, kind) = rest.split_once('-')?;
    let digits = version.bytes().take_while(u8::is_ascii_digit).count();
    let (number, revision) = version.split_at(digits);
    if digits == 0 || !revision.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    let rank = MODEL_KINDS.iter().position(|k| *k == kind)?;
    Some((number.parse().ok()?, revision, rank))
}

/// The checkpoint with the highest version in `dir`: v05 beats v04, v03b beats v03, and
/// within one version the earlier entry of [`MODEL_KINDS`] wins.
fn newest_versioned(dir: &Path) -> Option<PathBuf> {
    let mut best: Option<((u64, String), usize, PathBuf)> = None;
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let file_name = entry.file_name();
        let Some((number, revision, rank)) = file_name.to_str().and_then(parse_versioned) else {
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

/// The checkpoint to load: the override if given, else the first candidate that exists.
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
    if let Some(found) = newest_versioned(&dir) {
        return Ok(found);
    }
    if let Some(found) = (MODEL_CANDIDATES.iter().map(|name| dir.join(name))).find(|p| p.is_file())
    {
        return Ok(found);
    }
    bail!(
        "No Triad checkpoint found in {}.\n  Looked for the highest triad-vNN-{{{}}}.pqtt, then, in order: {}\n  Train or copy one there, or point at a file with --triad-model <PATH>.",
        dir.display(),
        MODEL_KINDS.join(","),
        MODEL_CANDIDATES.join(", ")
    )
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

/// A short plain-text summary of `dir` for the model: its name, git branch, and its
/// largest directories and files by name and size. File contents are never read, hidden
/// and secret-looking entries are left out, and symbolic links are not followed. The
/// result is at most [`CONTEXT_MAX_BYTES`] bytes.
pub fn build_context(dir: &Path) -> String {
    let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let name = (dir.file_name().and_then(printable_name)).unwrap_or_else(|| "directory".into());
    let mut dirs: Vec<(String, u64)> = Vec::new();
    let mut files: Vec<(String, u64)> = Vec::new();
    for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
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
        "Smart Tree context (names and sizes only)".to_string(),
        format!("Directory: {name}"),
    ];
    lines.extend(git_branch(&dir).map(|b| format!("Git branch: {b}")));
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
    out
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

// --- launch ------------------------------------------------------------------------------

/// The arguments handed to `pqtrn-sleep`.
pub fn chat_args(
    model: &Path,
    speaker: TriadSpeaker,
    once: Option<&str>,
    context_file: Option<&Path>,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "chat-v2".into(),
        "--model".into(),
        model.into(),
        "--speaker".into(),
        speaker.as_arg().into(),
    ];
    if let Some(file) = context_file {
        args.extend(["--context-file".into(), file.into()]);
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

/// The session banner. Plain text when `color` is false.
pub fn banner(
    model: &Path,
    speaker: TriadSpeaker,
    context_bytes: Option<usize>,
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
    [
        format!("{c}{b}  Smart Tree × PQTRN Triad{r}{c}  ·  offline chat, zero floats{r}"),
        format!("{e}  model    {r}{model_name}"),
        format!("{e}  speaker  {r}{}", speaker.as_arg()),
        format!("{e}  context  {r}{context}"),
        format!("{a}  Runs on this machine only. Ctrl-D or Ctrl-C ends the chat.{r}"),
        String::new(),
    ]
    .join("\n")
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
    let binary = find_binary(
        std::env::var_os(BIN_ENV).as_deref(),
        std::env::var_os("PATH").as_deref(),
        &home,
    )?;

    let context = match &options.context_dir {
        Some(dir) => {
            let text = build_context(dir);
            Some((
                text.len(),
                ContextFile::create_in(&private_temp_dir(), &text)?,
            ))
        }
        None => None,
    };
    let context_path = context.as_ref().map(|(_, file)| file.path());

    if options.once.is_none() {
        let stderr = std::io::stderr();
        let color = stderr.is_terminal() && std::env::var_os("NO_COLOR").is_none();
        let bytes = context.as_ref().map(|(n, _)| *n);
        eprintln!("{}", banner(&model, options.speaker, bytes, color));
    }

    // Ctrl-C goes to the child as well as to us. Holding these handlers keeps `st`
    // alive through it, so the context file is removed when the child has finished.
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
        .args(chat_args(
            &model,
            options.speaker,
            options.once.as_deref(),
            context_path,
        ))
        .status()
        .with_context(|| format!("could not start {}", binary.display()))?;
    drop(context);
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
            "triad-v999-phoenix2.pqtt",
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
        assert_eq!(
            parse_versioned("triad-v05-phoenix2-qat.pqtt"),
            Some((5, "", 0))
        );
        assert_eq!(parse_versioned("triad-v03b-spqt1.pqtt"), Some((3, "b", 1)));
        assert_eq!(parse_versioned("triad-v02-absmean.pqtt"), None);
        assert_eq!(parse_versioned("triad-v-spqt1.pqtt"), None);
        assert_eq!(parse_versioned("triad-v05-spqt1.json"), None);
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
            text(chat_args(model, TriadSpeaker::Assistant, None, None)),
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
        let plain = banner(model, TriadSpeaker::Assistant, Some(321), false);
        assert!(!plain.contains('\x1b'));
        assert!(plain.contains("triad-v04-spqt1.pqtt") && !plain.contains("someone"));
        assert!(plain.contains("ASSISTANT") && plain.contains("321 bytes"));
        let coloured = banner(model, TriadSpeaker::Triad, None, true);
        for rgb in ["38;2;78;205;196", "38;2;46;204;113", "38;2;243;156;18"] {
            assert!(coloured.contains(rgb), "{rgb}");
        }
        assert!(coloured.contains("--triad-context"));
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
}
