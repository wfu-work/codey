//! WebSocket client connections, subscriptions, and RPC multiplexing to local/remote daemons.

use super::*;

// ---------------------------------------------------------------------------
// Connections
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ConnState {
    Connecting,
    Connected,
    /// The last attempt failed; retrying.
    Failed(String),
}

pub(super) struct Sub {
    pub(super) senders: Vec<mpsc::UnboundedSender<AgentEvent>>,
    /// All listeners wait for the first wire subscription before submitting a prompt.
    pub(super) ready: Arc<tokio::sync::OnceCell<()>>,
    pub(super) last_seq: u64,
    /// Live events may arrive before history while a dropped connection catches up.
    pub(super) replay: Option<Vec<EventEnvelope>>,
}

impl Sub {
    pub(super) fn deliver(&mut self, envelope: &EventEnvelope) {
        if envelope.seq > self.last_seq {
            self.last_seq = envelope.seq;
            self.senders.retain(|tx| tx.unbounded_send(envelope.event.clone()).is_ok());
        }
    }

    pub(super) fn caught_up(&mut self, mut history: Vec<EventEnvelope>) {
        history.extend(self.replay.take().unwrap_or_default());
        history.sort_by_key(|envelope| envelope.seq);
        for envelope in history {
            self.deliver(&envelope);
        }
    }
}

pub(super) type Pending = HashMap<String, tokio::sync::oneshot::Sender<Result<Value>>>;

pub(super) struct Shared {
    machine: Option<String>,
    /// The nex service on `machine`: `agl`, or Codey's own `codey`.
    service: &'static str,
    out: Mutex<Option<tokio::sync::mpsc::UnboundedSender<String>>>,
    pending: Mutex<Pending>,
    subs: Mutex<HashMap<String, Sub>>,
    next: AtomicU64,
    state: watch::Sender<ConnState>,
    /// Ends the connection for good (see [`forget`]).
    stop: tokio_util::sync::CancellationToken,
}

/// One agl daemon, local or on another machine, over one WebSocket that is
/// reopened whenever it drops.
pub struct Backend {
    shared: Arc<Shared>,
}

pub(super) type BackendKey = (Option<String>, &'static str);
pub(super) static BACKENDS: Mutex<Option<HashMap<BackendKey, Arc<Backend>>>> = Mutex::new(None);

/// The backend for `machine` (a nex device id, or a paired device's
/// `peer:` id), `None` for this machine.
pub fn backend(machine: Option<&str>) -> Arc<Backend> {
    backend_for(machine, "agl")
}

/// Whether this window talks to `machine`'s agents right now. Only looks:
/// it never opens a connection.
pub fn is_connected(machine: &str) -> bool {
    BACKENDS
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|all| all.get(&(Some(machine.to_string()), "agl")))
        .is_some_and(|b| b.state() == ConnState::Connected)
}

/// How the connection to `machine`'s agents is, if one was ever asked for.
/// Only looks, like [`is_connected`].
pub fn state_of(machine: &str) -> Option<ConnState> {
    BACKENDS
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|all| all.get(&(Some(machine.to_string()), "agl")))
        .map(|b| b.state())
}

/// Drop every connection to `machine` and stop reconnecting: it was removed.
pub fn forget(machine: &str) {
    let Some(all) = &mut *BACKENDS.lock().unwrap() else { return };
    all.retain(|(m, _), backend| {
        let gone = m.as_deref() == Some(machine);
        if gone {
            backend.shared.stop.cancel();
        }
        !gone
    });
}

/// A connection to `service` on `machine`, kept up like [`backend`]'s.
pub fn backend_for(machine: Option<&str>, service: &'static str) -> Arc<Backend> {
    let key = (machine.map(str::to_string), service);
    let mut all = BACKENDS.lock().unwrap();
    all.get_or_insert_with(HashMap::new)
        .entry(key.clone())
        .or_insert_with(|| Arc::new(Backend::start(key.0, service)))
        .clone()
}

