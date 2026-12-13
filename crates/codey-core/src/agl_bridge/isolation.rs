//! Isolated agent home setup, auth syncing, and helper re-exec dispatch.

use super::*;

/// Set the SDK identity and its private data home before dispatching any
/// command, including a re-exec as an agent or computer-use helper.
pub fn set_home() {
    let dir = crate::paths::agent_home();
    let exe = std::env::current_exe().expect("locate the Codey executable");
    agl::brand::set(agl::brand::Brand {
        cli_name: "codey".into(),
        display_name: "Codey".into(),
        home: Some(dir),
        service_label: "ai.codey.serve".into(),
        systemd_unit: "codey.service".into(),
        releases: None,
        app_launcher: Some(exe.clone()),
        computer_helper: Some(exe),
        product: Some(agl::brand::Product {
            name: "Codey".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        }),
        isolated_agents_default: true,
        ..agl::brand::Brand::default()
    }).expect("initialize Codey before using the agent SDK");
    // The SDK consults this variable before its brand. Never adopt an
    // unrelated daemon's home, or pass a Codey override to a user's own
    // CLI. Codey's helper processes initialize the same brand in main.
    // SAFETY: called once at process startup before creating any threads.
    unsafe { std::env::remove_var("AGL_HOME") };
    ensure_agent_runtime_env();
    crate::browser_bridge::register_agl_provider();
}

/// Default installation directories for CLIs whose installers may not be on a
/// headless service's PATH (Antigravity, Cursor), beyond what `agl::shellenv`
/// already checks.
pub(super) fn extra_agent_bin_dirs(home: &std::path::Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(not(windows))]
    {
        for rel in [
            ".local/bin",
            ".antigravity/antigravity/bin",
            ".antigravity/bin",
            ".gemini/antigravity/bin",
            ".gemini/antigravity-cli/bin",
            ".cursor/bin",
        ] {
            dirs.push(home.join(rel));
        }
        dirs.push(PathBuf::from("/opt/antigravity/bin"));
        #[cfg(target_os = "macos")]
        {
            dirs.push(PathBuf::from("/Applications/Antigravity.app/Contents/Resources/app/bin"));
            dirs.push(home.join("Applications/Antigravity.app/Contents/Resources/app/bin"));
        }
    }
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(PathBuf::from) {
            dirs.push(local.join("Antigravity").join("bin"));
            dirs.push(local.join("agy").join("bin"));
            dirs.push(local.join("Programs").join("Antigravity").join("bin"));
            dirs.push(local.join("Programs").join("cursor").join("resources").join("app").join("bin"));
        }
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join(".antigravity").join("antigravity").join("bin"));
        dirs.push(home.join(".antigravity").join("bin"));
        dirs.push(home.join(".cursor").join("bin"));
    }
    dirs
}

/// Append `extra` directories to `existing` without duplicating entries or
/// changing existing precedence.
pub(super) fn merge_path_entries(existing: Option<&std::ffi::OsStr>, extra: &[PathBuf]) -> Option<std::ffi::OsString> {
    let mut entries: Vec<PathBuf> = existing
        .map(|p| std::env::split_paths(p).collect())
        .unwrap_or_default();
    let mut changed = false;
    for dir in extra {
        if !dir.as_os_str().is_empty() && !entries.contains(dir) {
            entries.push(dir.clone());
            changed = true;
        }
    }
    changed.then(|| std::env::join_paths(entries).ok()).flatten()
}

