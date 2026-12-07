//! Native session log scanners and incremental per-file parse cache.

use super::*;

// ---- Incremental Per-File Parse Cache ---------------------------------------

#[derive(Clone)]
pub(super) struct ParsedFileEntry {
    mtime_secs: i64,
    size: u64,
    events: Vec<UsageEvent>,
    codex_rl: Option<(i64, Vec<LimitWindow>)>,
}

pub(super) fn file_parse_cache() -> &'static Mutex<HashMap<PathBuf, ParsedFileEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, ParsedFileEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn file_stamp(path: &Path) -> Option<(i64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Some((mtime_secs, meta.len()))
}

/// Return cached parsed events for `path` if `(mtime, size)` is unchanged;
/// otherwise invoke `parse` and cache the result in memory.
pub(super) fn cached_parse_file<F>(
    path: &Path,
    cutoff: i64,
    parse: F,
) -> (Vec<UsageEvent>, Option<(i64, Vec<LimitWindow>)>)
where
    F: FnOnce(&Path) -> (Vec<UsageEvent>, Option<(i64, Vec<LimitWindow>)>),
{
    let Some((mtime_secs, size)) = file_stamp(path) else {
        return (Vec::new(), None);
    };
    if let Ok(guard) = file_parse_cache().lock()
        && let Some(entry) = guard.get(path)
        && entry.mtime_secs == mtime_secs
        && entry.size == size
    {
        let events = entry
            .events
            .iter()
            .filter(|e| e.timestamp >= cutoff)
            .cloned()
            .collect();
        return (events, entry.codex_rl.clone());
    }
    let (all_events, codex_rl) = parse(path);
    if let Ok(mut guard) = file_parse_cache().lock() {
        // Keep cache bounded if a machine accumulates huge numbers of files.
        if guard.len() > 8_000 {
            guard.clear();
        }
        guard.insert(
            path.to_path_buf(),
            ParsedFileEntry {
                mtime_secs,
                size,
                events: all_events.clone(),
                codex_rl: codex_rl.clone(),
            },
        );
    }
    let filtered = all_events
        .into_iter()
        .filter(|e| e.timestamp >= cutoff)
        .collect();
    (filtered, codex_rl)
}

// ---- Native Log Scanners ----------------------------------------------------

pub(super) fn scan_local_logs(
    enabled_agents: &[String],
    fallback_threads: &[Thread],
    cutoff: i64,
) -> (Vec<UsageEvent>, Option<Vec<LimitWindow>>) {
    let user_home = crate::paths::user_home();
    let agl_agents = agl::config::home().join("agents");
    let mut events = Vec::new();
    let mut native_agents_with_data: HashSet<String> = HashSet::new();
    let mut codex_fallback_limits: Option<Vec<LimitWindow>> = None;

    let want = |id: &str| enabled_agents.is_empty() || enabled_agents.iter().any(|a| a == id);

    if want("codex") {
        let (codex_events, rl) = scan_codex(&user_home, &agl_agents, cutoff);
        if !codex_events.is_empty() {
            native_agents_with_data.insert("codex".into());
            events.extend(codex_events);
        }
        codex_fallback_limits = rl;
    }

    if want("claude") {
        let claude_events = scan_claude(&user_home, &agl_agents, cutoff);
        if !claude_events.is_empty() {
            native_agents_with_data.insert("claude".into());
            events.extend(claude_events);
        }
    }

    if want("antigravity") {
        let agy_events = scan_antigravity(&user_home, &agl_agents, cutoff);
        if !agy_events.is_empty() {
            native_agents_with_data.insert("antigravity".into());
            events.extend(agy_events);
        }
    }

    if want("gemini") {
        let gemini_events = scan_gemini(&user_home, cutoff);
        if !gemini_events.is_empty() {
            native_agents_with_data.insert("gemini".into());
            events.extend(gemini_events);
        }
    }

    if want("opencode") {
        let oc_events = scan_opencode(&user_home, &agl_agents, cutoff);
        if !oc_events.is_empty() {
            native_agents_with_data.insert("opencode".into());
            events.extend(oc_events);
        }
    }

    if want("pi") {
        let pi_events = scan_pi(&user_home, &agl_agents, cutoff);
        if !pi_events.is_empty() {
            native_agents_with_data.insert("pi".into());
            events.extend(pi_events);
        }
    }

    if want("grok") {
        let grok_events = scan_grok(&user_home, &agl_agents, cutoff);
        if !grok_events.is_empty() {
            native_agents_with_data.insert("grok".into());
            events.extend(grok_events);
        }
    }

    // Fallback to Codey's own recorded TurnUsage for any enabled agent that
    // didn't yield native log events (custom agents, Cursor, Kimi, etc., or if
    // native logs were cleared).
    let thread_events = collect_thread_events(fallback_threads, Some(&native_agents_with_data), cutoff);
    events.extend(thread_events);

    (events, codex_fallback_limits)
}