/// Open a service from the engine or its desktop client. The engine owns
/// the remote credentials, account connection, pairing and SSH tunnels.
pub async fn open(machine: Option<&str>, service: &str) -> Result<crate::remote::Ws> {
    // Local persistent terminals connect directly to the standalone `pty-daemon`
    // so desktop restarts and `codey serve` upgrades never drop live shells.
    if machine.is_none() && service == crate::pty_host::SERVICE && cfg!(unix) {
        let (ws, _) = tokio_tungstenite::connect_async(crate::pty_host::server_url().await?)
            .await
            .context("connect to the Codey terminal daemon")?;
        return Ok(Box::new(ws));
    }
    #[cfg(feature = "app")]
    if crate::desktop_core::is_client() {
        let params = json!({ "machine": machine, "service": service });
        let reply = tokio::task::spawn_blocking(move || crate::device_cli::desktop_call("backend.open", params)).await??;
        let url = reply.as_str().context("Codey did not provide a service address")?;
        let (ws, _) = tokio_tungstenite::connect_async(url).await.context("connect to the Codey service")?;
        return Ok(Box::new(ws));
    }
    match machine {
        None => {
            let (ws, _) = tokio_tungstenite::connect_async(local_service_url(service).await?).await?;
            Ok(Box::new(ws))
        }
        Some(device) => crate::remote::connect(device, service).await,
    }
}

async fn local_service_url(service: &str) -> Result<String> {
    match service {
        crate::remote::SERVICE => Ok(local_endpoint().await?.url()),
        crate::sync::SERVICE => crate::sync::server_url().await,
        crate::pty_host::SERVICE => crate::pty_host::server_url().await,
        crate::browser_host::SERVICE => crate::browser_host::server_url().await,
        _ => bail!("unknown Codey service"),
    }
}

