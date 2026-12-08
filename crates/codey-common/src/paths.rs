//! Where Codey keeps its data: `~/.codey` for releases and
//! `~/.codey-dev` for debug builds. `$CODEY_HOME` overrides either.

use std::path::PathBuf;

pub const DEFAULT_SERVER_CDN: &str = "https://cdn.codeany.ai";
pub const DEFAULT_SITE_URL: &str = "http://127.0.0.1:8080";

pub fn server_cdn() -> String {
    std::env::var("CODEY_CDN")
        .ok()
        .filter(|url| !url.is_empty())
        .or_else(configured_site_url)
        .unwrap_or_else(|| DEFAULT_SERVER_CDN.into())
}

/// File storing the user's configured self-hosted `codey-server` base URL.
pub fn site_url_path() -> PathBuf {
    home().join("server_url")
}

/// Returns the explicitly configured self-hosted server URL (env `CODEY_SITE_URL`
/// takes precedence over the persisted `server_url` file).
pub fn configured_site_url() -> Option<String> {
    if let Ok(url) = std::env::var("CODEY_SITE_URL") {
        let trimmed = url.trim().trim_end_matches('/').to_string();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    let raw = std::fs::read_to_string(site_url_path()).ok()?;
    let trimmed = raw.trim().trim_end_matches('/').to_string();
    if trimmed.is_empty() { None } else { Some(trimmed) }
}

/// Effective `codey-server` base URL used for `/connect/codey`, `/api/nex/exchange`,
/// and remote installer scripts.
pub fn site_url() -> String {
    configured_site_url().unwrap_or_else(|| DEFAULT_SITE_URL.into())
}

/// Persists (or clears when `None`/empty) the self-hosted `codey-server` base URL.
pub fn save_site_url(raw: Option<&str>) -> anyhow::Result<Option<String>> {
    let path = site_url_path();
    let trimmed = raw.map(|s| s.trim().trim_end_matches('/')).unwrap_or("");
    if trimmed.is_empty() {
        let _ = std::fs::remove_file(&path);
        return Ok(None);
    }
    let parsed = url::Url::parse(trimmed)?;
    anyhow::ensure!(
        matches!(parsed.scheme(), "http" | "https") && parsed.host().is_some(),
        "server URL must start with http:// or https://"
    );
    let normalized = parsed.as_str().trim_end_matches('/').to_string();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, format!("{normalized}\n"))?;
    Ok(Some(normalized))
}

/// Detects a normalized OS key (`macos`, `windows`, `ubuntu`, `debian`, `arch`, `linux`)
/// reported to `codey-server` so the console renders authentic OS icons.
pub fn detect_os() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "macos"
    }
    #[cfg(target_os = "windows")]
    {
        "windows"
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(release) = std::fs::read_to_string("/etc/os-release") {
            let lower = release.to_lowercase();
            if lower.contains("id=ubuntu") || lower.contains("id=\"ubuntu\"") {
                return "ubuntu";
            }
            if lower.contains("id=debian") || lower.contains("id=\"debian\"") {
                return "debian";
            }
            if lower.contains("id=arch") || lower.contains("id=\"arch\"") {
                return "arch";
            }
        }
        "linux"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        "linux"
    }
}

pub fn home() -> PathBuf {
    if let Some(dir) = std::env::var_os("CODEY_HOME") {
        return PathBuf::from(dir);
    }
    let directory = if cfg!(debug_assertions) {
        ".codey-dev"
    } else {
        ".codey"
    };
    user_home().join(directory)
}

pub fn database() -> PathBuf {
    home().join("codey.db")
}

pub fn images() -> PathBuf {
    home().join("images")
}

/// The working folder of a thread that has no project.
pub fn thread_dir(id: u64) -> PathBuf {
    home().join("threads").join(id.to_string())
}

/// Everything of bot `id`'s: its `profile` (who it is and what it
/// remembers, the part to export), its `transcripts` and its `workspace`.
pub fn bot_dir(id: &str) -> PathBuf {
    home().join("bots").join(id)
}

/// Who bot `id` is: `IDENTITY.md`, `SOUL.md` and `MEMORY.md`.
pub fn bot_profile_dir(id: &str) -> PathBuf {
    bot_dir(id).join("profile")
}

/// Everything of group `id`'s: its `profile` (who is in it, its rules and
/// what it remembers) and its `workspace`.
pub fn group_dir(id: &str) -> PathBuf {
    home().join("groups").join(id)
}

/// Who group `id` is: `IDENTITY.md`, `RULES.md` and `MEMORY.md`.
pub fn group_profile_dir(id: &str) -> PathBuf {
    group_dir(id).join("profile")
}

/// Where worktrees are checked out: `<worktree id>/<repository's folder>`,
/// one folder for each repository a worktree takes in.
pub fn worktrees() -> PathBuf {
    home().join("worktrees")
}

/// Where worktree `worktree` checks out `repo`.
pub fn worktree_checkout(worktree: &str, repo: &std::path::Path) -> PathBuf {
    worktrees().join(worktree).join(repo_folder(repo))
}

/// Where a thread's worktree of `repo` was checked out before worktrees
/// had ids, by the id of the thread that made it: those stay there.
pub fn worktree_dir(repo: &std::path::Path, id: u64) -> PathBuf {
    worktrees().join(repo_folder(repo)).join(id.to_string())
}

/// A repository's folder name, as worktrees are filed by.
fn repo_folder(repo: &std::path::Path) -> String {
    repo.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "repo".into())
}

/// The agent engine's state: its sessions, history and config.
pub fn agent_home() -> PathBuf {
    home().join("agent")
}

pub fn user_home() -> PathBuf {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default()
}
