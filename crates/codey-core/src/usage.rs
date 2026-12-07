//! Agent usage (tokens, estimated API cost) and live quota limits.
//!
//! Data is collected per machine so both local and remote devices can report
//! their own enabled agents' activity:
//! - Native session logs for Codex, Claude Code, Antigravity, Gemini CLI,
//!   OpenCode, and Pi (scanning both the user's home and agl's isolated agent
//!   directories under `$AGL_HOME/agents/<agent>`).
//! - Codey's own thread `TurnUsage` records as a fallback for any enabled
//!   agent without native log events (custom agents, Cursor, Kimi, etc.).
//! - Live subscription quota / rate-limit windows for Codex (ChatGPT backend
//!   API with local rollout JSONL fallback), Claude Code (Anthropic OAuth
//!   usage API), and Gemini CLI (Cloud Code Assist quota API).

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::File,
    io::{BufRead as _, BufReader},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, UNIX_EPOCH},
};

use chrono::{DateTime, Datelike as _, Local, TimeZone as _, Timelike as _, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::threads::{ChatItem, Thread};

/// Maximum age of files scanned when collecting usage (90 days + 1 day buffer).
const MAX_SCAN_AGE_SECS: i64 = 91 * 24 * 60 * 60;
const LIMIT_HTTP_TIMEOUT: Duration = Duration::from_secs(8);

/// Time window shown in the Cost and Tokens views.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UsageRange {
    #[default]
    Past24h,
    Days7,
    Days30,
    Days90,
}

impl UsageRange {
    pub const ALL: [UsageRange; 4] = [
        UsageRange::Past24h,
        UsageRange::Days7,
        UsageRange::Days30,
        UsageRange::Days90,
    ];

    pub fn label(self) -> &'static str {
        match self {
            UsageRange::Past24h => "Past 24h",
            UsageRange::Days7 => "7 days",
            UsageRange::Days30 => "30 days",
            UsageRange::Days90 => "90 days",
        }
    }

    pub fn is_hourly(self) -> bool {
        matches!(self, UsageRange::Past24h)
    }

    pub fn days(self) -> i64 {
        match self {
            UsageRange::Past24h => 1,
            UsageRange::Days7 => 7,
            UsageRange::Days30 => 30,
            UsageRange::Days90 => 90,
        }
    }
}

/// One model turn / API request with token counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageEvent {
    /// Unix timestamp in seconds.
    pub timestamp: i64,
    /// Canonical agent id (`codex`, `claude`, `antigravity`, `gemini`, ...).
    pub agent: String,
    /// Model id reported by the agent (or `"unknown"`).
    pub model: String,
    /// Native session or thread identifier for session counting.
    pub session_id: String,
    /// Input tokens billed at full rate (excluding cache read & write).
    pub uncached_input: u64,
    /// Input tokens read from prompt cache.
    pub cache_read: u64,
    /// Input tokens written to prompt cache.
    pub cache_write: u64,
    /// Output (and reasoning/thinking) tokens.
    pub output: u64,
}

impl UsageEvent {
    pub fn total_tokens(&self) -> u64 {
        self.uncached_input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
            .saturating_add(self.output)
    }
}

/// One quota / rate-limit window for a provider (e.g. Session 5h, Weekly 7d).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LimitWindow {
    /// Human-readable label (`Session`, `Weekly`, `Weekly · Sonnet`, ...).
    pub label: String,
    /// Percentage remaining (`0.0..=100.0`).
    pub remaining_pct: f64,
    /// Percentage used (`0.0..=100.0`).
    pub used_pct: f64,
    /// Unix timestamp (seconds) when the window resets, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<i64>,
    /// Length of the rolling/fixed quota window in seconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_secs: Option<u64>,
    /// Optional trailing detail (such as credit balance or extra usage).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<String>,
}

impl LimitWindow {
    /// Expected remaining percentage (`0.0..=100.0`) under uniform usage
    /// across the window, used to draw the pace marker tick.
    pub fn expected_remaining_pct(&self, now: i64) -> Option<f64> {
        let resets_at = self.resets_at?;
        let window = self.window_secs? as f64;
        if window <= 0.0 {
            return None;
        }
        let secs_left = (resets_at - now).max(0) as f64;
        Some(((secs_left / window) * 100.0).clamp(0.0, 100.0))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LimitStatus {
    Ok,
    Unavailable(String),
    Unsupported,
}

/// Live quota / rate-limit state for one agent on one device.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProviderLimits {
    pub agent: String,
    pub windows: Vec<LimitWindow>,
    pub status: LimitStatus,
}

/// Complete usage & limits payload collected on one device.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DeviceUsageSnapshot {
    /// `None` for the local device, `Some(device_id)` for a remote device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub device_name: String,
    pub events: Vec<UsageEvent>,
    pub limits: Vec<ProviderLimits>,
    pub collected_at: i64,
}


mod pricing;
mod aggregate;
mod scanners;
mod limits;
#[cfg(test)]
mod tests;

pub use pricing::*;
pub use aggregate::*;
use scanners::*;
use limits::*;

// ---- Formatting Helpers -----------------------------------------------------