/// Only the authenticated local desktop API can open these connections.
/// A one-use loopback WebSocket preserves binary terminal frames, live
/// agent events and request multiplexing on the remote service.
pub async fn desktop_request(method: &str, params: Value) -> Result<Value> {
    anyhow::ensure!(method == "backend.open", "unknown desktop backend request");
    let service = params["service"].as_str().context("a service is required")?;
    anyhow::ensure!(
        matches!(
            service,
            crate::remote::SERVICE
                | crate::sync::SERVICE
                | crate::pty_host::SERVICE
                | crate::browser_host::SERVICE
        ),
        "unknown Codey service"
    );
    let Some(machine) = params["machine"].as_str() else {
        return Ok(json!(local_service_url(service).await?));
    };
    let remote = crate::remote::connect(machine, service).await?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let route = format!("/{}", uuid::Uuid::new_v4().simple());
    let url = format!("ws://127.0.0.1:{port}{route}");
    tokio::spawn(async move {
        let accept = async {
            loop {
                let (socket, _) = match listener.accept().await {
                    Ok(accepted) => accepted,
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                if let Ok(ws) = accept_socket(socket, &route).await {
                    return std::io::Result::Ok(ws);
                }
            }
        };
        let Ok(Ok(desktop)) = tokio::time::timeout(Duration::from_secs(10), accept).await else { return };
        drop(listener);
        relay(desktop, remote, std::convert::identity).await;
    });
    Ok(json!(url))
}

impl Backend {
    fn start(machine: Option<String>, service: &'static str) -> Backend {
        let shared = Arc::new(Shared {
            machine,
            service,
            out: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            subs: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            state: watch::Sender::new(ConnState::Connecting),
            stop: tokio_util::sync::CancellationToken::new(),
        });
        let running = shared.clone();
        runtime().spawn(async move {
            // Dropping the run closes its connection.
            tokio::select! {
                _ = running.stop.cancelled() => {}
                _ = running.clone().run() => {}
            }
            // Whoever still waits on it learns at once.
            *running.out.lock().unwrap() = None;
            for (_, tx) in running.pending.lock().unwrap().drain() {
                let _ = tx.send(Err(anyhow!("{} was removed", running.label())));
            }
            if running.stop.is_cancelled() {
                running.state.send_replace(ConnState::Failed("removed".into()));
            }
        });
        Backend { shared }
    }

    pub fn state(&self) -> ConnState {
        self.shared.state.borrow().clone()
    }

    /// One request; the reply's `result`.
    pub fn call(&self, method: &str, params: Value) -> impl Future<Output = Result<Value>> + Send + 'static {
        let shared = self.shared.clone();
        let method = method.to_string();
        spawn(async move { shared.call(&method, params).await })
    }

    /// Installed agents and what agl can do with each.
    pub fn detect(&self) -> impl Future<Output = Result<Vec<AgentInfo>>> + Send + 'static {
        let local = self.shared.machine.is_none();
        if local {
            sync_agent_homes();
        }
        let call = self.call("agents.list", json!({}));
        async move {
            let mut agents: Vec<AgentInfo> = serde_json::from_value(call.await?)?;
            filter_visible_agents(&mut agents);
            if local {
                for agent in &mut agents {
                    enrich_agent_install(agent, cfg!(windows));
                }
            }
            agents.sort_by_key(|agent| builtin_agent_ids().contains(&agent.id));
            Ok(agents)
        }
    }

    /// Each agent's newest published version and whether the installed one
    /// is behind it, by agent. Asks the network: on demand only.
    pub fn check_updates(&self) -> impl Future<Output = Result<HashMap<String, AgentUpdate>>> + Send + 'static {
        let call = self.call("agents.list", json!({ "check_updates": true }));
        async move {
            let agents: Vec<AgentInfo> = serde_json::from_value(call.await?)?;
            Ok(agents
                .into_iter()
                .filter(|agent| !is_hidden_builtin_agent(&agent.id))
                .map(|agent| (agent.id, AgentUpdate { latest: agent.latest_version, available: agent.update.as_deref() == Some("available") }))
                .collect())
        }
    }

    /// Models an agent offers, without starting a conversation. Optionally
    /// takes the detected executable path on the target machine for fallback
    /// CLI probing (e.g. Cursor CLI).
    pub fn list_models(
        &self,
        agent: &str,
        bin_path: Option<String>,
    ) -> impl Future<Output = Result<Vec<ModelInfo>>> + Send + 'static {
        if self.shared.machine.is_none() {
            sync_agent_homes();
        }
        let shared = self.shared.clone();
        let agent = agent.to_string();
        let is_cursor = is_cursor_agent(&agent, bin_path.as_deref());
        spawn(async move {
            let value = shared.call("agents.models", json!({ "agent": agent })).await?;
            let mut models: Vec<ModelInfo> = value["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| serde_json::from_value::<ModelInfo>(m.clone()).ok())
                .filter_map(sanitize_model_info)
                .collect();
            if models.is_empty() && is_cursor {
                models = probe_cursor_models(&shared, bin_path.as_deref()).await;
            }
            Ok(models)
        })
    }

    /// The machine's home directory, where a remote folder picker starts.
    pub fn home(&self) -> impl Future<Output = Result<PathBuf>> + Send + 'static {
        let call = self.call("machine.info", json!({}));
        async move {
            let info = call.await?;
            info["home"]
                .as_str()
                .filter(|h| !h.is_empty())
                .map(PathBuf::from)
                .ok_or_else(|| anyhow!("Codey there is too old to report its home folder"))
        }
    }

    /// A bot's default workspace folder on the backend's machine
    /// (`${CODEY_HOME:-$HOME/.codey}/bots/<bot>/workspace`), created if absent.
    pub fn bot_workspace(&self, bot_id: &str) -> impl Future<Output = Result<PathBuf>> + Send + 'static {
        let shared = self.shared.clone();
        let bot = bot_id.to_string();
        spawn(async move {
            crate::desktop_core::check_profile_id(&bot)?;
            let cmd = format!(
                "dir=\"${{CODEY_HOME:-$HOME/.codey}}/bots/{bot}/workspace\"; mkdir -p \"$dir\" && printf '%s' \"$dir\""
            );
            if let Ok(out) = shared
                .call("exec", json!({ "command": cmd, "timeout_ms": 10_000 }))
                .await
                && out["exit_code"].as_i64() == Some(0)
            {
                let path = out["stdout"].as_str().unwrap_or_default().trim();
                if !path.is_empty() {
                    return Ok(PathBuf::from(path));
                }
            }
            // Fallback for remote devices without `/bin/sh` (e.g. Windows).
            let info = shared.call("machine.info", json!({})).await?;
            let home = info["home"]
                .as_str()
                .filter(|h| !h.is_empty())
                .map(PathBuf::from)
                .ok_or_else(|| anyhow!("Codey there is too old to report its home folder"))?;
            let workspace = crate::paths::remote_join(
                &crate::paths::remote_join(
                    &crate::paths::remote_join(&home, ".codey"),
                    "bots",
                ),
                &bot,
            );
            let workspace = crate::paths::remote_join(&workspace, "workspace");
            let sync = backend_for(shared.machine.as_deref(), crate::sync::SERVICE);
            let _ = sync.call("fs.mkdir", json!({ "path": &workspace })).await;
            Ok(workspace)
        })
    }

    /// The folders in `dir`, by name, on the backend's machine.
    pub fn list_dirs(&self, dir: PathBuf) -> impl Future<Output = Result<Vec<String>>> + Send + 'static {
        let shared = self.shared.clone();
        spawn(async move {
            let sync = backend_for(shared.machine.as_deref(), crate::sync::SERVICE);
            match sync.call("fs.ls", json!({ "path": &dir, "all": true })).await {
                Ok(reply) => {
                    let mut dirs: Vec<String> = reply["entries"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|e| matches!(e["kind"].as_str(), Some("dir" | "symlink_dir")))
                        .filter_map(|e| e["name"].as_str().map(str::to_string))
                        .collect();
                    dirs.sort_by_key(|d| (d.starts_with('.'), d.to_lowercase()));
                    return Ok(dirs);
                }
                Err(fs_err) => {
                    // Real filesystem errors from `fs.ls` (missing path, permission denied)
                    // should be surfaced directly rather than masked by a POSIX `ls` fallback.
                    let msg = format!("{fs_err:#}");
                    if msg.contains("read directory ") {
                        return Err(fs_err);
                    }
                    // Fallback to POSIX `ls` for older remotes that do not expose `fs.ls`.
                    match shared
                        .call("exec", json!({ "argv": ["ls", "-1Ap", &dir], "timeout_ms": 10_000 }))
                        .await
                    {
                        Ok(out) if out["exit_code"].as_i64() == Some(0) => {
                            let mut dirs: Vec<String> = out["stdout"]
                                .as_str()
                                .unwrap_or_default()
                                .lines()
                                .filter_map(|l| l.strip_suffix('/'))
                                .map(str::to_string)
                                .collect();
                            dirs.sort_by_key(|d| (d.starts_with('.'), d.to_lowercase()));
                            Ok(dirs)
                        }
                        _ => Err(fs_err),
                    }
                }
            }
        })
    }

    /// Finish closing the predecessor of a fresh session. Repeating a close
    /// whose reply was lost succeeds when the session is already gone.
    pub async fn close_for_reset(&self, id: &str) -> Result<()> {
        let sessions: Vec<SessionMeta> = serde_json::from_value(self.call("session.list", json!({})).await?)?;
        if let Some(session) = sessions.iter().find(|s| s.id == id) {
            if session.tasks.iter().any(|task| task.running()) || matches!(session.status.as_str(), "starting" | "running" | "waiting") {
                bail!("the previous session still has work running");
            }
            self.call("session.close", json!({ "session_id": id })).await?;
        }
        self.shared.subs.lock().unwrap().remove(id);
        Ok(())
    }

    /// Open the session called `name`, creating it on first use. `resume`
    /// attaches a new session to an existing native conversation.
    pub fn open_session(
        &self,
        name: String,
        opts: SessionOptions,
    ) -> impl Future<Output = Result<SessionMeta>> + Send + 'static {
        let shared = self.shared.clone();
        spawn(async move {
            let mut extra_args = opts.extra_args;
            if shared.machine.is_none() {
                sync_agent_homes();
                extra_args.extend(isolation_extra_args(&opts.agent, &extra_args));
            }
            let mut params = json!({
                "agent": opts.agent,
                "cwd": opts.cwd,
                "model": opts.model,
                "effort": opts.effort,
                "access": opts.access,
                "name": name,
                "resume": opts.resume,
                "extra_args": extra_args,
            });
            if opts.ephemeral {
                params["ephemeral"] = json!(true);
            }
            let meta: SessionMeta = serde_json::from_value(
                shared
                    .call("session.create", params)
                    .await?,
            )?;
            // A reused session keeps its old settings; bring them up to date.
            if meta.access != opts.access || meta.model != opts.model || meta.effort != opts.effort {
                let value = shared
                    .call(
                        "session.configure",
                        json!({
                            "session_id": meta.id,
                            "access": opts.access,
                            // In session.configure, null keeps the current option
                            // and an empty string restores the agent's default.
                            "model": opts.model.unwrap_or_default(),
                            "effort": opts.effort.unwrap_or_default(),
                        }),
                    )
                    .await?;
                return Ok(serde_json::from_value(value)?);
            }
            Ok(meta)
        })
    }

    /// Every event of one session, from now on, across reconnects.
    pub fn subscribe(&self, session_id: String) -> impl Future<Output = Result<mpsc::UnboundedReceiver<AgentEvent>>> + Send + 'static {
        let shared = self.shared.clone();
        spawn(async move {
            let (tx, rx) = mpsc::unbounded();
            let ready = {
                let mut subs = shared.subs.lock().unwrap();
                let sub = subs.entry(session_id.clone()).or_insert_with(|| Sub {
                    senders: Vec::new(),
                    ready: Arc::new(tokio::sync::OnceCell::new()),
                    last_seq: 0,
                    replay: Some(Vec::new()),
                });
                sub.senders.retain(|tx| !tx.is_closed());
                sub.senders.push(tx);
                sub.ready.clone()
            };
            if let Err(err) = ready.get_or_try_init(|| shared.follow(&session_id, None)).await {
                drop(rx);
                let mut subs = shared.subs.lock().unwrap();
                if let Some(sub) = subs.get_mut(&session_id) {
                    sub.senders.retain(|tx| !tx.is_closed());
                    if sub.senders.is_empty() {
                        subs.remove(&session_id);
                    }
                }
                return Err(err);
            }
            Ok(rx)
        })
    }

    /// mode: `queue`, or `steer` to inject into the running turn.
    pub fn prompt(
        &self,
        session_id: &str,
        turn_id: &str,
        text: String,
        mode: &str,
    ) -> impl Future<Output = Result<()>> + Send + 'static {
        let call = self.call(
            "session.prompt",
            json!({ "session_id": session_id, "turn_id": turn_id, "text": text, "mode": mode }),
        );
        async move { call.await.map(|_| ()) }
    }

    /// Fire and forget; failures are logged.
    fn send(&self, method: &'static str, params: Value) {
        let call = self.call(method, params);
        runtime().spawn(async move {
            if let Err(err) = call.await {
                eprintln!("codey: {method} failed: {err:#}");
            }
        });
    }

    pub fn abort(&self, session_id: &str) {
        self.send("session.abort", json!({ "session_id": session_id }));
    }

    pub fn approve(&self, session_id: String, request_id: String, decision: String) {
        self.send(
            "session.approve",
            json!({ "session_id": session_id, "request_id": request_id, "decision": decision }),
        );
    }

    pub fn answer_question(
        &self,
        session_id: String,
        request_id: String,
        answers: Option<HashMap<String, Vec<String>>>,
    ) {
        self.send(
            "session.answer",
            json!({ "session_id": session_id, "request_id": request_id, "answers": answers }),
        );
    }

    /// Change access, model or effort; agl keeps the conversation.
    pub fn configure(&self, session_id: &str, access: Option<String>, model: Option<String>, effort: Option<String>) {
        let mut params = json!({ "session_id": session_id });
        for (key, value) in [("access", access), ("model", model), ("effort", effort)] {
            if let Some(value) = value {
                params[key] = Value::String(value);
            }
        }
        self.send("session.configure", params);
    }

    pub fn close(&self, session_id: String) {
        self.shared.subs.lock().unwrap().remove(&session_id);
        self.send("session.close", json!({ "session_id": session_id }));
    }
}

