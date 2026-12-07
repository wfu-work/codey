//! Live subscription quota and rate-limit fetchers with local caching.

use super::*;

// ---- Live Limits Cache & Fetchers -------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct CachedProviderLimits {
    fetched_at: i64,
    #[serde(default)]
    retry_after: Option<i64>,
    limits: Option<ProviderLimits>,
}

pub(super) fn limits_cache_path() -> PathBuf {
    crate::paths::home().join("usage-limits-cache.json")
}

pub(super) fn load_limits_cache() -> HashMap<String, CachedProviderLimits> {
    std::fs::read(limits_cache_path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub(super) fn save_limits_cache(cache: &HashMap<String, CachedProviderLimits>) {
    let path = limits_cache_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(bytes) = serde_json::to_vec(cache) {
        let _ = std::fs::write(path, bytes);
    }
}

pub(super) fn limits_cache_mem() -> &'static Mutex<HashMap<String, CachedProviderLimits>> {
    static MEM: OnceLock<Mutex<HashMap<String, CachedProviderLimits>>> = OnceLock::new();
    MEM.get_or_init(|| Mutex::new(load_limits_cache()))
}

pub(super) fn cached_limits_for(agent: &str) -> Option<CachedProviderLimits> {
    limits_cache_mem().lock().ok()?.get(agent).cloned()
}

pub(super) fn store_cached_limits(agent: &str, entry: CachedProviderLimits) {
    if let Ok(mut guard) = limits_cache_mem().lock() {
        guard.insert(agent.to_string(), entry);
        save_limits_cache(&guard);
    }
}

pub(super) fn provider_limits_ttl(agent: &str) -> i64 {
    match agent {
        "claude" => 180,
        "antigravity" => 180,
        "gemini" => 180,
        "codex" => 120,
        "grok" => 90,
        _ => 120,
    }
}

pub(super) async fn fetch_provider_limits(
    agent: &str,
    codex_fallback: Option<Vec<LimitWindow>>,
    force: bool,
) -> ProviderLimits {
    if !matches!(agent, "codex" | "claude" | "antigravity" | "gemini" | "grok") {
        return ProviderLimits {
            agent: agent.to_string(),
            windows: Vec::new(),
            status: LimitStatus::Unsupported,
        };
    }

    let now = Utc::now().timestamp();
    let ttl = provider_limits_ttl(agent);
    let cached = cached_limits_for(agent);

    // Reuse cached limits when within TTL (on passive opens) or while inside a 429 cooldown.
    if let Some(ref c) = cached {
        let within_retry_after = c.retry_after.is_some_and(|until| now < until);
        let fresh_ok = !force && c.limits.is_some() && (now - c.fetched_at) < ttl;
        if fresh_ok || within_retry_after {
            if let Some(limits) = c.limits.clone() {
                return limits;
            }
            if within_retry_after {
                return ProviderLimits {
                    agent: agent.to_string(),
                    windows: Vec::new(),
                    status: LimitStatus::Unavailable(
                        "Quota API is temporarily rate-limited — try again shortly".into(),
                    ),
                };
            }
        }
    }

    let fetched = match agent {
        "codex" => fetch_codex_limits(codex_fallback).await,
        "claude" => fetch_claude_limits(cached.as_ref()).await,
        "antigravity" => fetch_antigravity_limits().await,
        "gemini" => fetch_gemini_limits().await,
        "grok" => fetch_grok_limits().await,
        _ => unreachable!(),
    };

    // Persist successful results; on transient errors preserve last known good limits.
    if matches!(fetched.status, LimitStatus::Ok) && !fetched.windows.is_empty() {
        store_cached_limits(
            agent,
            CachedProviderLimits {
                fetched_at: now,
                retry_after: None,
                limits: Some(fetched.clone()),
            },
        );
        return fetched;
    }

    if let Some(prev_ok) = cached.and_then(|c| c.limits) {
        return prev_ok;
    }
    fetched
}

pub(super) fn find_grok_binary() -> Option<PathBuf> {
    let cfg = agl::config::Config::load().unwrap_or_default();
    if let Some(def) = agl::agents::find_def(&cfg, "grok")
        && let Some(bin) = agl::agents::find_binary(&def)
    {
        return Some(bin);
    }
    let home = crate::paths::user_home();
    for rel in [".local/bin/grok", ".grok/bin/grok"] {
        let p = home.join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    agl::shellenv::which("grok")
}

async fn fetch_grok_limits() -> ProviderLimits {
    // 1. Try `grok usage --json` first when supported by the installed CLI / leader.
    if let Ok(windows) = fetch_grok_limits_cli().await
        && !windows.is_empty()
    {
        return ProviderLimits {
            agent: "grok".into(),
            windows,
            status: LimitStatus::Ok,
        };
    }

    // 2. Fall back to the latest billing credits config recorded in `~/.grok/logs/unified.jsonl`.
    let user_home = crate::paths::user_home();
    let agl_agents = agl::config::home().join("agents");
    let log_windows = tokio::task::spawn_blocking(move || read_grok_limits_from_logs(&user_home, &agl_agents))
        .await
        .ok()
        .flatten();
    if let Some(windows) = log_windows
        && !windows.is_empty()
    {
        return ProviderLimits {
            agent: "grok".into(),
            windows,
            status: LimitStatus::Ok,
        };
    }

    ProviderLimits {
        agent: "grok".into(),
        windows: Vec::new(),
        status: LimitStatus::Unavailable("Run Grok once or open /usage in Grok to sync quota".into()),
    }
}

async fn fetch_grok_limits_cli() -> Result<Vec<LimitWindow>, String> {
    let bin = find_grok_binary().ok_or_else(|| "grok CLI not found".to_string())?;
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(["usage", "--json"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = tokio::time::timeout(Duration::from_secs(6), cmd.output())
        .await
        .map_err(|_| "Timed out running grok usage".to_string())?
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("grok usage exited non-zero".into());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let body: Value = serde_json::from_str(stdout.trim()).map_err(|e| e.to_string())?;
    Ok(parse_grok_billing_config(&body))
}

pub(super) fn read_grok_limits_from_logs(user_home: &Path, agl_agents: &Path) -> Option<Vec<LimitWindow>> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    const MAX_TAIL_BYTES: u64 = 4 * 1024 * 1024;

    let mut best: Option<(i64, Vec<LimitWindow>)> = None;
    for home in grok_homes(user_home, agl_agents) {
        let log_path = home.join("logs").join("unified.jsonl");
        let Ok(mut file) = File::open(&log_path) else {
            continue;
        };
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if len > MAX_TAIL_BYTES {
            let _ = file.seek(SeekFrom::Start(len - MAX_TAIL_BYTES));
        }
        let mut buf = String::new();
        if file.read_to_string(&mut buf).is_err() {
            continue;
        }
        for line in buf.lines().rev() {
            if !line.contains("billing: fetched credits config") {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let ts = parse_iso_timestamp(v.get("ts")).unwrap_or(0);
            let cfg = &v["ctx"]["config"];
            let windows = parse_grok_billing_config(cfg);
            if !windows.is_empty() && best.as_ref().is_none_or(|(prev_ts, _)| ts >= *prev_ts) {
                best = Some((ts, windows));
            }
            break;
        }
    }
    best.map(|(_, w)| w)
}

pub(super) fn parse_grok_billing_config(cfg: &Value) -> Vec<LimitWindow> {
    let mut windows = Vec::new();
    let used = cfg["creditUsagePercent"]
        .as_f64()
        .or_else(|| cfg["usedPercent"].as_f64())
        .or_else(|| cfg["used_percent"].as_f64());
    let Some(used_pct) = used.map(|u| u.clamp(0.0, 100.0)) else {
        return windows;
    };
    let period = &cfg["currentPeriod"];
    let period_type = period["type"].as_str().unwrap_or("");
    let (label, default_secs) = match period_type {
        "USAGE_PERIOD_TYPE_WEEKLY" => ("Weekly", Some(7 * 86400u64)),
        "USAGE_PERIOD_TYPE_MONTHLY" => ("Monthly", Some(30 * 86400u64)),
        "USAGE_PERIOD_TYPE_DAILY" => ("Daily", Some(86400u64)),
        _ => ("Weekly", Some(7 * 86400u64)),
    };
    let start_ts = parse_iso_timestamp(period.get("start").or_else(|| cfg.get("billingPeriodStart")));
    let end_ts = parse_iso_timestamp(period.get("end").or_else(|| cfg.get("billingPeriodEnd")))
        .filter(|&ts| ts > 0);
    let window_secs = start_ts
        .zip(end_ts)
        .and_then(|(s, e)| (e > s).then_some((e - s) as u64))
        .or(default_secs);
    let extra = cfg["prepaidBalance"]["val"]
        .as_f64()
        .filter(|&v| v > 0.0)
        .map(format_usd);
    windows.push(LimitWindow {
        label: label.to_string(),
        remaining_pct: (100.0 - used_pct).clamp(0.0, 100.0),
        used_pct,
        resets_at: end_ts,
        window_secs,
        extra,
    });
    windows
}

pub(super) fn find_antigravity_binary() -> Option<PathBuf> {
    let cfg = agl::config::Config::load().unwrap_or_default();
    if let Some(def) = agl::agents::find_def(&cfg, "antigravity")
        && let Some(bin) = agl::agents::find_binary(&def)
    {
        return Some(bin);
    }
    let home = crate::paths::user_home();
    for rel in [
        ".local/bin/agy",
        ".gemini/antigravity-cli/bin/agy",
        ".gemini/antigravity/bin/agy",
        ".antigravity/bin/agy",
    ] {
        let p = home.join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    agl::shellenv::which("agy")
}

async fn fetch_antigravity_limits() -> ProviderLimits {
    match fetch_antigravity_limits_cli().await {
        Ok(windows) if !windows.is_empty() => ProviderLimits {
            agent: "antigravity".into(),
            windows,
            status: LimitStatus::Ok,
        },
        Ok(_) => ProviderLimits {
            agent: "antigravity".into(),
            windows: Vec::new(),
            status: LimitStatus::Unavailable("No active Antigravity quota buckets".into()),
        },
        Err(err) => ProviderLimits {
            agent: "antigravity".into(),
            windows: Vec::new(),
            status: LimitStatus::Unavailable(err),
        },
    }
}

async fn fetch_antigravity_limits_cli() -> Result<Vec<LimitWindow>, String> {
    let bin = find_antigravity_binary()
        .ok_or_else(|| "Antigravity CLI (agy) not found".to_string())?;
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(["usage", "--json"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .map_err(|_| "Timed out running agy usage".to_string())?
        .map_err(|e| format!("Failed to run agy usage: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let first = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("agy usage failed");
        return Err(first.trim().to_string());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let body: Value = serde_json::from_str(stdout.trim())
        .or_else(|_| {
            // If any non-JSON preamble was printed, parse the last JSON line.
            stdout
                .lines()
                .rev()
                .find(|l| l.trim_start().starts_with('{'))
                .ok_or_else(|| "Empty response from agy usage".to_string())
                .and_then(|l| serde_json::from_str(l).map_err(|e| e.to_string()))
        })
        .map_err(|e| format!("Invalid JSON from agy usage: {e}"))?;
    Ok(parse_antigravity_usage_json(&body))
}

pub(super) fn parse_antigravity_usage_json(body: &Value) -> Vec<LimitWindow> {
    let mut windows = Vec::new();
    let Some(groups) = body["command"]["data"]["groups"].as_array() else {
        return windows;
    };
    for group in groups {
        let raw_group = group["name"].as_str().unwrap_or("");
        let short_group = raw_group
            .trim()
            .strip_suffix(" Models")
            .or_else(|| raw_group.trim().strip_suffix(" models"))
            .unwrap_or(raw_group.trim())
            .replace(" and ", " & ");
        let Some(buckets) = group["buckets"].as_array() else {
            continue;
        };
        for bucket in buckets {
            let Some(frac) = bucket["remaining_fraction"].as_f64() else {
                continue;
            };
            let remaining_pct = (frac * 100.0).clamp(0.0, 100.0);
            let win_key = bucket["window"].as_str().unwrap_or("");
            let (win_label, window_secs) = match win_key {
                "weekly" => ("Weekly", Some(7 * 86400u64)),
                "5h" => ("5h", Some(5 * 3600u64)),
                other if !other.is_empty() => (other, None),
                _ => (bucket["name"].as_str().unwrap_or("Quota"), None),
            };
            let label = if short_group.is_empty() {
                win_label.to_string()
            } else {
                format!("{win_label} · {short_group}")
            };
            // `1970-01-01T00:00:00Z` (ts == 0) indicates full / unused quota with no active timer.
            let resets_at = parse_iso_timestamp(bucket.get("reset_time")).filter(|&ts| ts > 0);
            windows.push(LimitWindow {
                label,
                remaining_pct,
                used_pct: (100.0 - remaining_pct).clamp(0.0, 100.0),
                resets_at,
                window_secs,
                extra: None,
            });
        }
    }
    windows
}

async fn fetch_codex_limits(fallback: Option<Vec<LimitWindow>>) -> ProviderLimits {
    match fetch_codex_limits_api().await {
        Ok(windows) if !windows.is_empty() => ProviderLimits {
            agent: "codex".into(),
            windows,
            status: LimitStatus::Ok,
        },
        Ok(_) => {
            if let Some(fb) = fallback.filter(|w| !w.is_empty()) {
                ProviderLimits { agent: "codex".into(), windows: fb, status: LimitStatus::Ok }
            } else {
                ProviderLimits {
                    agent: "codex".into(),
                    windows: Vec::new(),
                    status: LimitStatus::Unavailable("No active Codex rate-limit window".into()),
                }
            }
        }
        Err(err) => {
            if let Some(fb) = fallback.filter(|w| !w.is_empty()) {
                ProviderLimits { agent: "codex".into(), windows: fb, status: LimitStatus::Ok }
            } else {
                ProviderLimits {
                    agent: "codex".into(),
                    windows: Vec::new(),
                    status: LimitStatus::Unavailable(err),
                }
            }
        }
    }
}

pub(super) fn read_codex_auth() -> Option<(String, Option<String>)> {
    let user_home = crate::paths::user_home();
    let mut candidates = Vec::new();
    if let Some(custom) = crate::agl_bridge::original_agent_env("CODEX_HOME") {
        candidates.push(PathBuf::from(custom).join("auth.json"));
    }
    candidates.push(user_home.join(".codex").join("auth.json"));
    candidates.push(agl::config::home().join("agents").join("codex").join("auth.json"));

    for path in candidates {
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else { continue };
        if let Some(token) = v["tokens"]["access_token"].as_str().filter(|s| !s.is_empty()) {
            let account_id = v["tokens"]["account_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            return Some((token.to_string(), account_id));
        }
    }
    None
}

async fn fetch_codex_limits_api() -> Result<Vec<LimitWindow>, String> {
    let Some((token, account_id)) = read_codex_auth() else {
        return Err("Sign in to Codex with ChatGPT to view live limits".into());
    };
    let client = reqwest::Client::builder()
        .timeout(LIMIT_HTTP_TIMEOUT)
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = client
        .get("https://chatgpt.com/backend-api/wham/usage")
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json")
        .header("User-Agent", "codex-cli");
    if let Some(id) = account_id {
        req = req.header("ChatGPT-Account-Id", id);
    }
    let resp = req.send().await.map_err(|e| format!("Network error: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Codex usage API returned HTTP {}", resp.status().as_u16()));
    }
    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    Ok(parse_codex_api_usage(&body))
}

/// Format Codex's `credits` object (`{ unlimited, balance }`) into a clean
/// human-readable number without trailing zeros (e.g. `"62500.0000000000"` -> `"62,500"`).
pub(super) fn format_credit_balance(credits: &Value) -> Option<String> {
    let obj = credits.as_object()?;
    if obj.get("unlimited").and_then(Value::as_bool) == Some(true) {
        return Some("∞".to_string());
    }
    let val = obj.get("balance").and_then(|b| {
        b.as_f64()
            .or_else(|| b.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
    })?;
    if !val.is_finite() || val <= 0.0 {
        return None;
    }
    if (val - val.round()).abs() < 1e-6 {
        Some(format_with_commas(val.round() as u64))
    } else {
        let s = format!("{val:.2}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        Some(trimmed.to_string())
    }
}

pub(super) fn parse_codex_api_usage(body: &Value) -> Vec<LimitWindow> {
    let mut windows = Vec::new();
    let credits_label = body.get("credits").and_then(format_credit_balance);

    let push_window = |windows: &mut Vec<LimitWindow>, w: &Value, prefix: Option<&str>, attach_credits: bool| {
        if !w.is_object() {
            return;
        }
        let Some(used) = w["used_percent"].as_f64() else { return };
        let used_pct = used.clamp(0.0, 100.0);
        let window_secs = w["limit_window_seconds"].as_u64();
        let base_label = match window_secs {
            Some(s) if s >= 6 * 86400 => "Weekly",
            Some(s) if s <= 12 * 3600 => "Session",
            _ => "Quota",
        };
        let label = match prefix {
            Some(p) if !p.is_empty() => format!("{base_label} · {p}"),
            _ => base_label.to_string(),
        };
        let resets_at = w["reset_at"].as_i64().or_else(|| {
            w["reset_after_seconds"]
                .as_i64()
                .map(|s| Utc::now().timestamp() + s)
        });
        windows.push(LimitWindow {
            label,
            remaining_pct: (100.0 - used_pct).clamp(0.0, 100.0),
            used_pct,
            resets_at,
            window_secs,
            extra: if attach_credits { credits_label.clone() } else { None },
        });
    };

    if let Some(rl) = body.get("rate_limit").filter(|r| r.is_object()) {
        let has_secondary = rl.get("secondary_window").is_some_and(|w| w.is_object());
        push_window(&mut windows, &rl["primary_window"], None, !has_secondary);
        push_window(&mut windows, &rl["secondary_window"], None, true);
    }

    if let Some(extra) = body.get("additional_rate_limits").and_then(Value::as_array) {
        for item in extra {
            let name = item["limit_name"].as_str().unwrap_or("");
            if let Some(rl) = item.get("rate_limit").filter(|r| r.is_object()) {
                push_window(&mut windows, &rl["primary_window"], Some(name), false);
                push_window(&mut windows, &rl["secondary_window"], Some(name), false);
            }
        }
    }

    windows
}

async fn fetch_claude_limits(cached: Option<&CachedProviderLimits>) -> ProviderLimits {
    let now = Utc::now().timestamp();
    match fetch_claude_limits_api().await {
        Ok(windows) if !windows.is_empty() => ProviderLimits {
            agent: "claude".into(),
            windows,
            status: LimitStatus::Ok,
        },
        Ok(_) => ProviderLimits {
            agent: "claude".into(),
            windows: Vec::new(),
            status: LimitStatus::Unavailable("No active Claude rate-limit window".into()),
        },
        Err(ClaudeFetchError::RateLimited(retry_secs)) => {
            let prev_limits = cached.and_then(|c| c.limits.clone());
            store_cached_limits(
                "claude",
                CachedProviderLimits {
                    fetched_at: now,
                    retry_after: Some(now + retry_secs.clamp(30, 300)),
                    limits: prev_limits.clone(),
                },
            );
            if let Some(limits) = prev_limits {
                return limits;
            }
            ProviderLimits {
                agent: "claude".into(),
                windows: Vec::new(),
                status: LimitStatus::Unavailable(
                    "Claude quota API is temporarily rate-limited — try again shortly".into(),
                ),
            }
        }
        Err(ClaudeFetchError::Other(err)) => ProviderLimits {
            agent: "claude".into(),
            windows: Vec::new(),
            status: LimitStatus::Unavailable(err),
        },
    }
}

pub(super) enum ClaudeFetchError {
    RateLimited(i64),
    Other(String),
}

pub(super) fn read_claude_oauth_token() -> Option<String> {
    // Extract `(access_token, expires_at_ms)` from a Claude credentials JSON blob.
    let parse_json = |text: &str| -> Option<(String, i64)> {
        let v: Value = serde_json::from_str(text.trim()).ok()?;
        let token = v["claudeAiOauth"]["accessToken"]
            .as_str()
            .or_else(|| v["accessToken"].as_str())
            .filter(|s| !s.is_empty())?
            .to_owned();
        let expires_at = v["claudeAiOauth"]["expiresAt"]
            .as_i64()
            .or_else(|| v["expiresAt"].as_i64())
            .unwrap_or(0);
        Some((token, expires_at))
    };

    let mut candidates: Vec<(String, i64, bool)> = Vec::new();

    // On macOS, Claude Code keeps its active refreshed token in the Keychain;
    // collect it alongside file-backed credentials so we always pick the freshest token
    // (avoiding stale `~/.claude/.credentials.json` files left from older versions).
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = crate::command("security")
            .args(["find-generic-password", "-s", "Claude Code-credentials", "-w"])
            .output()
            && out.status.success()
            && let Ok(text) = String::from_utf8(out.stdout)
            && let Some((token, exp)) = parse_json(&text)
        {
            candidates.push((token, exp, true));
        }
    }

    let user_home = crate::paths::user_home();
    let mut paths = Vec::new();
    if let Some(custom) = crate::agl_bridge::original_agent_env("CLAUDE_CONFIG_DIR") {
        paths.push(PathBuf::from(custom).join(".credentials.json"));
    }
    paths.push(user_home.join(".claude").join(".credentials.json"));
    paths.push(agl::config::home().join("agents").join("claude").join(".credentials.json"));
    for path in paths {
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Some((token, exp)) = parse_json(&text)
        {
            candidates.push((token, exp, false));
        }
    }

    // Pick the candidate with the newest `expiresAt`, preferring Keychain on ties.
    candidates
        .into_iter()
        .max_by_key(|(_, exp, is_keychain)| (*exp, *is_keychain))
        .map(|(token, _, _)| token)
}

async fn fetch_claude_limits_api() -> Result<Vec<LimitWindow>, ClaudeFetchError> {
    let token = tokio::task::spawn_blocking(read_claude_oauth_token)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| {
            ClaudeFetchError::Other(
                "Sign in to Claude Code with Claude.ai to view live limits".to_string(),
            )
        })?;

    let client = reqwest::Client::builder()
        .timeout(LIMIT_HTTP_TIMEOUT)
        .build()
        .map_err(|e| ClaudeFetchError::Other(e.to_string()))?;
    let resp = client
        .get("https://api.anthropic.com/api/oauth/usage")
        .header("Authorization", format!("Bearer {token}"))
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| ClaudeFetchError::Other(format!("Network error: {e}")))?;
    if resp.status().as_u16() == 429 {
        let retry_secs = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(60);
        return Err(ClaudeFetchError::RateLimited(retry_secs));
    }
    if !resp.status().is_success() {
        return Err(ClaudeFetchError::Other(format!(
            "Claude usage API returned HTTP {}",
            resp.status().as_u16()
        )));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| ClaudeFetchError::Other(e.to_string()))?;
    Ok(parse_claude_api_usage(&body))
}

pub(super) fn parse_claude_api_usage(body: &Value) -> Vec<LimitWindow> {
    let mut windows = Vec::new();
    let parse_bucket = |obj: &Value, label: String, window_secs: u64| -> Option<LimitWindow> {
        let used = obj["utilization"].as_f64()?.clamp(0.0, 100.0);
        let resets_at = parse_iso_timestamp(obj.get("resets_at"));
        Some(LimitWindow {
            label,
            remaining_pct: (100.0 - used).clamp(0.0, 100.0),
            used_pct: used,
            resets_at,
            window_secs: Some(window_secs),
            extra: None,
        })
    };

    if let Some(w) = parse_bucket(&body["five_hour"], "Session".into(), 5 * 3600) {
        windows.push(w);
    }
    if let Some(w) = parse_bucket(&body["seven_day"], "Weekly".into(), 7 * 86400) {
        windows.push(w);
    }
    if let Some(map) = body.as_object() {
        let mut extras: BTreeMap<String, &Value> = BTreeMap::new();
        for (k, v) in map {
            if let Some(suffix) = k.strip_prefix("seven_day_")
                && v.is_object()
                && v["utilization"].is_number()
            {
                extras.insert(suffix.to_string(), v);
            }
        }
        for (suffix, v) in extras {
            let pretty = suffix
                .split('_')
                .map(|part| {
                    let mut chars = part.chars();
                    match chars.next() {
                        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            if let Some(w) = parse_bucket(v, format!("Weekly · {pretty}"), 7 * 86400) {
                windows.push(w);
            }
        }
    }
    if let Some(extra) = body.get("extra_usage").filter(|e| e["is_enabled"].as_bool() == Some(true))
        && let Some(used) = extra["utilization"].as_f64()
    {
        let used_pct = used.clamp(0.0, 100.0);
        let detail = extra["used_credits"]
            .as_f64()
            .zip(extra["monthly_limit"].as_f64())
            .map(|(u, l)| format!("${:.2} / ${:.0}", u / 100.0, l / 100.0));
        windows.push(LimitWindow {
            label: "Extra usage".into(),
            remaining_pct: (100.0 - used_pct).clamp(0.0, 100.0),
            used_pct,
            resets_at: None,
            window_secs: None,
            extra: detail,
        });
    }
    windows
}

async fn fetch_gemini_limits() -> ProviderLimits {
    match fetch_gemini_limits_api().await {
        Ok(windows) if !windows.is_empty() => ProviderLimits {
            agent: "gemini".into(),
            windows,
            status: LimitStatus::Ok,
        },
        Ok(_) => ProviderLimits {
            agent: "gemini".into(),
            windows: Vec::new(),
            status: LimitStatus::Unavailable("No active Gemini quota buckets".into()),
        },
        Err(err) => ProviderLimits {
            agent: "gemini".into(),
            windows: Vec::new(),
            status: LimitStatus::Unavailable(err),
        },
    }
}

async fn fetch_gemini_limits_api() -> Result<Vec<LimitWindow>, String> {
    let creds_path = crate::paths::user_home().join(".gemini").join("oauth_creds.json");
    let bytes = std::fs::read(&creds_path)
        .map_err(|_| "Sign in to Gemini CLI with Google OAuth to view live limits".to_string())?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let token = v["access_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "No Gemini OAuth token found".to_string())?;

    let client = reqwest::Client::builder()
        .timeout(LIMIT_HTTP_TIMEOUT)
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post("https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .await
        .map_err(|e| format!("Network error: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Gemini quota API returned HTTP {}", resp.status().as_u16()));
    }
    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    let mut by_model: BTreeMap<String, LimitWindow> = BTreeMap::new();
    if let Some(buckets) = body["buckets"].as_array() {
        for b in buckets {
            let Some(frac) = b["remainingFraction"].as_f64() else { continue };
            let remaining_pct = (frac * 100.0).clamp(0.0, 100.0);
            let model_id = b["modelId"].as_str().unwrap_or("Daily");
            let resets_at = parse_iso_timestamp(b.get("resetTime"));
            by_model
                .entry(model_id.to_string())
                .and_modify(|existing| {
                    if remaining_pct < existing.remaining_pct {
                        existing.remaining_pct = remaining_pct;
                        existing.used_pct = 100.0 - remaining_pct;
                        existing.resets_at = resets_at;
                    }
                })
                .or_insert(LimitWindow {
                    label: format!("Daily · {model_id}"),
                    remaining_pct,
                    used_pct: (100.0 - remaining_pct).clamp(0.0, 100.0),
                    resets_at,
                    window_secs: Some(86400),
                    extra: None,
                });
        }
    }
    Ok(by_model.into_values().collect())
}