pub(super) fn collect_thread_events(
    threads: &[Thread],
    skip_agents: Option<&HashSet<String>>,
    cutoff: i64,
) -> Vec<UsageEvent> {
    let mut events = Vec::new();
    for thread in threads {
        let mut current_agent = canonical_agent_id(&thread.agent);
        let mut current_model = thread.model.clone().unwrap_or_else(|| "unknown".into());
        // Walk items; Handoff updates the active agent/model for subsequent turns.
        for item in &thread.items {
            match item {
                ChatItem::Handoff { to_agent, .. } => {
                    current_agent = canonical_agent_id(to_agent);
                }
                ChatItem::TurnEnd { at, usage: Some(u), .. } => {
                    let ts = at.map(|s| s as i64).unwrap_or(thread.updated_at as i64);
                    if ts < cutoff {
                        continue;
                    }
                    if skip_agents.is_some_and(|skip| skip.contains(&current_agent)) {
                        continue;
                    }
                    if current_model.is_empty() {
                        current_model = "unknown".into();
                    }
                    let ev = UsageEvent {
                        timestamp: ts,
                        agent: current_agent.clone(),
                        model: current_model.clone(),
                        session_id: format!("thread-{}", thread.id),
                        uncached_input: u.input,
                        cache_read: u.cache_read,
                        cache_write: u.cache_write.unwrap_or(0),
                        output: u.output,
                    };
                    if ev.total_tokens() > 0 {
                        events.push(ev);
                    }
                }
                _ => {}
            }
        }
    }
    events
}

pub(super) fn file_modified_since(path: &Path, cutoff_ts: i64) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let Ok(mtime) = meta.modified() else {
        return true;
    };
    let ts = mtime
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    ts >= cutoff_ts
}

pub(super) fn collect_files_recursive(dir: &Path, ext: &str, cutoff: i64, out: &mut Vec<PathBuf>, max_depth: usize) {
    if max_depth == 0 || !dir.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            collect_files_recursive(&path, ext, cutoff, out, max_depth - 1);
        } else if ft.is_file()
            && path.extension().and_then(|e| e.to_str()) == Some(ext)
            && file_modified_since(&path, cutoff)
        {
            out.push(path);
        }
    }
}

pub(super) fn parse_iso_timestamp(val: Option<&Value>) -> Option<i64> {
    let val = val?;
    if let Some(s) = val.as_str() {
        if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
            return Some(dt.timestamp());
        }
    } else if let Some(n) = val.as_i64() {
        // Handle milliseconds vs seconds
        return Some(if n > 10_000_000_000 { n / 1000 } else { n });
    }
    None
}

// ---- Codex Scanner ----------------------------------------------------------

pub(super) fn scan_codex(
    user_home: &Path,
    agl_agents: &Path,
    cutoff: i64,
) -> (Vec<UsageEvent>, Option<Vec<LimitWindow>>) {
    let mut roots = Vec::new();
    if let Some(custom) = crate::agl_bridge::original_agent_env("CODEX_HOME") {
        roots.push(PathBuf::from(custom));
    }
    roots.push(user_home.join(".codex"));
    roots.push(agl_agents.join("codex"));

    let mut files = Vec::new();
    let mut seen_paths = HashSet::new();
    for root in roots {
        for sub in ["sessions", "archived_sessions"] {
            let dir = root.join(sub);
            let mut found = Vec::new();
            collect_files_recursive(&dir, "jsonl", cutoff, &mut found, 6);
            for p in found {
                let canon = std::fs::canonicalize(&p).unwrap_or(p);
                if seen_paths.insert(canon.clone()) {
                    files.push(canon);
                }
            }
        }
    }

    let mut events = Vec::new();
    let mut latest_rl: Option<(i64, Vec<LimitWindow>)> = None;

    for path in files {
        let (file_events, file_rl) = cached_parse_file(&path, cutoff, |p| {
            let mut evs = Vec::new();
            let mut rl = None;
            parse_codex_file(p, 0, &mut evs, &mut rl);
            (evs, rl)
        });
        events.extend(file_events);
        if let Some((ts, windows)) = file_rl
            && latest_rl.as_ref().is_none_or(|(prev_ts, _)| ts >= *prev_ts)
        {
            latest_rl = Some((ts, windows));
        }
    }

    (events, latest_rl.map(|(_, w)| w))
}