pub(super) fn is_cursor_agent(agent: &str, bin_path: Option<&str>) -> bool {
    if agent.eq_ignore_ascii_case("cursor") || agent_base(agent).eq_ignore_ascii_case("cursor") {
        return true;
    }
    if agent_protocol(agent) == Some(agl::agents::Protocol::Cursor) {
        return true;
    }
    bin_path.is_some_and(|p| {
        std::path::Path::new(p)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| {
                let lower = n.to_ascii_lowercase();
                lower.contains("cursor-agent") || lower == "agent" || lower == "agent.exe" || lower == "agent.cmd"
            })
    })
}

/// Remove ANSI CSI/OSC escape sequences (color, bold, cursor-hide, clear-line).
pub(super) fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    let mut prev_esc = false;
                    for ch in chars.by_ref() {
                        if ch == '\x07' || (prev_esc && ch == '\\') {
                            break;
                        }
                        prev_esc = ch == '\x1b';
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
        } else if c != '\x00' {
            out.push(c);
        }
    }
    out
}

pub(super) fn sanitize_model_info(mut model: ModelInfo) -> Option<ModelInfo> {
    model.id = strip_ansi(&model.id).trim().to_string();
    model.name = strip_ansi(&model.name).trim().to_string();
    model.description = strip_ansi(&model.description).trim().to_string();
    if model.id.is_empty() || model.id.contains(char::is_whitespace) {
        return None;
    }
    if model.name.is_empty() {
        model.name = model.id.clone();
    }
    Some(model)
}