/// Ensure background services (such as Linux `systemd --user` units) have a
/// usable `SHELL` for `agl`'s login-shell probe and include Antigravity's
/// default installation directories on `PATH`.
/// Must be called once at process startup before spawning worker threads.
pub(super) fn ensure_agent_runtime_env() {
    #[cfg(unix)]
    if std::env::var_os("SHELL").is_none_or(|s| s.is_empty()) {
        let detected = unix_login_shell().or_else(|| {
            ["/bin/bash", "/usr/bin/bash", "/bin/zsh", "/bin/sh"]
                .into_iter()
                .map(PathBuf::from)
                .find(|p| p.is_file())
        });
        if let Some(shell) = detected {
            // SAFETY: called once at process startup before creating any threads.
            unsafe { std::env::set_var("SHELL", shell) };
        }
    }
    let home = crate::paths::user_home();
    if !home.as_os_str().is_empty() {
        let extra = extra_agent_bin_dirs(&home);
        if let Some(merged) = merge_path_entries(std::env::var_os("PATH").as_deref(), &extra) {
            // SAFETY: called once at process startup before creating any threads.
            unsafe { std::env::set_var("PATH", merged) };
        }
    }
}

#[cfg(unix)]
pub(super) fn unix_login_shell() -> Option<PathBuf> {
    use std::ffi::CStr;
    // SAFETY: called once at startup before any threads exist; `pw_shell` is a
    // valid NUL-terminated C string when `getpwuid` returns non-null.
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() || (*pw).pw_shell.is_null() {
            return None;
        }
        let s = CStr::from_ptr((*pw).pw_shell).to_str().ok()?.trim();
        let p = PathBuf::from(s);
        (!s.is_empty() && p.is_file()).then_some(p)
    }
}

/// Environment variables set on `codey serve` so embedded local agents store
/// their conversations under `~/.codey/agent/agents/<agent>` instead of
/// polluting the user's own agent apps (Codex / ChatGPT Desktop, Claude Code,
/// Antigravity, Kiro, Pi, OpenCode, OMP).
pub(super) const ISOLATED_AGENT_ENV_KEYS: &[&str] = &[
    "CODEX_HOME",
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_SECURESTORAGE_CONFIG_DIR",
    "KIRO_HOME",
    "PI_CODING_AGENT_SESSION_DIR",
    "OPENCODE_DB",
];