pub(super) fn parse_codex_file(
    path: &Path,
    cutoff: i64,
    out: &mut Vec<UsageEvent>,
    latest_rl: &mut Option<(i64, Vec<LimitWindow>)>,
) {
    let Ok(file) = File::open(path) else { return };
    let reader = BufReader::new(file);
    let mut session_id = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut model = String::from("gpt-5");
    // Track previous cumulative totals so duplicate `token_count` frames never double-count.
    let mut prev_total: Option<(u64, u64, u64)> = None;

    for line in reader.lines().map_while(Result::ok) {
        if !line.contains("token_count")
            && !line.contains("turn_context")
            && !line.contains("session_meta")
        {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let kind = v["type"].as_str().unwrap_or("");
        match kind {
            "session_meta" => {
                if let Some(id) = v["payload"]["id"].as_str() {
                    session_id = id.to_string();
                }
                if let Some(m) = v["payload"]["model"].as_str() {
                    model = m.to_string();
                }
            }
            "turn_context" => {
                if let Some(m) = v["payload"]["model"].as_str()
                    && !m.is_empty()
                {
                    model = m.to_string();
                }
            }
            "event_msg" => {
                let payload = &v["payload"];
                if payload["type"].as_str() != Some("token_count") {
                    continue;
                }
                let ts = parse_iso_timestamp(v.get("timestamp")).unwrap_or(0);

                // Extract rate limits (always consider latest across all files).
                if let Some(rl) = payload.get("rate_limits").filter(|r| r.is_object()) {
                    let windows = parse_codex_rollout_rate_limits(rl);
                    if !windows.is_empty()
                        && latest_rl.as_ref().is_none_or(|(prev_ts, _)| ts >= *prev_ts)
                    {
                        *latest_rl = Some((ts, windows));
                    }
                }

                let info = &payload["info"];
                if !info.is_object() {
                    continue;
                }
                let (input_raw, cached, output) = if let Some(tot) = info.get("total_token_usage").filter(|t| t.is_object()) {
                    let cur = (
                        tot["input_tokens"].as_u64().unwrap_or(0),
                        tot["cached_input_tokens"].as_u64().unwrap_or(0),
                        tot["output_tokens"].as_u64().unwrap_or(0),
                    );
                    let delta = match prev_total {
                        Some(p) if cur.0 >= p.0 && cur.1 >= p.1 && cur.2 >= p.2 => {
                            (cur.0 - p.0, cur.1 - p.1, cur.2 - p.2)
                        }
                        Some(p) if cur == p => (0, 0, 0),
                        _ => cur,
                    };
                    prev_total = Some(cur);
                    delta
                } else if let Some(last) = info.get("last_token_usage").filter(|t| t.is_object()) {
                    (
                        last["input_tokens"].as_u64().unwrap_or(0),
                        last["cached_input_tokens"].as_u64().unwrap_or(0),
                        last["output_tokens"].as_u64().unwrap_or(0),
                    )
                } else {
                    continue;
                };

                if ts < cutoff || (input_raw == 0 && output == 0) {
                    continue;
                }
                let cache_read = cached.min(input_raw);
                let uncached_input = input_raw.saturating_sub(cache_read);
                out.push(UsageEvent {
                    timestamp: ts,
                    agent: "codex".into(),
                    model: model.clone(),
                    session_id: session_id.clone(),
                    uncached_input,
                    cache_read,
                    cache_write: 0,
                    output,
                });
            }
            _ => {}
        }
    }
}

pub(super) fn parse_codex_rollout_rate_limits(rl: &Value) -> Vec<LimitWindow> {
    let mut out = Vec::new();
    for (key, default_label, default_secs) in [
        ("primary", "Session", 5 * 3600u64),
        ("secondary", "Weekly", 7 * 86400u64),
    ] {
        let Some(w) = rl.get(key).filter(|w| w.is_object()) else {
            continue;
        };
        let Some(used) = w["used_percent"].as_f64() else {
            continue;
        };
        let used_pct = used.clamp(0.0, 100.0);
        let window_secs = w["window_minutes"]
            .as_u64()
            .map(|m| m * 60)
            .or(Some(default_secs));
        let label = match window_secs {
            Some(s) if s >= 6 * 86400 => "Weekly".to_string(),
            Some(s) if s <= 12 * 3600 => "Session".to_string(),
            _ => default_label.to_string(),
        };
        let resets_at = w["resets_at"].as_i64();
        let extra = if key == "secondary" {
            rl.get("credits").and_then(format_credit_balance)
        } else {
            None
        };
        out.push(LimitWindow {
            label,
            remaining_pct: (100.0 - used_pct).clamp(0.0, 100.0),
            used_pct,
            resets_at,
            window_secs,
            extra,
        });
    }
    out
}

// ---- Claude Code Scanner ----------------------------------------------------

pub(super) fn scan_claude(user_home: &Path, agl_agents: &Path, cutoff: i64) -> Vec<UsageEvent> {
    let mut roots = Vec::new();
    if let Some(custom) = crate::agl_bridge::original_agent_env("CLAUDE_CONFIG_DIR") {
        roots.push(PathBuf::from(custom).join("projects"));
    }
    roots.push(user_home.join(".claude").join("projects"));
    roots.push(user_home.join(".config").join("claude").join("projects"));
    roots.push(agl_agents.join("claude").join("projects"));

    let mut files = Vec::new();
    let mut seen_paths = HashSet::new();
    for dir in roots {
        let mut found = Vec::new();
        collect_files_recursive(&dir, "jsonl", cutoff, &mut found, 5);
        for p in found {
            let canon = std::fs::canonicalize(&p).unwrap_or(p);
            if seen_paths.insert(canon.clone()) {
                files.push(canon);
            }
        }
    }

    let mut events = Vec::new();
    for path in files {
        let (file_events, _) = cached_parse_file(&path, cutoff, |p| {
            let mut deduped = HashMap::new();
            let mut undeduped = Vec::new();
            parse_claude_file(p, 0, &mut deduped, &mut undeduped);
            undeduped.extend(deduped.into_values());
            (undeduped, None)
        });
        events.extend(file_events);
    }
    events
}

pub(super) fn parse_claude_file(
    path: &Path,
    cutoff: i64,
    deduped: &mut HashMap<String, UsageEvent>,
    undeduped: &mut Vec<UsageEvent>,
) {
    let Ok(file) = File::open(path) else { return };
    let reader = BufReader::new(file);
    let fallback_session = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    for line in reader.lines().map_while(Result::ok) {
        if !line.contains("\"usage\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if v["type"].as_str() != Some("assistant") {
            continue;
        }
        let msg = &v["message"];
        let usage = &msg["usage"];
        if !usage.is_object() {
            continue;
        }
        let Some(ts) = parse_iso_timestamp(v.get("timestamp")) else {
            continue;
        };
        if ts < cutoff {
            continue;
        }
        let model = msg["model"]
            .as_str()
            .filter(|s| !s.is_empty() && !s.starts_with('<'))
            .unwrap_or("claude-sonnet-4-6")
            .to_string();
        let uncached_input = usage["input_tokens"].as_u64().unwrap_or(0);
        let cache_read = usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
        let cache_write = usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
        let output = usage["output_tokens"].as_u64().unwrap_or(0);
        if uncached_input + cache_read + cache_write + output == 0 {
            continue;
        }
        let session_id = v["sessionId"]
            .as_str()
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| fallback_session.clone());

        let ev = UsageEvent {
            timestamp: ts,
            agent: "claude".into(),
            model,
            session_id,
            uncached_input,
            cache_read,
            cache_write,
            output,
        };

        let msg_id = msg["id"].as_str().unwrap_or("");
        let req_id = v["requestId"].as_str().unwrap_or("");
        if !msg_id.is_empty() || !req_id.is_empty() {
            let key = format!("{msg_id}:{req_id}");
            deduped
                .entry(key)
                .and_modify(|existing| {
                    if ev.output >= existing.output || ev.total_tokens() > existing.total_tokens() {
                        *existing = ev.clone();
                    }
                })
                .or_insert(ev);
        } else {
            undeduped.push(ev);
        }
    }
}

