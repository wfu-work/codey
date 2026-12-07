//! Local embedded agl daemon lifecycle and endpoint management.

use super::*;

// ---------------------------------------------------------------------------
// This machine's daemon
// ---------------------------------------------------------------------------

/// Where this machine's agl daemon listens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub port: u16,
    pub token: String,
}

impl Endpoint {
    pub fn url(&self) -> String {
        format!("ws://127.0.0.1:{}/ws?token={}", self.port, self.token)
    }
}

/// The daemon this process runs, once started.
pub(super) struct AgentHost {
    daemon: agl::daemon::EmbeddedDaemon,
    endpoint: Endpoint,
    auth_sync: tokio::task::JoinHandle<()>,
    #[cfg(target_os = "macos")]
    listener: tokio::task::JoinHandle<()>,
}

impl AgentHost {
    async fn shutdown(self) {
        self.auth_sync.abort();
        #[cfg(target_os = "macos")]
        self.listener.abort();
        self.daemon.shutdown().await;
    }
}

pub(super) static OWN: tokio::sync::Mutex<Option<AgentHost>> = tokio::sync::Mutex::const_new(None);
pub(super) static HOST: AtomicBool = AtomicBool::new(false);

/// Migrate sessions created before Codey supplied its own launcher.
/// The SDK reuses the saved app_name when reopening a session by name.
#[cfg(target_os = "macos")]
pub(super) fn brand_saved_sessions(path: &std::path::Path) -> Result<()> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    let mut sessions: Vec<Value> = serde_json::from_slice(&bytes)?;
    let mut changed = false;
    for session in &mut sessions {
        if session["name"].as_str().is_some_and(|name| name.starts_with("codey:") || name.starts_with("codeany:"))
            && session["app_name"].is_null()
        {
            session["app_name"] = json!("Codey");
            changed = true;
        }
    }
    if changed {
        agl::config::write_private(path, &serde_json::to_vec_pretty(&sessions)?)?;
    }
    Ok(())
}

pub(super) fn is_agl_daemon_cmdline(cmdline: &str) -> bool {
    let lower = cmdline.to_ascii_lowercase();
    let tokens: Vec<&str> = lower.split_whitespace().collect();
    tokens.windows(2).any(|pair| {
        let exe = pair[0].trim_matches(|c| c == '"' || c == '\'');
        let is_agl_bin = exe == "agl"
            || exe.ends_with("/agl")
            || exe.ends_with("\\agl")
            || exe == "agl.exe"
            || exe.ends_with("/agl.exe")
            || exe.ends_with("\\agl.exe");
        is_agl_bin && pair[1] == "daemon"
    })
}