pub fn format_usd(amount: f64) -> String {
    if !amount.is_finite() || amount <= 0.0 {
        return "$0.00".into();
    }
    if amount >= 1000.0 {
        // Comma-separated thousands: $1,234.56
        let whole = amount.floor() as u64;
        let cents = ((amount - whole as f64) * 100.0).round() as u64;
        let (whole, cents) = if cents >= 100 { (whole + 1, 0) } else { (whole, cents) };
        format!("${}.{:02}", format_with_commas(whole), cents)
    } else if amount >= 0.01 {
        format!("${amount:.2}")
    } else if amount >= 0.001 {
        format!("${amount:.3}")
    } else {
        "<$0.01".into()
    }
}

fn format_with_commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Compact token count matching the dashboard style: 950, 18.4k, 18.4M, 443M, 1.2B.
pub fn format_tokens_compact(n: u64) -> String {
    let fmt = |v: f64, unit: &str| {
        let s = if v < 10.0 {
            format!("{v:.2}")
        } else if v < 100.0 {
            format!("{v:.1}")
        } else {
            format!("{v:.0}")
        };
        let s = s.trim_end_matches('0').trim_end_matches('.');
        format!("{s}{unit}")
    };
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => fmt(n as f64 / 1_000.0, "K"),
        1_000_000..1_000_000_000 => fmt(n as f64 / 1_000_000.0, "M"),
        _ => fmt(n as f64 / 1_000_000_000.0, "B"),
    }
}

pub fn format_pct(pct: f64) -> String {
    if !pct.is_finite() || pct <= 0.0 {
        return "0%".into();
    }
    if pct < 0.1 {
        "<0.1%".into()
    } else if pct >= 99.95 {
        "100%".into()
    } else {
        format!("{pct:.1}%")
    }
}

pub fn format_reset_countdown(resets_at: Option<i64>, now: i64) -> String {
    let Some(ts) = resets_at else {
        return String::new();
    };
    let diff = ts - now;
    if diff <= 60 {
        return "resets now".into();
    }
    let days = diff / 86400;
    let hours = (diff % 86400) / 3600;
    let mins = (diff % 3600) / 60;
    if days > 0 {
        if hours > 0 {
            format!("{days}d {hours}h")
        } else {
            format!("{days}d")
        }
    } else if hours > 0 {
        if mins > 0 {
            format!("{hours}h {mins}m")
        } else {
            format!("{hours}h")
        }
    } else {
        format!("{mins}m")
    }
}

// ---- Local Collection Entry Point -------------------------------------------

/// Collect local usage events and live quota limits for `enabled_agents`.
/// `fallback_threads` are this device's Codey threads (used for agents
/// without native log parsers, or if native logs yielded no events).
/// When `force_limits` is false, recently cached live quota snapshots are
/// reused to avoid tripping strict upstream rate limits.
pub async fn collect_local_snapshot_with_options(
    enabled_agents: Vec<String>,
    fallback_threads: Vec<Thread>,
    force_limits: bool,
) -> DeviceUsageSnapshot {
    let now = Utc::now().timestamp();
    let cutoff = now - MAX_SCAN_AGE_SECS;

    let mut canonical_enabled: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for a in &enabled_agents {
        let base = canonical_agent_id(a);
        if seen.insert(base.clone()) {
            canonical_enabled.push(base);
        }
    }

    let enabled_for_scan = canonical_enabled.clone();
    let (events, codex_fallback_limits) = tokio::task::spawn_blocking(move || {
        scan_local_logs(&enabled_for_scan, &fallback_threads, cutoff)
    })
    .await
    .unwrap_or_default();

    // Fetch live limits concurrently for each enabled agent.
    let mut futs = Vec::new();
    for agent in canonical_enabled {
        let codex_fb = if agent == "codex" {
            codex_fallback_limits.clone()
        } else {
            None
        };
        futs.push(async move { fetch_provider_limits(&agent, codex_fb, force_limits).await });
    }
    let limits = futures::future::join_all(futs).await;

    DeviceUsageSnapshot {
        device_id: None,
        device_name: crate::remote::this_name(),
        events,
        limits,
        collected_at: Utc::now().timestamp(),
    }
}

/// Build a fallback snapshot for a remote device purely from mirrored Codey threads
/// (used when a remote device runs an older `codey serve` without `usage.snapshot`).
pub fn snapshot_from_threads(
    device_id: Option<String>,
    device_name: String,
    threads: &[Thread],
) -> DeviceUsageSnapshot {
    let now = Utc::now().timestamp();
    let cutoff = now - MAX_SCAN_AGE_SECS;
    let events = collect_thread_events(threads, None, cutoff);
    DeviceUsageSnapshot {
        device_id,
        device_name,
        events,
        limits: Vec::new(),
        collected_at: now,
    }
}

/// Load the last persisted usage & limits snapshots from disk so the Usage
/// panel renders immediately on open (stale-while-revalidate).
pub fn load_cached_snapshots() -> Vec<DeviceUsageSnapshot> {
    let path = crate::paths::home().join("usage-snapshot-cache.json");
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Persist the latest usage & limits snapshots to disk for instant next open.
pub fn save_cached_snapshots(snapshots: &[DeviceUsageSnapshot]) {
    let path = crate::paths::home().join("usage-snapshot-cache.json");
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(bytes) = serde_json::to_vec(snapshots) {
        let _ = std::fs::write(path, bytes);
    }
}