pub(super) struct OriginalAgentEnv {
    /// Original process-level values captured before isolation mutates `std::env`,
    /// used to restore a clean environment for user terminals (`pty_host`).
    process: Vec<(&'static str, Option<std::ffi::OsString>)>,
    codex_source: PathBuf,
    claude_source: PathBuf,
    kiro_source: PathBuf,
    codex_isolated: bool,
}

pub(super) static ORIGINAL_AGENT_ENV: OnceLock<OriginalAgentEnv> = OnceLock::new();

/// The value of an isolated agent env var as the user's process originally had
/// it (before Codey redirected it to `~/.codey/agent/agents/<agent>`).
pub fn original_agent_env(key: &str) -> Option<String> {
    if let Some(orig) = ORIGINAL_AGENT_ENV.get()
        && let Some((_, val)) = orig.process.iter().find(|(k, _)| *k == key) {
            return val
                .as_ref()
                .map(|v| v.to_string_lossy().into_owned())
                .filter(|s| !s.trim().is_empty());
        }
    std::env::var(key).ok().filter(|s| !s.trim().is_empty())
}

/// Restore user-facing agent environment variables on a child command (such as
/// an interactive shell in `pty_host`) so terminals opened through Codey keep
/// the user's own agent homes rather than Codey's isolated ones.
pub fn restore_agent_env(cmd: &mut std::process::Command) {
    let Some(orig) = ORIGINAL_AGENT_ENV.get() else { return };
    restore_agent_env_from(cmd, &orig.process);
}

/// Original process-level values of Codey-isolated agent env vars (or empty
/// if isolation has not run), for callers that construct custom environment
/// blocks directly (such as Windows ConPTY `CreateProcessW`).
pub fn restored_agent_env_pairs() -> Vec<(&'static str, Option<std::ffi::OsString>)> {
    ORIGINAL_AGENT_ENV
        .get()
        .map(|orig| orig.process.clone())
        .unwrap_or_default()
}

pub(super) fn restore_agent_env_from(
    cmd: &mut std::process::Command,
    original: &[(&'static str, Option<std::ffi::OsString>)],
) {
    for (key, value) in original {
        match value {
            Some(v) => {
                cmd.env(key, v);
            }
            None => {
                cmd.env_remove(key);
            }
        }
    }
}

/// Top-level string setting of a `config.toml` (before the first `[table]`).
pub(super) fn toml_top_level_string(config: &str, key: &str) -> Option<String> {
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            break;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        if k.trim() == key {
            let v = v.split('#').next().unwrap_or("").trim();
            return Some(v.trim_matches(|c| c == '"' || c == '\'').to_string());
        }
    }
    None
}

/// Whether Codex can safely run with an isolated `CODEX_HOME` without losing
/// its login. Codex hashes `CODEX_HOME` into its OS keychain key when using
/// keyring-only credentials; file-backed `auth.json` (the default) and API-key
/// auth share cleanly.
pub(super) fn codex_can_isolate(source: &std::path::Path, has_api_key: bool) -> bool {
    if source.join("auth.json").is_file() || has_api_key {
        return true;
    }
    let config = std::fs::read_to_string(source.join("config.toml")).unwrap_or_default();
    let store = toml_top_level_string(&config, "cli_auth_credentials_store");
    !matches!(store.as_deref(), Some("keyring" | "auto"))
}

pub(super) fn same_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Generic directory sync for isolated agent homes: shares non-session config
/// and auth entries (symlinks on Unix, mtime-aware copies on Windows) while
/// leaving session/database/log entries isolated per Codey home.
pub(super) fn sync_isolated_dir(
    source: &std::path::Path,
    target: &std::path::Path,
    is_session_entry: impl Fn(&str, bool) -> bool,
    is_refresh_entry: impl Fn(&str) -> bool,
) -> std::io::Result<()> {
    if same_path(source, target) {
        return Ok(());
    }
    let Ok(entries) = std::fs::read_dir(source) else {
        return Ok(());
    };
    std::fs::create_dir_all(target)?;
    for entry in entries.flatten() {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else { continue };
        let src_path = entry.path();
        let Ok(meta) = std::fs::metadata(&src_path) else { continue };
        let is_dir = meta.is_dir();
        if is_session_entry(name, is_dir) {
            continue;
        }
        let dst_path = target.join(&name_os);
        #[cfg(unix)]
        {
            if std::fs::read_link(&dst_path).ok().as_deref() == Some(src_path.as_path()) {
                continue;
            }
            match std::fs::symlink_metadata(&dst_path) {
                Ok(dst_meta) => {
                    let broken_link = dst_meta.file_type().is_symlink() && !dst_path.exists();
                    let stale_file = !is_dir
                        && is_refresh_entry(name)
                        && !dst_meta.is_dir();
                    if broken_link || stale_file {
                        let _ = std::fs::remove_file(&dst_path);
                    } else {
                        continue;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => continue,
            }
            let _ = std::os::unix::fs::symlink(&src_path, &dst_path);
        }
        #[cfg(not(unix))]
        {
            if is_dir {
                continue;
            }
            let should_copy = match std::fs::metadata(&dst_path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                Ok(dst_meta) if is_refresh_entry(name) => {
                    meta.modified().ok() > dst_meta.modified().ok()
                }
                _ => false,
            };
            if should_copy {
                let _ = std::fs::copy(&src_path, &dst_path);
            }
        }
    }
    Ok(())
}

pub(super) fn has_runtime_file_suffix(lower: &str) -> bool {
    [".log", ".lock", ".sock", ".pid", ".tmp", "-wal", "-shm", "-journal", ".db", ".sqlite", ".sqlite3"]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

pub(super) const CODEX_SESSION_DIRS: &[&str] = &[
    "sessions",
    "archived_sessions",
    "shell_snapshots",
    "log",
    "logs",
    "tmp",
    "temp",
    "cache",
    "caches",
    "sqlite",
    "db",
    "run",
    "locks",
    "lock",
    "conversations",
];

pub(super) fn is_codex_session_entry(name: &str, is_dir: bool) -> bool {
    let lower = name.to_ascii_lowercase();
    if is_dir {
        return CODEX_SESSION_DIRS.iter().any(|s| lower == *s);
    }
    matches!(
        lower.as_str(),
        "history.jsonl"
            | "session_index.jsonl"
            | "models_cache.json"
            | "version.json"
            | "installation_id"
            | "internal_storage.json"
    ) || has_runtime_file_suffix(&lower)
}

pub(super) fn is_codex_refresh_entry(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "auth.json" | "config.toml")
}

pub(super) fn sync_codex_dir(source: &std::path::Path, target: &std::path::Path) -> std::io::Result<()> {
    sync_isolated_dir(source, target, is_codex_session_entry, is_codex_refresh_entry)
}

pub(super) const CLAUDE_SESSION_DIRS: &[&str] = &[
    "projects",
    "sessions",
    "session-env",
    "todos",
    "tasks",
    "debug",
    "file-history",
    "paste-cache",
    "shell-snapshots",
    "telemetry",
    "ide",
    "cache",
    "caches",
    "backups",
    "plans",
    "logs",
    "log",
    "tmp",
    "temp",
    "statsig",
    "downloads",
    "run",
    "locks",
    "lock",
];

pub(super) fn is_claude_session_entry(name: &str, is_dir: bool) -> bool {
    let lower = name.to_ascii_lowercase();
    if is_dir {
        return CLAUDE_SESSION_DIRS.iter().any(|s| lower == *s);
    }
    matches!(lower.as_str(), "history.jsonl" | "stats-cache.json")
        || has_runtime_file_suffix(&lower)
}

pub(super) fn is_claude_refresh_entry(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        ".credentials.json" | "settings.json" | "settings.local.json"
    )
}

pub(super) fn sync_claude_dir(source: &std::path::Path, target: &std::path::Path) -> std::io::Result<()> {
    sync_isolated_dir(source, target, is_claude_session_entry, is_claude_refresh_entry)
}

pub(super) const KIRO_SESSION_DIRS: &[&str] = &[
    "sessions",
    "session-index",
    "session-leases",
    "session-relationships",
    "logs",
    "log",
    "tmp",
    "temp",
    "cache",
    "caches",
    "locks",
    "lock",
];

pub(super) fn is_kiro_session_entry(name: &str, is_dir: bool) -> bool {
    let lower = name.to_ascii_lowercase();
    if is_dir {
        return KIRO_SESSION_DIRS.iter().any(|s| lower == *s);
    }
    has_runtime_file_suffix(&lower)
}

pub(super) fn is_kiro_refresh_entry(name: &str) -> bool {
    is_antigravity_auth_entry(name)
}

pub(super) fn sync_kiro_dir(source: &std::path::Path, target: &std::path::Path) -> std::io::Result<()> {
    sync_isolated_dir(source, target, is_kiro_session_entry, is_kiro_refresh_entry)
}

/// Directories inside `~/.gemini/antigravity-cli` that hold per-session or
/// runtime state and must stay isolated per `--app-data-dir`.
pub(super) const ANTIGRAVITY_SESSION_DIRS: &[&str] = &[
    "brain",
    "conversations",
    "sessions",
    "logs",
    "log",
    "tmp",
    "temp",
    "cache",
    "caches",
    "code_tracker",
    "implicit",
    "annotations",
    "browser_recordings",
    "daemon",
    "run",
    "locks",
    "lock",
    "scratch",
    "builtin",
];

pub(super) fn is_antigravity_session_entry(name: &str, is_dir: bool) -> bool {
    let lower = name.to_ascii_lowercase();
    if is_dir {
        return ANTIGRAVITY_SESSION_DIRS.iter().any(|s| lower == *s);
    }
    if matches!(lower.as_str(), "cli.log" | "acp.log" | "daemon.json" | "lock") {
        return true;
    }
    has_runtime_file_suffix(&lower)
}

pub(super) fn is_antigravity_auth_entry(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ["oauth", "auth", "cred", "token", "account", "login", "secret", "key"]
        .iter()
        .any(|needle| lower.contains(needle))
}

/// Share non-session files (especially terminal OAuth/credential files on
/// headless Linux servers without a keyring) from `source` into an isolated
/// `--app-data-dir` `target`.
pub(super) fn sync_antigravity_dir(source: &std::path::Path, target: &std::path::Path) -> std::io::Result<()> {
    sync_isolated_dir(source, target, is_antigravity_session_entry, is_antigravity_auth_entry)
}

/// Share the user's terminal `agy` login credentials and config into both of
/// Codey's isolated Antigravity data directories (`antigravity` for sessions
/// and `antigravity-probe` for model discovery).
pub fn sync_antigravity_auth() {
    let user_home = crate::paths::user_home();
    if user_home.as_os_str().is_empty() {
        return;
    }
    let gemini = user_home.join(".gemini");
    let primary = gemini.join("antigravity-cli");
    let fallback = gemini.join("antigravity");
    let source = if primary.is_dir() {
        primary
    } else if fallback.is_dir() {
        fallback
    } else {
        return;
    };
    let agents_root = agl::config::home().join("agents");
    for name in ["antigravity", "antigravity-probe"] {
        let _ = sync_antigravity_dir(&source, &agents_root.join(name));
    }
}

/// Initialize isolated data directories and process environment variables for
/// all local agents hosted by `codey serve`.
/// Must be called once before creating worker threads (from `start_local`).
pub(super) fn init_agent_isolation() {
    if ORIGINAL_AGENT_ENV.get().is_some() {
        sync_agent_homes();
        return;
    }
    let process: Vec<(&'static str, Option<std::ffi::OsString>)> = ISOLATED_AGENT_ENV_KEYS
        .iter()
        .map(|&k| (k, std::env::var_os(k)))
        .collect();
    // Warm up login-shell env while single-threaded so we learn any user-set
    // agent home paths (e.g. `CODEX_HOME`, `CLAUDE_CONFIG_DIR`) and API keys.
    agl::shellenv::warm_up();

    let user_home = crate::paths::user_home();
    let user_var = |key: &str| -> Option<String> {
        process
            .iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, v)| v.as_ref())
            .map(|v| v.to_string_lossy().into_owned())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| agl::shellenv::shell_var(key).filter(|s| !s.trim().is_empty()))
    };

    let codex_source = user_var("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home.join(".codex"));
    let claude_source = user_var("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home.join(".claude"));
    let claude_store = user_var("CLAUDE_SECURESTORAGE_CONFIG_DIR")
        .or_else(|| user_var("CLAUDE_CONFIG_DIR"))
        .unwrap_or_default();
    let kiro_source = user_var("KIRO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home.join(".kiro"));

    let has_codex_api_key = agl::shellenv::shell_var("OPENAI_API_KEY")
        .or_else(|| agl::shellenv::shell_var("CODEX_API_KEY"))
        .is_some_and(|v| !v.trim().is_empty());
    let codex_isolated = codex_can_isolate(&codex_source, has_codex_api_key);

    let agents_root = agl::config::home().join("agents");
    let codex_home = agents_root.join("codex");
    let claude_home = agents_root.join("claude");
    let kiro_home = agents_root.join("kiro");
    let pi_sessions = agents_root.join("pi").join("sessions");
    let omp_sessions = agents_root.join("omp").join("sessions");
    let opencode_dir = agents_root.join("opencode");
    let opencode_db = opencode_dir.join("opencode.db");

    for dir in [&codex_home, &claude_home, &kiro_home, &pi_sessions, &omp_sessions, &opencode_dir] {
        let _ = std::fs::create_dir_all(dir);
    }

    let need_shellenv_reload = ["CODEX_HOME", "KIRO_HOME"].iter().any(|&key| {
        let was_in_process = process.iter().any(|(k, v)| *k == key && v.is_some());
        !was_in_process && agl::shellenv::var(key).is_some()
    });

    // SAFETY: called once in `start_local()` before starting the tokio runtime
    // or spawning worker threads.
    unsafe {
        if codex_isolated {
            std::env::set_var("CODEX_HOME", &codex_home);
        } else {
            eprintln!(
                "codey: keeping user's CODEX_HOME ({}) because Codex is configured for keyring-only credentials without auth.json",
                codex_source.display()
            );
        }
        std::env::set_var("CLAUDE_CONFIG_DIR", &claude_home);
        std::env::set_var("CLAUDE_SECURESTORAGE_CONFIG_DIR", &claude_store);
        std::env::set_var("KIRO_HOME", &kiro_home);
        std::env::set_var("PI_CODING_AGENT_SESSION_DIR", &pi_sessions);
        std::env::set_var("OPENCODE_DB", &opencode_db);
    }

    if need_shellenv_reload {
        // Re-resolve imported login-shell variables so `agl::shellenv::apply`
        // does not overwrite `CODEX_HOME` or `KIRO_HOME` with the login shell's.
        agl::shellenv::reload();
    }

    let _ = ORIGINAL_AGENT_ENV.set(OriginalAgentEnv {
        process,
        codex_source,
        claude_source,
        kiro_source,
        codex_isolated,
    });

    sync_agent_homes();
}

/// Sync user auth & config files into Codey's isolated agent homes so logins
/// refreshed outside Codey stay available without sharing session history.
pub fn sync_agent_homes() {
    let agents_root = agl::config::home().join("agents");
    if let Some(orig) = ORIGINAL_AGENT_ENV.get() {
        if orig.codex_isolated {
            let _ = sync_codex_dir(&orig.codex_source, &agents_root.join("codex"));
        }
        let _ = sync_claude_dir(&orig.claude_source, &agents_root.join("claude"));
        let _ = sync_kiro_dir(&orig.kiro_source, &agents_root.join("kiro"));
    }
    sync_antigravity_auth();
}

/// Whether `agent` runs in a Codey-isolated data home on this machine.
pub fn is_agent_isolated(agent: &str) -> bool {
    let cfg = agl::config::Config::load().unwrap_or_default();
    // Respect copied/custom agents where the user explicitly set a custom data dir.
    if let Some(entry) = cfg.custom_agents.iter().find(|c| c.id == agent) {
        for key in ["CODEX_HOME", "CLAUDE_CONFIG_DIR", "KIRO_HOME", "PI_CODING_AGENT_SESSION_DIR", "OPENCODE_DB"] {
            if entry.env.get(key).is_some_and(|v| !v.trim().is_empty()) {
                return false;
            }
        }
    }
    let base = agent_base(agent);
    let protocol = agent_protocol(agent);
    if protocol == Some(agl::agents::Protocol::Codex) || base == "codex" {
        return ORIGINAL_AGENT_ENV.get().is_none_or(|o| o.codex_isolated);
    }
    if protocol == Some(agl::agents::Protocol::Claude) || base == "claude" {
        return true;
    }
    matches!(base.as_str(), "antigravity" | "kiro" | "pi" | "omp" | "opencode")
}

/// Extra CLI arguments that isolate agents whose session directory is set by
/// flags (`antigravity` via `--app-data-dir`, `omp` via `--session-dir`),
/// unless the caller already passed that flag explicitly.
pub(super) fn isolation_extra_args(agent: &str, existing: &[String]) -> Vec<String> {
    let base = agent_base(agent);
    let has_flag = |flag: &str| {
        let prefix = format!("{flag}=");
        existing.iter().any(|arg| arg == flag || arg.starts_with(&prefix))
    };
    let agents_root = agl::config::home().join("agents");
    match base.as_str() {
        "antigravity" if !has_flag("--app-data-dir") && !has_flag("--app_data_dir") => {
            let Some(def) = builtin_agent("antigravity") else { return Vec::new() };
            agl::agents::isolation::args(&def, &agents_root.join("antigravity"))
        }
        "omp" if !has_flag("--session-dir") => {
            let Some(def) = builtin_agent("omp") else { return Vec::new() };
            let home = agents_root.join("omp");
            let _ = std::fs::create_dir_all(home.join("sessions"));
            agl::agents::isolation::args(&def, &home)
        }
        _ => Vec::new(),
    }
}

/// One-time migration when upgrading from unisolated local agent sessions:
/// removes pre-isolation `codey:*` entries for isolated agents from agl's
/// `sessions.json` so agl does not attempt to resume native IDs stored in the
/// user's own agent home.
pub(super) fn migrate_legacy_sessions_for_isolation(
    sessions_path: &std::path::Path,
    marker_path: &std::path::Path,
) -> Result<()> {
    if marker_path.is_file() {
        return Ok(());
    }
    if let Ok(bytes) = std::fs::read(sessions_path)
        && let Ok(mut sessions) = serde_json::from_slice::<Vec<Value>>(&bytes)
    {
        let before = sessions.len();
        sessions.retain(|session| {
            let is_codey = session["name"]
                .as_str()
                .is_some_and(|name| name.starts_with("codey:"));
            if !is_codey {
                return true;
            }
            let Some(agent) = session["agent"].as_str() else {
                return true;
            };
            if !is_agent_isolated(agent) {
                return true;
            }
            // Keep sessions that already recorded an isolated agent_home or flag.
            if session["agent_home"].as_str().is_some_and(|s| !s.is_empty()) {
                return true;
            }
            let base = agent_base(agent);
            if matches!(base.as_str(), "antigravity" | "omp") {
                let has_iso_flag = session["extra_args"]
                    .as_array()
                    .is_some_and(|args| {
                        args.iter().filter_map(Value::as_str).any(|a| {
                            a == "--app-data-dir"
                                || a.starts_with("--app-data-dir=")
                                || a == "--session-dir"
                                || a.starts_with("--session-dir=")
                        })
                    });
                if has_iso_flag {
                    return true;
                }
            }
            false
        });
        if sessions.len() != before {
            agl::config::write_private(sessions_path, &serde_json::to_vec_pretty(&sessions)?)?;
        }
    }
    if let Some(parent) = marker_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(marker_path, b"1\n");
    Ok(())
}

/// The SDK's private helper modes execute with this product's own macOS
/// privacy grants. All three launches (including the re-exec) have the
/// same Codey executable as parent. A configurable data directory is
/// useful for isolation, but cannot establish the caller's code identity.
pub fn helper_from_args() -> Option<i32> {
    #[cfg(target_os = "macos")]
    if std::env::args_os().nth(1).is_some_and(|arg| {
        arg == agl::app::HOLD_ARG || arg == "__held" || arg == agl::computer::HELPER_ARG
    }) && !codey_parent() {
        eprintln!("codey: only the Codey service can start this helper");
        return Some(126);
    }
    agl::app::hold_from_args()
}

#[cfg(target_os = "macos")]
pub(super) fn codey_parent() -> bool {
    use std::os::unix::ffi::OsStringExt;
    let mut path = vec![0; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: proc_pidpath receives a writable buffer of the indicated length.
    let size = unsafe { libc::proc_pidpath(libc::getppid(), path.as_mut_ptr().cast(), path.len() as u32) };
    if size <= 0 {
        return false;
    }
    path.truncate(size as usize);
    let parent = PathBuf::from(std::ffi::OsString::from_vec(path)).canonicalize();
    let this = std::env::current_exe().and_then(|path| path.canonicalize());
    matches!((parent, this), (Ok(parent), Ok(this)) if parent == this)
}