pub(super) fn clean_cursor_model_name(raw: &str) -> (String, bool) {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let is_default = lower.contains("(default)")
        || lower.contains(", default)")
        || lower.contains("(current, default)")
        || lower.contains("(default, current)")
        || lower.contains("[default]");
    let mut name = trimmed.to_string();
    for suffix in [
        "(current, default)",
        "(default, current)",
        "(default)",
        "(current)",
        "[default]",
        "[current]",
    ] {
        if name.to_ascii_lowercase().ends_with(suffix) {
            let cut = name.len() - suffix.len();
            name = name[..cut].trim_end().to_string();
        }
    }
    (name, is_default)
}

pub(super) fn is_valid_cursor_model_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.contains(char::is_whitespace)
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':'))
        && id.chars().any(|c| c.is_ascii_alphanumeric())
}

pub(super) fn parse_cursor_models(raw: &str) -> Vec<ModelInfo> {
    let stripped = strip_ansi(raw);
    let trimmed = stripped.trim();
    // Handle JSON output if a Cursor CLI build supports it.
    if (trimmed.starts_with('[') || trimmed.starts_with('{'))
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
    {
        let arr = val.as_array().or_else(|| val.get("models").and_then(Value::as_array));
        if let Some(arr) = arr {
            let parsed: Vec<ModelInfo> = arr
                .iter()
                .filter_map(|m| {
                    if let Some(id) = m.as_str() {
                        sanitize_model_info(ModelInfo {
                            id: id.into(),
                            name: id.into(),
                            description: String::new(),
                            efforts: Vec::new(),
                            default: false,
                        })
                    } else {
                        serde_json::from_value::<ModelInfo>(m.clone())
                            .ok()
                            .and_then(sanitize_model_info)
                    }
                })
                .collect();
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }

    let mut out: Vec<ModelInfo> = Vec::new();
    for raw_line in stripped.lines() {
        // Spinners overwrite via `\r` before printing the real line.
        let line = raw_line
            .rsplit('\r')
            .find(|part| !part.trim().is_empty())
            .unwrap_or("")
            .trim();
        if line.is_empty() {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("available models")
            || lower.starts_with("loading")
            || lower.starts_with("tip:")
            || lower.starts_with("use ")
            || lower.starts_with("run ")
            || lower.starts_with("no models")
            || lower.starts_with("error")
            || lower.starts_with("usage:")
            || line.chars().all(|c| matches!(c, '-' | '=' | '─' | '═' | ' '))
        {
            continue;
        }
        let has_bullet = ["* ", "- ", "• ", "> ", "› ", "❯ ", "✓ ", "✔ "]
            .iter()
            .any(|prefix| line.starts_with(prefix));
        let body = line
            .trim_start_matches(['*', '>', '•', '›', '❯', '✓', '✔', '-', ' '])
            .trim();
        if body.is_empty() {
            continue;
        }

        let parsed = if let Some((id, rest)) = body
            .split_once(" - ")
            .or_else(|| body.split_once(" – "))
            .or_else(|| body.split_once(" — "))
        {
            let id = id.trim();
            is_valid_cursor_model_id(id).then(|| (id, rest.trim()))
        } else if let Some((id, rest)) = body.split_once('\t').or_else(|| body.split_once("  ")) {
            let id = id.trim();
            let looks_like_slug = id == "auto" || id.contains('-') || id.contains('.') || id.contains('/');
            (looks_like_slug && is_valid_cursor_model_id(id)).then(|| (id, rest.trim()))
        } else if has_bullet {
            // Grok-style bullet lists: `- default`, `* grok-4.7 (default)`, `- grok-4.6`.
            let (id, rest) = body
                .split_once(char::is_whitespace)
                .map(|(a, b)| (a.trim(), b.trim()))
                .unwrap_or((body, ""));
            let valid_tail = rest.is_empty() || rest.starts_with('(') || rest.starts_with('[');
            (valid_tail && is_valid_cursor_model_id(id)).then_some((id, rest))
        } else {
            None
        };

        let Some((id, rest)) = parsed else { continue };
        if out.iter().any(|m| m.id == id) {
            continue;
        }
        let (name, default) = clean_cursor_model_name(rest);
        out.push(ModelInfo {
            id: id.to_string(),
            name: if name.is_empty() { id.to_string() } else { name },
            description: String::new(),
            efforts: Vec::new(),
            default,
        });
        if out.len() >= 200 {
            break;
        }
    }
    out
}

/// Fallback when `agl`'s built-in `agents.models` returns empty for Cursor
/// (e.g. ANSI/spinner output, `--list-models`, custom binary path, or copied profile).
async fn probe_cursor_models(shared: &Arc<Shared>, bin_path: Option<&str>) -> Vec<ModelInfo> {
    let mut bins: Vec<&str> = Vec::new();
    if let Some(p) = bin_path.filter(|p| !p.trim().is_empty()) {
        bins.push(p);
    }
    for fallback in ["cursor-agent", "agent"] {
        if !bins.contains(&fallback) {
            bins.push(fallback);
        }
    }
    let env = json!({
        "NO_COLOR": "1",
        "FORCE_COLOR": "0",
        "CLICOLOR": "0",
        "TERM": "dumb",
    });
    for bin in bins {
        for flag in ["models", "--list-models"] {
            let Ok(out) = shared
                .call(
                    "exec",
                    json!({
                        "argv": [bin, flag],
                        "env": env,
                        "timeout_ms": 25_000,
                    }),
                )
                .await
            else {
                continue;
            };
            let stdout = out["stdout"].as_str().unwrap_or_default();
            let models = parse_cursor_models(stdout);
            if !models.is_empty() {
                return models;
            }
            let stderr = out["stderr"].as_str().unwrap_or_default();
            let models = parse_cursor_models(stderr);
            if !models.is_empty() {
                return models;
            }
        }
    }
    Vec::new()
}

impl Shared {
    fn label(&self) -> String {
        match &self.machine {
            None => "the agent service".into(),
            Some(device) if crate::ssh::is_ssh(device) => crate::remote::name_of(device),
            Some(device) => format!("Codey on {}", crate::remote::name_of(device)),
        }
    }

    /// Why this connection can never be: on a server reached over SSH, agl
    /// runs, and Codey's codey service (when it runs there), nothing else.
    fn unavailable(&self) -> Option<&'static str> {
        let machine = self.machine.as_deref().filter(|m| crate::ssh::is_ssh(m))?;
        if self.service != "agl" && self.service != crate::sync::SERVICE {
            return Some(crate::i18n::t("not available on a server reached over SSH"));
        }
        // A workspace can outlive its server: nothing to keep trying.
        crate::ssh::server_of(machine).is_none().then(|| crate::i18n::t("this server was removed from Settings → Devices"))
    }

    async fn run(self: Arc<Self>) {
        if let Some(why) = self.unavailable() {
            self.state.send_replace(ConnState::Failed(why.into()));
            return;
        }
        let mut backoff = Duration::from_secs(1);
        loop {
            match open(self.machine.as_deref(), self.service).await {
                Ok(ws) => {
                    backoff = Duration::from_secs(1);
                    self.serve(ws).await;
                    self.state.send_replace(ConnState::Connecting);
                }
                Err(err) => {
                    let message = format!("{err:#}");
                    // Threads are polled for every device; only agents are worth a log line.
                    if self.service == "agl" {
                        eprintln!("codey: cannot reach {}: {message}", self.label());
                    }
                    self.state.send_replace(ConnState::Failed(message));
                }
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }

    async fn serve(self: &Arc<Self>, ws: crate::remote::Ws) {
        let (mut sink, mut stream) = ws.split();
        let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let (ctrl_tx, mut ctrl_rx) = tokio::sync::mpsc::unbounded_channel::<Message>();
        *self.out.lock().unwrap() = Some(out_tx);
        let followed: Vec<_> = self.subs.lock().unwrap().iter_mut()
            .filter(|(_, sub)| sub.ready.initialized())
            .map(|(id, sub)| {
                sub.replay = Some(Vec::new());
                (id.clone(), sub.last_seq)
            })
            .collect();
        self.state.send_replace(ConnState::Connected);
        // The reader must keep polling to answer the subscription and history RPCs.
        let mut restoring = tokio::task::JoinSet::new();
        for (id, after) in followed {
            let shared = self.clone();
            restoring.spawn(async move {
                if let Err(err) = shared.follow(&id, Some(after)).await {
                    if let Some(sub) = shared.subs.lock().unwrap().get_mut(&id) {
                        sub.caught_up(Vec::new());
                    }
                    eprintln!("codey: could not restore session events: {err:#}");
                }
            });
        }

        let writer = async {
            loop {
                let msg = tokio::select! {
                    Some(msg) = ctrl_rx.recv() => msg,
                    Some(text) = out_rx.recv() => Message::Text(text.into()),
                    else => break,
                };
                if !matches!(
                    tokio::time::timeout(Duration::from_secs(30), sink.send(msg)).await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }
        };
        let remote = self.machine.is_some();
        let reader = async {
            let mut ping = tokio::time::interval(Duration::from_secs(30));
            ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ping.tick().await;
            let mut last_seen = std::time::Instant::now();
            loop {
                tokio::select! {
                    item = stream.next() => {
                        let Some(item) = item else { break };
                        last_seen = std::time::Instant::now();
                        match item {
                            Ok(Message::Text(text)) => self.handle(&text),
                            Ok(Message::Ping(data)) => {
                                let _ = ctrl_tx.send(Message::Pong(data));
                            }
                            Ok(Message::Close(_)) => break,
                            Ok(_) => {}
                            Err(err) => {
                                eprintln!("codey: {} ({}) stream closed: {err}", self.label(), self.service);
                                break;
                            }
                        }
                    }
                    _ = ping.tick(), if remote => {
                        if last_seen.elapsed() >= Duration::from_secs(90) {
                            eprintln!("codey: {} ({}) timed out waiting for pong", self.label(), self.service);
                            break;
                        }
                        if ctrl_tx.send(Message::Ping(Vec::new().into())).is_err() {
                            break;
                        }
                    }
                }
            }
        };
        tokio::select! {
            _ = writer => {}
            _ = reader => {}
        }
        *self.out.lock().unwrap() = None;
        for (_, tx) in self.pending.lock().unwrap().drain() {
            let _ = tx.send(Err(anyhow!("lost the connection to {}", self.label())));
        }
    }

    fn handle(&self, text: &str) {
        match serde_json::from_str::<WireMsg>(text) {
            Ok(WireMsg::Response { id, result, error }) => {
                if let Some(tx) = self.pending.lock().unwrap().remove(&id) {
                    let _ = tx.send(match error {
                        Some(e) => Err(anyhow!(e)),
                        None => Ok(result.unwrap_or(Value::Null)),
                    });
                }
            }
            Ok(WireMsg::Event(envelope)) => self.deliver(envelope),
            _ => {}
        }
    }

    fn deliver(&self, envelope: EventEnvelope) {
        let mut subs = self.subs.lock().unwrap();
        let Some(sub) = subs.get_mut(&envelope.session_id) else { return };
        if let Some(replay) = &mut sub.replay {
            replay.push(envelope);
        } else {
            sub.deliver(&envelope);
            if sub.senders.is_empty() {
                subs.remove(&envelope.session_id);
            }
        }
    }

    /// Start following at the current position, or replay since a previous connection.
    async fn follow(&self, session_id: &str, after: Option<u64>) -> Result<()> {
        // Take the initial cursor before subscribing. Events generated by another
        // client between these two requests will be included in the catch-up.
        let after = match after {
            Some(seq) => seq,
            None => {
                let latest: Vec<EventEnvelope> = serde_json::from_value(
                    self.call("session.history", json!({ "session_id": session_id, "limit": 1 })).await?,
                )?;
                latest.last().map_or(0, |envelope| envelope.seq)
            }
        };
        self.call("subscribe", json!({ "session_id": session_id })).await?;
        let history: Vec<EventEnvelope> = serde_json::from_value(
            self.call("session.history", json!({ "session_id": session_id, "after_seq": after })).await?,
        )?;
        let mut subs = self.subs.lock().unwrap();
        if let Some(sub) = subs.get_mut(session_id) {
            sub.last_seq = sub.last_seq.max(after);
            sub.caught_up(history);
        }
        Ok(())
    }

    async fn connected(&self) -> Result<tokio::sync::mpsc::UnboundedSender<String>> {
        if let Some(why) = self.unavailable() {
            bail!(why);
        }
        let mut state = self.state.subscribe();
        // A server is given the time to set itself up, but an attempt that
        // fails says why at once: waiting changes nothing about it.
        let ssh = self.machine.as_deref().is_some_and(crate::ssh::is_ssh);
        let deadline = tokio::time::Instant::now() + if ssh { SSH_CONNECT_WAIT } else { CONNECT_WAIT };
        let mut waited = false;
        loop {
            if let Some(out) = self.out.lock().unwrap().clone() {
                return Ok(out);
            }
            let failed = match &*state.borrow_and_update() {
                ConnState::Failed(message) => Some(message.clone()),
                _ => None,
            };
            if let Some(message) = failed.as_ref().filter(|_| ssh && waited) {
                bail!("cannot reach {}: {message}", self.label());
            }
            waited = true;
            if tokio::time::timeout_at(deadline, state.changed()).await.is_err() {
                return Err(match failed {
                    Some(message) => anyhow!("cannot reach {}: {message}", self.label()),
                    None => anyhow!("timed out connecting to {}", self.label()),
                });
            }
        }
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let out = self.connected().await?;
        let id = self.next.fetch_add(1, Ordering::SeqCst).to_string();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending.lock().unwrap().insert(id.clone(), tx);
        let mut params = params;
        if self.service == crate::remote::SERVICE && params.is_object() && matches!(method, "session.create" | "exec" | "exec.start") {
            params["app_name"] = json!("Codey");
        }
        let msg = WireMsg::Request {
            id: id.clone(),
            method: method.into(),
            params,
        };
        if out.send(msg.to_json()).is_err() {
            self.pending.lock().unwrap().remove(&id);
            bail!("lost the connection to {}", self.label());
        }
        match tokio::time::timeout(CALL_TIMEOUT, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(anyhow!("lost the connection to {}", self.label())),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(anyhow!("{} did not answer `{method}`", self.label()))
            }
        }
    }
}