// ---- Antigravity Scanner ----------------------------------------------------

pub(super) fn scan_antigravity(user_home: &Path, agl_agents: &Path, cutoff: i64) -> Vec<UsageEvent> {
    let brains = [
        user_home.join(".gemini").join("antigravity-cli").join("brain"),
        user_home.join(".gemini").join("antigravity").join("brain"),
        agl_agents.join("antigravity").join("brain"),
    ];

    let mut seen_conv = HashSet::new();
    let mut events = Vec::new();

    for brain_dir in brains {
        let Ok(entries) = std::fs::read_dir(&brain_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let conv_dir = entry.path();
            if !conv_dir.is_dir() {
                continue;
            }
            let transcript = conv_dir
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl");
            if !transcript.is_file() || !file_modified_since(&transcript, cutoff) {
                continue;
            }
            let canon = std::fs::canonicalize(&transcript).unwrap_or(transcript);
            if !seen_conv.insert(canon.clone()) {
                continue;
            }
            let session_id = conv_dir
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let (file_events, _) = cached_parse_file(&canon, cutoff, |p| {
                let mut evs = Vec::new();
                parse_antigravity_transcript(p, &session_id, 0, &mut evs);
                (evs, None)
            });
            events.extend(file_events);
        }
    }

    events
}

pub(super) fn parse_antigravity_transcript(
    path: &Path,
    session_id: &str,
    cutoff: i64,
    out: &mut Vec<UsageEvent>,
) {
    let Ok(file) = File::open(path) else { return };
    let reader = BufReader::new(file);

    for line in reader.lines().map_while(Result::ok) {
        if !line.contains("\"input_tokens\"") && !line.contains("\"output_tokens\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(ts) = parse_iso_timestamp(v.get("created_at").or_else(|| v.get("timestamp"))) else {
            continue;
        };
        if ts < cutoff {
            continue;
        }
        let uncached_input = v["input_tokens"].as_u64().unwrap_or(0);
        let cache_read = v["cache_read_tokens"].as_u64().unwrap_or(0);
        let cache_write = v["cache_write_tokens"].as_u64().unwrap_or(0);
        let output = v["output_tokens"].as_u64().unwrap_or(0);
        if uncached_input + cache_read + cache_write + output == 0 {
            continue;
        }
        let model = v["model"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("antigravity")
            .to_string();

        out.push(UsageEvent {
            timestamp: ts,
            agent: "antigravity".into(),
            model,
            session_id: session_id.to_string(),
            uncached_input,
            cache_read,
            cache_write,
            output,
        });
    }
}

// ---- Gemini CLI Scanner -----------------------------------------------------

pub(super) fn scan_gemini(user_home: &Path, cutoff: i64) -> Vec<UsageEvent> {
    let tmp_dir = user_home.join(".gemini").join("tmp");
    let mut files = Vec::new();
    collect_files_recursive(&tmp_dir, "json", cutoff, &mut files, 4);

    let mut events = Vec::new();
    for path in files {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        if !name.starts_with("session-") {
            continue;
        }
        let canon = std::fs::canonicalize(&path).unwrap_or(path);
        let (file_events, _) = cached_parse_file(&canon, cutoff, |p| {
            let mut evs = Vec::new();
            let Ok(bytes) = std::fs::read(p) else { return (evs, None) };
            let Ok(v) = serde_json::from_slice::<Value>(&bytes) else { return (evs, None) };
            let session_id = v["sessionId"]
                .as_str()
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| name.clone());
            let Some(messages) = v["messages"].as_array() else { return (evs, None) };
            for msg in messages {
                if msg["type"].as_str() != Some("gemini") {
                    continue;
                }
                let Some(tokens) = msg.get("tokens").filter(|t| t.is_object()) else {
                    continue;
                };
                let Some(ts) = parse_iso_timestamp(msg.get("timestamp")) else {
                    continue;
                };
                let input_raw = tokens["input"].as_u64().unwrap_or(0);
                let cached = tokens["cached"].as_u64().unwrap_or(0).min(input_raw);
                let output = tokens["output"]
                    .as_u64()
                    .unwrap_or(0)
                    .saturating_add(tokens["thoughts"].as_u64().unwrap_or(0));
                if input_raw + output == 0 {
                    continue;
                }
                let model = msg["model"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("gemini-2.5-pro")
                    .to_string();
                evs.push(UsageEvent {
                    timestamp: ts,
                    agent: "gemini".into(),
                    model,
                    session_id: session_id.clone(),
                    uncached_input: input_raw.saturating_sub(cached),
                    cache_read: cached,
                    cache_write: 0,
                    output,
                });
            }
            (evs, None)
        });
        events.extend(file_events);
    }
    events
}

// ---- OpenCode Scanner -------------------------------------------------------

pub(super) fn scan_opencode(user_home: &Path, agl_agents: &Path, cutoff: i64) -> Vec<UsageEvent> {
    let db_paths = [
        user_home.join(".local/share/opencode/opencode.db"),
        agl_agents.join("opencode/opencode.db"),
    ];
    let mut events = Vec::new();
    let mut seen_ids = HashSet::new();

    for db_path in db_paths {
        if !db_path.is_file() {
            continue;
        }
        let Ok(conn) = rusqlite::Connection::open_with_flags(
            &db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) else {
            continue;
        };
        let Ok(mut stmt) = conn.prepare("SELECT id, session_id, data FROM message") else {
            continue;
        };
        let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        }) else {
            continue;
        };
        for row in rows.flatten() {
            let (id, session_id, data_str) = row;
            if !seen_ids.insert(id) {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(&data_str) else {
                continue;
            };
            if v["role"].as_str() != Some("assistant") {
                continue;
            }
            let Some(tokens) = v.get("tokens").filter(|t| t.is_object()) else {
                continue;
            };
            let Some(ts) = parse_iso_timestamp(v["time"].get("created")) else {
                continue;
            };
            if ts < cutoff {
                continue;
            }
            let uncached_input = tokens["input"].as_u64().unwrap_or(0);
            let output = tokens["output"]
                .as_u64()
                .unwrap_or(0)
                .saturating_add(tokens["reasoning"].as_u64().unwrap_or(0));
            let cache_read = tokens["cache"]["read"].as_u64().unwrap_or(0);
            let cache_write = tokens["cache"]["write"].as_u64().unwrap_or(0);
            if uncached_input + cache_read + cache_write + output == 0 {
                continue;
            }
            let model = v["modelID"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_string();
            events.push(UsageEvent {
                timestamp: ts,
                agent: "opencode".into(),
                model,
                session_id,
                uncached_input,
                cache_read,
                cache_write,
                output,
            });
        }
    }

    events
}

// ---- Pi Scanner -------------------------------------------------------------

pub(super) fn scan_pi(user_home: &Path, agl_agents: &Path, cutoff: i64) -> Vec<UsageEvent> {
    let dirs = [
        user_home.join(".pi/agent/sessions"),
        agl_agents.join("pi"),
    ];
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    for dir in dirs {
        let mut found = Vec::new();
        collect_files_recursive(&dir, "jsonl", cutoff, &mut found, 5);
        for p in found {
            let canon = std::fs::canonicalize(&p).unwrap_or(p);
            if seen.insert(canon.clone()) {
                files.push(canon);
            }
        }
    }
    let mut events = Vec::new();
    for path in files {
        let (file_events, _) = cached_parse_file(&path, cutoff, |p| {
            let mut evs = Vec::new();
            let Ok(file) = File::open(p) else { return (evs, None) };
            let session_id = p
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            for line in BufReader::new(file).lines().map_while(Result::ok) {
                if !line.contains("\"usage\"") {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                let msg = &v["message"];
                if msg["role"].as_str() != Some("assistant") {
                    continue;
                }
                let Some(u) = msg.get("usage").filter(|u| u.is_object()) else { continue };
                let Some(ts) = parse_iso_timestamp(v.get("timestamp").or_else(|| msg.get("timestamp"))) else {
                    continue;
                };
                let uncached_input = u["input"].as_u64().unwrap_or(0);
                let output = u["output"].as_u64().unwrap_or(0);
                let cache_read = u["cacheRead"].as_u64().unwrap_or(0);
                let cache_write = u["cacheWrite"].as_u64().unwrap_or(0);
                if uncached_input + cache_read + cache_write + output == 0 {
                    continue;
                }
                let model = msg["model"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unknown")
                    .to_string();
                evs.push(UsageEvent {
                    timestamp: ts,
                    agent: "pi".into(),
                    model,
                    session_id: session_id.clone(),
                    uncached_input,
                    cache_read,
                    cache_write,
                    output,
                });
            }
            (evs, None)
        });
        events.extend(file_events);
    }
    events
}

// ---- Grok Build Scanner -----------------------------------------------------

pub(super) fn grok_homes(user_home: &Path, agl_agents: &Path) -> Vec<PathBuf> {
    let mut homes = Vec::new();
    if let Ok(custom) = std::env::var("GROK_HOME")
        && !custom.trim().is_empty()
    {
        homes.push(PathBuf::from(custom));
    }
    homes.push(user_home.join(".grok"));
    homes.push(agl_agents.join("grok"));
    homes
}

pub(super) fn scan_grok(user_home: &Path, agl_agents: &Path, cutoff: i64) -> Vec<UsageEvent> {
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    for home in grok_homes(user_home, agl_agents) {
        let sessions_dir = home.join("sessions");
        let Ok(project_dirs) = std::fs::read_dir(&sessions_dir) else {
            continue;
        };
        for proj in project_dirs.flatten() {
            let proj_path = proj.path();
            if !proj_path.is_dir() {
                continue;
            }
            let Ok(session_dirs) = std::fs::read_dir(&proj_path) else {
                continue;
            };
            for sess in session_dirs.flatten() {
                let usage_path = sess.path().join("usage.json");
                if !usage_path.is_file() || !file_modified_since(&usage_path, cutoff) {
                    continue;
                }
                let canon = std::fs::canonicalize(&usage_path).unwrap_or(usage_path);
                if seen.insert(canon.clone()) {
                    files.push(canon);
                }
            }
        }
    }

    let mut events = Vec::new();
    for path in files {
        let (file_events, _) = cached_parse_file(&path, cutoff, |p| {
            let mut evs = Vec::new();
            parse_grok_usage_file(p, 0, &mut evs);
            (evs, None)
        });
        events.extend(file_events);
    }
    events
}

pub(super) fn parse_grok_usage_file(path: &Path, cutoff: i64, out: &mut Vec<UsageEvent>) {
    let Ok(bytes) = std::fs::read(path) else { return };
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else { return };
    let session_id = v["sessionId"]
        .as_str()
        .map(ToOwned::to_owned)
        .or_else(|| {
            path.parent()
                .and_then(|p| p.file_name())
                .map(|s| s.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    let fallback_ts = parse_iso_timestamp(v.get("updatedAt")).unwrap_or(0);

    let push_model_map = |map: &serde_json::Map<String, Value>,
                          ts: i64,
                          session_id: &str,
                          out: &mut Vec<UsageEvent>| {
        if ts < cutoff {
            return;
        }
        for (model, u) in map {
            let input_raw = u["inputTokens"].as_u64().unwrap_or(0);
            let cached = u["cachedReadTokens"].as_u64().unwrap_or(0).min(input_raw);
            let cache_write = u["cacheCreationTokens"].as_u64().unwrap_or(0);
            let output = u["outputTokens"].as_u64().unwrap_or(0);
            if input_raw + cache_write + output == 0 {
                continue;
            }
            out.push(UsageEvent {
                timestamp: ts,
                agent: "grok".into(),
                model: model.clone(),
                session_id: session_id.to_string(),
                uncached_input: input_raw.saturating_sub(cached),
                cache_read: cached,
                cache_write,
                output,
            });
        }
    };

    if let Some(turns) = v["turns"].as_array().filter(|t| !t.is_empty()) {
        for turn in turns {
            let ts = parse_iso_timestamp(turn.get("endedAt")).unwrap_or(fallback_ts);
            if let Some(mu) = turn["modelUsage"].as_object() {
                push_model_map(mu, ts, &session_id, out);
            } else {
                let input_raw = turn["inputTokens"].as_u64().unwrap_or(0);
                let cached = turn["cachedReadTokens"].as_u64().unwrap_or(0).min(input_raw);
                let cache_write = turn["cacheCreationTokens"].as_u64().unwrap_or(0);
                let output = turn["outputTokens"].as_u64().unwrap_or(0);
                if ts >= cutoff && input_raw + cache_write + output > 0 {
                    out.push(UsageEvent {
                        timestamp: ts,
                        agent: "grok".into(),
                        model: turn["primaryModelId"]
                            .as_str()
                            .unwrap_or("grok")
                            .to_string(),
                        session_id: session_id.clone(),
                        uncached_input: input_raw.saturating_sub(cached),
                        cache_read: cached,
                        cache_write,
                        output,
                    });
                }
            }
        }
    } else if let Some(mu) = v["session"]["modelUsage"].as_object() {
        push_model_map(mu, fallback_ts, &session_id, out);
    }
}