#[cfg(unix)]
pub(super) fn reclaim_stray_agl_daemon() -> bool {
    let file = agl::config::daemon_file();
    let Ok(bytes) = std::fs::read(&file) else { return false };
    let Ok(info) = serde_json::from_slice::<Value>(&bytes) else { return false };
    let Some(pid) = info["pid"].as_u64().and_then(|p| u32::try_from(p).ok()) else { return false };
    if pid <= 1 || pid == std::process::id() || !crate::device_cli::pid_alive(pid) {
        return false;
    }
    let Ok(output) = crate::command("ps")
        .args(["-p", &pid.to_string(), "-o", "args="])
        .output()
    else {
        return false;
    };
    if !output.status.success() || !is_agl_daemon_cmdline(&String::from_utf8_lossy(&output.stdout)) {
        return false;
    }
    let Ok(raw_pid) = libc::pid_t::try_from(pid) else { return false };
    eprintln!(
        "codey: stopping standalone agl daemon pid {pid} holding {}",
        agl::config::home().display()
    );
    // SAFETY: `pid` was verified to be a standalone `agl daemon` owning our agent directory.
    unsafe {
        let _ = libc::kill(raw_pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while crate::device_cli::pid_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if crate::device_cli::pid_alive(pid) {
        // SAFETY: escalating to SIGKILL on the verified standalone `agl daemon`.
        unsafe {
            let _ = libc::kill(raw_pid, libc::SIGKILL);
        }
        let kill_deadline = Instant::now() + Duration::from_secs(3);
        while crate::device_cli::pid_alive(pid) && Instant::now() < kill_deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    if !crate::device_cli::pid_alive(pid) {
        let _ = std::fs::remove_file(&file);
        return true;
    }
    false
}

#[cfg(not(unix))]
pub(super) fn reclaim_stray_agl_daemon() -> bool {
    false
}

/// Only the process holding Codey's engine lock embeds the SDK. A
/// desktop connects through its core, even if another agent daemon happens
/// to be running under the same login.
pub async fn local_endpoint() -> Result<Endpoint> {
    anyhow::ensure!(HOST.load(Ordering::Acquire), "only the Codey service hosts agents");
    let mut own = OWN.lock().await;
    if let Some(d) = own.as_ref().filter(|d| d.daemon.is_running()) {
        return Ok(d.endpoint.clone());
    }
    if let Some(stopped) = own.take() {
        stopped.shutdown().await;
    }
    {
        let home = agl::config::home();
        let sdk_lock = match agl::daemon::HomeLock::acquire(&home, agl::daemon::HOME_LOCK_WAIT).await? {
            Some(lock) => Some(lock),
            None => {
                // `codey serve` already owns `engine.lock`, so if `daemon.lock`
                // is held it is usually a standalone `agl daemon` launched against
                // `~/.codey/agent` while Codey was down. Reclaim it and retry.
                let reclaimed = tokio::task::spawn_blocking(reclaim_stray_agl_daemon)
                    .await
                    .unwrap_or(false);
                if reclaimed {
                    agl::daemon::HomeLock::acquire(&home, agl::daemon::HOME_LOCK_WAIT).await?
                } else {
                    None
                }
            }
        };
        let _sdk_lock = sdk_lock.context("the Codey agent directory is busy")?;
        // A crash can leave a daemon.json whose PID is eventually reused.
        // With the SDK lock available and its recorded port refusing TCP,
        // the process described there cannot still be serving this home.
        let file = agl::config::daemon_file();
        if let Ok(bytes) = std::fs::read(&file)
            && let Ok(info) = serde_json::from_slice::<Value>(&bytes)
            && let Some(port) = info["port"].as_u64().and_then(|p| u16::try_from(p).ok())
            && tokio::time::timeout(
                Duration::from_secs(1),
                tokio::net::TcpStream::connect(("127.0.0.1", port)),
            )
            .await
            .is_ok_and(|res| res.is_err_and(|err| err.kind() == std::io::ErrorKind::ConnectionRefused))
        {
            std::fs::remove_file(file)?;
        }
        #[cfg(target_os = "macos")]
        brand_saved_sessions(&agl::config::sessions_path()).context("read Codey's saved agent sessions")?;
        migrate_legacy_sessions_for_isolation(
            &agl::config::sessions_path(),
            &agl::config::home().join("agents").join(".isolated-v1"),
        )
        .context("migrate saved agent sessions for isolation")?;
    }
    let port = std::env::var("CODEY_AGL_PORT").ok().and_then(|p| p.parse::<u16>().ok());
    #[cfg(target_os = "macos")]
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port.unwrap_or(0))).await?;
    sync_agent_homes();
    let cfg = agl::config::Config::load()?;
    let opts = agl::daemon::DaemonOptions {
        port: Some(if cfg!(target_os = "macos") { 0 } else { port.unwrap_or(0) }),
        parent_pid: None,
        token: Some(uuid::Uuid::new_v4().simple().to_string()),
    };
    let d = agl::daemon::spawn_embedded(cfg, opts)
        .await
        .context("the agent service failed to start")?;
    let endpoint = Endpoint { port: d.port, token: d.token.clone() };
    #[cfg(target_os = "macos")]
    let (endpoint, listener) = {
        // Older clients (including phones) call the SDK directly without an
        // app_name. Supply the same launcher at this machine's boundary.
        let published = Endpoint { port: listener.local_addr()?.port(), token: uuid::Uuid::new_v4().simple().to_string() };
        let path = format!("/ws?token={}", published.token);
        let upstream = endpoint.url();
        let listener = tokio::spawn(async move {
            loop {
                let (socket, _) = match listener.accept().await {
                    Ok(accepted) => accepted,
                    Err(err) => {
                        eprintln!("codey: agent proxy listener accept error: {err}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                let path = path.clone();
                let upstream = upstream.clone();
                tokio::spawn(async move {
                    let Ok(incoming) = accept_socket(socket, &path).await else { return };
                    let Ok((sdk, _)) = tokio_tungstenite::connect_async(upstream).await else { return };
                    relay(incoming, Box::new(sdk), branded_frame).await;
                });
            }
        });
        (published, listener)
    };
    let auth_sync = tokio::spawn(async {
        let mut interval = tokio::time::interval(Duration::from_secs(10));
        interval.tick().await;
        loop {
            interval.tick().await;
            sync_agent_homes();
        }
    });
    *own = Some(AgentHost {
        daemon: d,
        endpoint: endpoint.clone(),
        auth_sync,
        #[cfg(target_os = "macos")]
        listener,
    });
    Ok(endpoint)
}

/// Older protocol clients use the SDK without a product name. Keep
/// requests, their IDs and all unknown protocol fields intact.
#[cfg(target_os = "macos")]
pub(super) fn branded_frame(frame: Message) -> Message {
    let Message::Text(ref text) = frame else { return frame };
    let Ok(mut value) = serde_json::from_str::<Value>(text) else { return frame };
    match value["method"].as_str() {
        Some("session.create") if value["params"].is_object() => {
            value["params"]["app_name"] = json!("Codey");
            if let Some(agent) = value["params"]["agent"].as_str().map(str::to_string) {
                let existing: Vec<String> = value["params"]["extra_args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
                let iso_args = isolation_extra_args(&agent, &existing);
                if !iso_args.is_empty() {
                    let mut merged = existing;
                    merged.extend(iso_args);
                    value["params"]["extra_args"] = json!(merged);
                }
            }
        }
        Some("exec" | "exec.start") if value["params"].is_object() => {
            value["params"]["app_name"] = json!("Codey");
        }
        Some("tools.call") if value["params"]["name"] == "exec" && value["params"]["arguments"].is_object() => {
            value["params"]["arguments"]["app_name"] = json!("Codey");
        }
        _ => return frame,
    }
    Message::Text(value.to_string().into())
}

pub(super) type LocalSocket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

pub(super) async fn accept_socket(socket: tokio::net::TcpStream, expected_path: &str) -> Result<LocalSocket> {
    #[allow(clippy::result_large_err)]
    let check = |req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                 resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
        if req.uri().path_and_query().is_some_and(|p| p.as_str() == expected_path) {
            Ok(resp)
        } else {
            let mut denied = tokio_tungstenite::tungstenite::handshake::server::ErrorResponse::new(None);
            *denied.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::FORBIDDEN;
            Err(denied)
        }
    };
    Ok(tokio::time::timeout(Duration::from_secs(5), tokio_tungstenite::accept_hdr_async(socket, check)).await??)
}

pub(super) async fn relay(incoming: LocalSocket, upstream: crate::remote::Ws, transform: fn(Message) -> Message) {
    let (mut to_upstream, from_upstream) = upstream.split();
    let (mut to_client, from_client) = incoming.split();
    #[allow(clippy::result_large_err)]
    let map_frame = |r: std::result::Result<Message, tokio_tungstenite::tungstenite::Error>| r.map(transform);
    tokio::select! {
        _ = from_upstream.forward(&mut to_client) => {}
        _ = from_client.map(map_frame).forward(&mut to_upstream) => {}
    }
}

/// Initialize the SDK before publishing any of the core's endpoints.
pub fn start_local() -> Result<()> {
    init_agent_isolation();
    HOST.store(true, Ordering::Release);
    if let Err(err) = runtime().block_on(local_endpoint()) {
        HOST.store(false, Ordering::Release);
        return Err(err.context("start Codey's agent service"));
    }
    Ok(())
}

/// Stop the daemon this process runs, and every agent process it owns.
/// Leaves a daemon another Codey runs alone. Blocks for up to 5 seconds.
pub fn shutdown() {
    HOST.store(false, Ordering::Release);
    runtime().block_on(async {
        let Some(d) = OWN.lock().await.take() else { return };
        let _ = tokio::time::timeout(Duration::from_secs(5), d.shutdown()).await;
    });
}

