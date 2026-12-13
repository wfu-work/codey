//! Other devices, from an agent's shell.
//!
//! The agents run commands, so the way to reach the devices connected in
//! Settings → Devices is a command: `codey devices`, `codey send` and
//! `codey fetch`. The command is this binary; it asks the running app,
//! over a local socket (`cli.json` in Codey's home holds its port and a
//! token), and the app does the work over the link it already keeps with
//! each device, so the agent never holds a key.
//!
//! Moving a file follows the thread's access, as chosen under the input:
//! Full access and Auto edit move it, Ask first asks (once, or for the rest
//! of the thread), Read only refuses. Each new session of a thread on this
//! machine is told about the command (`briefing`).

use std::{
    collections::HashSet,
    io::{BufRead as _, BufReader, Write as _},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use futures::{
    StreamExt as _,
    channel::{mpsc, oneshot},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};

use crate::{
    agl_bridge,
    remote,
};

/// The most a file may weigh: what agl moves in one call.
const MAX_BYTES: u64 = 100 * 1024 * 1024;
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// What the command sends the app: one JSON line.
#[derive(Debug, Serialize, Deserialize)]
struct Request {
    token: String,
    #[serde(default)]
    thread: Option<u64>,
    #[serde(flatten)]
    command: Command,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    Devices,
    /// Another start of the app: show a window (see [`open_running`]).
    Window,
    CloseWindow,
    Desktop { method: String, params: Value },
    /// Open a persistent authenticated NDJSON RPC channel for reusing a single
    /// loopback TCP connection across desktop write/query calls (`act`, `devices.*`, …).
    DesktopRpc,
    /// Open a persistent NDJSON push stream of incremental desktop snapshots
    /// (authenticated once with `token`, zero per-update TCP handshakes).
    DesktopSubscribe {
        #[serde(default)]
        instance: String,
        #[serde(default)]
        since: u64,
        #[serde(default)]
        deltas: bool,
    },
    Shutdown,
    Authorize { device: String, action: Box<Command> },
    ApproveAutomation { kind: String, target: String, label: String, tool: String },
    /// Ask the device whose authorization code this is to connect.
    Pair { code: String },
    /// Whether the device asked accepted; this one shares itself once it has.
    PairCheck { public_key: String },
    /// An authorization code for another device to connect with.
    Invite,
    /// The devices asking to connect, and accepting one.
    Requests,
    Accept { query: String },
    /// A request to a device's `codey` service (`None`: this one's),
    /// answered with its JSON result. What `codey threads|run|…` use.
    Call {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<String>,
        method: String,
        #[serde(default)]
        params: Value,
    },
    /// `local` is absolute; `remote` is absolute or starts with `~/`.
    Send { device: String, local: PathBuf, remote: String },
    Fetch { device: String, remote: String, local: PathBuf },
}

#[derive(Debug, Serialize, Deserialize)]
struct RpcFrame {
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize, Deserialize)]
struct Reply {
    ok: bool,
    text: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Socket {
    port: u16,
    token: String,
}

fn socket_file() -> PathBuf {
    crate::paths::home().join("cli.json")
}

// ---- The command ---------------------------------------------------------

/// The subcommands this binary takes before it is an app.
pub fn is_command(arg: &str) -> bool {
    matches!(arg, "devices" | "send" | "fetch" | "pair" | "invite" | "requests" | "accept")
}

const USAGE: &str = "usage:
  codey devices
  codey send <device> <file> [destination, default ~/Downloads/]
  codey fetch <device> <path on the device> [local destination, default .]
  codey pair <authorization code>   connect this machine to a device (the code is in its Settings → Devices)
  codey invite                      an authorization code for another machine to connect here
  codey requests                    the devices asking to connect; codey accept <name or code>
options: --thread <id> (or CODEY_THREAD), the thread asking";

/// Run `codey devices|send|fetch …`; the exit code.
pub fn run_cli(args: &[String]) -> i32 {
    match cli(args) {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(err) => {
            eprintln!("codey: {err:#}");
            1
        }
    }
}

fn cli(args: &[String]) -> Result<String> {
    let mut thread = std::env::var("CODEY_THREAD").ok().and_then(|v| v.parse().ok());
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--thread" {
            thread = Some(it.next().and_then(|v| v.parse().ok()).ok_or_else(|| anyhow!("--thread takes a number"))?);
        } else if let Some(v) = arg.strip_prefix("--thread=") {
            thread = Some(v.parse().map_err(|_| anyhow!("--thread takes a number"))?);
        } else if arg == "-h" || arg == "--help" {
            return Ok(USAGE.into());
        } else {
            rest.push(arg.as_str());
        }
    }
    let cwd = std::env::current_dir().context("no current folder")?;
    let command = match rest.as_slice() {
        ["devices"] => Command::Devices,
        ["pair", code] => return pair(code),
        ["invite"] => Command::Invite,
        ["requests"] => Command::Requests,
        ["accept", query] => Command::Accept { query: query.to_string() },
        ["send", device, file, dest @ ..] if dest.len() <= 1 => {
            let local = absolute(&cwd, file);
            let meta = std::fs::metadata(&local).with_context(|| format!("cannot read {}", local.display()))?;
            if !meta.is_file() {
                bail!("{} is not a file (send one file at a time; zip a folder first)", local.display());
            }
            if meta.len() > MAX_BYTES {
                bail!("{} is larger than 100 MB", local.display());
            }
            let name = file_name(&local)?;
            Command::Send { device: device.to_string(), remote: remote_destination(dest.first().copied(), &name)?, local }
        }
        ["fetch", device, path, dest @ ..] if dest.len() <= 1 => {
            let name = path.rsplit('/').next().filter(|n| !n.is_empty() && *n != "~").ok_or_else(|| anyhow!("{path} names no file"))?;
            let local = absolute(&cwd, dest.first().copied().unwrap_or("."));
            let local = if local.is_dir() || dest.first().is_some_and(|d| d.ends_with('/')) { local.join(name) } else { local };
            Command::Fetch { device: device.to_string(), remote: path.to_string(), local }
        }
        _ => bail!("{USAGE}"),
    };
    request(thread, command)
}

/// Send `command` to the Codey running here (the app, or `codey
/// serve`); its answer.
fn request(thread: Option<u64>, command: Command) -> Result<String> {
    current_socket()?.request(thread, command)
}

fn current_socket() -> Result<Socket> {
        if crate::desktop_core::is_client() {
        // A restarted service publishes a new token. The desktop uses it
        // only after attach() has checked that service's build.
        return DESKTOP_ENDPOINT.lock().unwrap().clone()
            .context("Waiting for the Codey background service");
    }
    Socket::read(&socket_file())
}

fn request_window(thread: Option<u64>, command: Command) -> Result<String> {
    Socket::read_window(&window_file())?.request_with_not_running(thread, command, window_not_running)
}

fn not_running() -> anyhow::Error {
    anyhow!("Codey is not running here; open the app, or run `codey serve`")
}

fn window_not_running() -> anyhow::Error {
    anyhow!("no Codey window is listening")
}

impl Socket {
    fn read(path: &Path) -> Result<Self> {
        Self::read_with(path, not_running)
    }

    fn read_window(path: &Path) -> Result<Self> {
        Self::read_with(path, window_not_running)
    }

    fn read_with(path: &Path, missing: fn() -> anyhow::Error) -> Result<Self> {
        std::fs::read(path).ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or_else(missing)
    }

        pub fn desktop_call(&self, method: &str, params: Value) -> Result<Value> {
        let reply = self.request(None, Command::Desktop { method: method.into(), params })?;
        Ok(serde_json::from_str(&reply)?)
    }

    pub fn stop_core(&self) -> Result<()> {
        self.stop_core_with_pid(None)
    }

    pub fn stop_core_with_pid(&self, pid: Option<u32>) -> Result<()> {
        let pid = pid.or_else(|| {
            self.request(
                None,
                Command::Desktop {
                    method: "hello".into(),
                    params: Value::Null,
                },
            )
            .ok()
            .and_then(|reply| serde_json::from_str::<Value>(&reply).ok())
            .and_then(|info| info["pid"].as_u64())
            .and_then(|p| u32::try_from(p).ok())
        }).or_else(|| crate::serve::recorded_owner().map(|(p, _)| p));

        let shutdown_sent = self.request(None, Command::Shutdown);
        if shutdown_sent.is_ok() {
            // Acknowledging the request precedes draining the SDK, flushing the DB,
            // and final process exit. Wait until the old process exits or a
            // replacement service takes over so launchd/systemd do not treat a
            // subsequent restart as a no-op while the previous process tears down.
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let mut unlocked_at: Option<std::time::Instant> = None;
            loop {
                // A replacement service has already started and published its own socket.
                if Socket::read(&socket_file()).is_ok_and(|current| current != *self) {
                    return Ok(());
                }
                // The old PID has exited (even if launchd already restarted a replacement
                // that re-acquired engine.lock before publishing its new cli.json).
                if pid.is_some_and(|p| !pid_alive(p)) {
                    return Ok(());
                }
                if crate::serve::lock().is_ok() {
                    if pid.is_none_or(|pid| !pid_alive(pid)) {
                        return Ok(());
                    }
                    let since = *unlocked_at.get_or_insert_with(std::time::Instant::now);
                    // Guard against an unreaped zombie or PID reuse keeping kill(0) alive.
                    if since.elapsed() >= Duration::from_secs(3) {
                        return Ok(());
                    }
                }
                if std::time::Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        if let Some(pid) = pid {
            eprintln!(
                "codey: background service pid {pid} did not stop cleanly; terminating it"
            );
            terminate_service_pid(pid, Some(self))?;
            return Ok(());
        }
        shutdown_sent?;
        bail!("Codey has not finished shutting down")
    }

    fn request(&self, thread: Option<u64>, command: Command) -> Result<String> {
        self.request_with_not_running(thread, command, not_running)
    }

    fn request_with_not_running(
        &self,
        thread: Option<u64>,
        command: Command,
        on_connect_err: fn() -> anyhow::Error,
    ) -> Result<String> {
        let timeout = if matches!(command, Command::Shutdown | Command::Window | Command::CloseWindow) { Duration::from_secs(3) }
            else if matches!(&command, Command::Desktop { method, .. } if method == "hello" || method == "defer_restart") { Duration::from_secs(2) }
            else if matches!(&command, Command::Desktop { method, .. } if method == "snapshot" || method == "act") { Duration::from_secs(30) }
            else { TRANSFER_TIMEOUT + Duration::from_secs(30) };
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], self.port));
        let mut stream = std::net::TcpStream::connect_timeout(&addr, timeout.min(Duration::from_secs(3)))
            .map_err(|_| on_connect_err())?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        let request = Request { token: self.token.clone(), thread, command };
        let mut line = serde_json::to_vec(&request)?;
        line.push(b'\n');
        stream.write_all(&line)?;
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply)?;
        let reply: Reply = serde_json::from_str(&reply).map_err(|_| anyhow!("Codey closed the connection"))?;
        if reply.ok { Ok(reply.text) } else { Err(anyhow!(reply.text)) }
    }
}

#[cfg(unix)]
pub fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 checks process existence without delivering a signal.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(not(unix))]
pub fn pid_alive(_pid: u32) -> bool {
    false
}

fn is_codey_serve_cmdline(cmdline: &str) -> bool {
    let lower = cmdline.to_ascii_lowercase();
    let tokens: Vec<&str> = lower.split_whitespace().collect();
    tokens.windows(2).any(|pair| {
        let exe = pair[0].trim_matches(|c| c == '"' || c == '\'');
        let is_codey_bin = exe == "codey"
            || exe.ends_with("/codey")
            || exe.ends_with("\\codey")
            || exe == "codey.exe"
            || exe.ends_with("/codey.exe")
            || exe.ends_with("\\codey.exe");
        is_codey_bin && pair[1] == "serve"
    })
}

#[cfg(unix)]
fn is_codey_serve_process(pid: u32) -> bool {
    if pid <= 1 || pid == std::process::id() {
        return false;
    }
    let Ok(output) = crate::command("ps")
        .args(["-p", &pid.to_string(), "-o", "args="])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    is_codey_serve_cmdline(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(not(unix))]
fn is_codey_serve_process(_pid: u32) -> bool {
    false
}

#[cfg(unix)]
fn wait_for_pid_exit(pid: u32, max_wait: Duration) -> bool {
    let deadline = std::time::Instant::now() + max_wait;
    loop {
        if !pid_alive(pid) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Terminate an unresponsive `codey serve` process (`SIGTERM`, then `SIGKILL`
/// if it is deadlocked inside a signal handler or teardown), after verifying
/// that the PID genuinely belongs to `codey serve`.
pub fn terminate_service_pid(pid: u32, stale_socket: Option<&Socket>) -> Result<()> {
    let cleanup = |stale: Option<&Socket>| {
        crate::serve::remove_pid_file_if_pid(pid);
        crate::sync::remove_core_file_if_pid(pid);
        if let Some(expected) = stale {
            remove_socket_if_matching(&socket_file(), expected);
        } else if crate::serve::lock().is_ok() {
            let _ = std::fs::remove_file(socket_file());
        }
    };

    if !pid_alive(pid) {
        cleanup(stale_socket);
        return Ok(());
    }
    anyhow::ensure!(
        is_codey_serve_process(pid),
        "refusing to terminate pid {pid}: process is not a Codey background service"
    );

    #[cfg(unix)]
    {
        let raw_pid = libc::pid_t::try_from(pid).context("invalid service pid")?;
        // SAFETY: `pid` was verified to be an owned `codey serve` process.
        unsafe {
            let _ = libc::kill(raw_pid, libc::SIGTERM);
        }
        if !wait_for_pid_exit(pid, Duration::from_secs(3)) {
            eprintln!(
                "codey: background service pid {pid} did not exit after SIGTERM; sending SIGKILL"
            );
            // SAFETY: escalating to SIGKILL on the verified `codey serve` process.
            unsafe {
                let _ = libc::kill(raw_pid, libc::SIGKILL);
            }
            if !wait_for_pid_exit(pid, Duration::from_secs(3)) {
                bail!("background service pid {pid} did not exit after SIGKILL");
            }
        }
    }

    cleanup(stale_socket);
    Ok(())
}

static DESKTOP_ENDPOINT: Mutex<Option<Socket>> = Mutex::new(None);
static DESKTOP_RPC: Mutex<Option<PersistentRpc>> = Mutex::new(None);

fn desktop_rpc_timeout(method: &str) -> Duration {
    if matches!(method, "hello" | "act" | "defer_restart") {
        Duration::from_secs(2)
    } else if method == "snapshot" {
        Duration::from_secs(30)
    } else {
        TRANSFER_TIMEOUT + Duration::from_secs(30)
    }
}

/// Persistent keep-alive loopback RPC connection for desktop writes & queries.
/// Authenticates once via `Command::DesktopRpc` and reuses one `TCP_NODELAY`
/// socket across subsequent `act` / `snapshot` / `devices.*` calls.
struct PersistentRpc {
    socket: Socket,
    reader: BufReader<std::net::TcpStream>,
    writer: std::net::TcpStream,
}

impl PersistentRpc {
    fn connect(socket: Socket) -> Result<Self> {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], socket.port));
        let stream = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(3))
            .map_err(|_| not_running())?;
        let _ = stream.set_nodelay(true);
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        stream.set_write_timeout(Some(Duration::from_secs(3)))?;
        let mut writer = stream.try_clone()?;
        let mut reader = BufReader::new(stream);
        let handshake = Request {
            token: socket.token.clone(),
            thread: None,
            command: Command::DesktopRpc,
        };
        let mut line = serde_json::to_vec(&handshake)?;
        line.push(b'\n');
        writer.write_all(&line)?;
        writer.flush()?;
        let mut ack = String::new();
        reader.read_line(&mut ack)?;
        let ack: Reply = serde_json::from_str(&ack)
            .map_err(|_| anyhow!("Codey closed the RPC connection"))?;
        if !ack.ok {
            bail!("{}", ack.text);
        }
        Ok(Self { socket, reader, writer })
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Result<Value, anyhow::Error>> {
        let timeout = desktop_rpc_timeout(method);
        self.writer.set_write_timeout(Some(timeout))?;
        self.reader.get_ref().set_read_timeout(Some(timeout))?;
        let frame = RpcFrame { method: method.to_string(), params };
        let mut line = serde_json::to_vec(&frame)?;
        line.push(b'\n');
        self.writer.write_all(&line)?;
        self.writer.flush()?;
        let mut raw = String::new();
        let read = self.reader.read_line(&mut raw)?;
        if read == 0 {
            bail!("Codey closed the RPC connection");
        }
        let reply: Reply = serde_json::from_str(&raw)
            .map_err(|_| anyhow!("Codey closed the RPC connection"))?;
        if reply.ok {
            Ok(Ok(serde_json::from_str(&reply.text)?))
        } else {
            Ok(Err(anyhow!(reply.text)))
        }
    }
}

pub fn desktop_hello() -> Result<(Socket, Value)> {
    let socket = Socket::read(&socket_file())?;
    let info = socket.desktop_call("hello", Value::Null)?;
    Ok((socket, info))
}

pub fn use_desktop_endpoint(socket: Socket) {
    *DESKTOP_ENDPOINT.lock().unwrap() = Some(socket);
    // Drop any cached persistent RPC connection tied to a previous service instance.
    *DESKTOP_RPC.lock().unwrap() = None;
}

/// Persistent push stream of incremental desktop snapshots over a single
/// authenticated loopback TCP connection (NDJSON `Reply` lines).
pub struct DesktopStream {
    rx: mpsc::UnboundedReceiver<Result<Option<crate::desktop_core::Snapshot>>>,
    task: tokio::task::JoinHandle<()>,
}

impl DesktopStream {
    /// Open a persistent snapshot stream against the currently attached desktop
    /// service endpoint, starting from `(instance, since)`.
        pub fn connect(instance: String, since: u64) -> Result<Self> {
        let socket = current_socket()?;
        Ok(Self::connect_socket(socket, instance, since))
    }

    pub fn connect_socket(socket: Socket, instance: String, since: u64) -> Self {
        let (tx, rx) = mpsc::unbounded();
        let task = agl_bridge::runtime().spawn(async move {
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], socket.port));
            let stream = match tokio::time::timeout(
                Duration::from_secs(3),
                tokio::net::TcpStream::connect(addr),
            )
            .await
            {
                Ok(Ok(stream)) => stream,
                Ok(Err(_)) | Err(_) => {
                    let _ = tx.unbounded_send(Err(not_running()));
                    return;
                }
            };
            let _ = stream.set_nodelay(true);
            let (read, mut write) = stream.into_split();
            let req = Request {
                token: socket.token,
                thread: None,
                command: Command::DesktopSubscribe { instance, since, deltas: true },
            };
            let mut line = match serde_json::to_vec(&req) {
                Ok(bytes) => bytes,
                Err(err) => {
                    let _ = tx.unbounded_send(Err(err.into()));
                    return;
                }
            };
            line.push(b'\n');
            if let Err(err) = write.write_all(&line).await {
                let _ = tx.unbounded_send(Err(err.into()));
                return;
            }
            let mut lines = tokio::io::BufReader::new(read).lines();
            loop {
                let next = tokio::time::timeout(Duration::from_secs(35), lines.next_line()).await;
                let raw = match next {
                    Ok(Ok(Some(raw))) => raw,
                    Ok(Ok(None)) => {
                        let _ = tx.unbounded_send(Err(anyhow!("Codey closed the stream")));
                        break;
                    }
                    Ok(Err(err)) => {
                        let _ = tx.unbounded_send(Err(err.into()));
                        break;
                    }
                    Err(_) => {
                        let _ = tx.unbounded_send(Err(anyhow!("Codey stream timed out")));
                        break;
                    }
                };
                let reply: Reply = match serde_json::from_str(&raw) {
                    Ok(reply) => reply,
                    Err(err) => {
                        let _ = tx.unbounded_send(Err(err.into()));
                        break;
                    }
                };
                if !reply.ok {
                    let _ = tx.unbounded_send(Err(anyhow!(reply.text)));
                    break;
                }
                let parsed: Result<Option<crate::desktop_core::Snapshot>> =
                    serde_json::from_str(&reply.text).map_err(Into::into);
                if tx.unbounded_send(parsed).is_err() {
                    break;
                }
            }
        });
        Self { rx, task }
    }

    pub async fn next(&mut self) -> Result<Option<crate::desktop_core::Snapshot>> {
        self.rx
            .next()
            .await
            .unwrap_or_else(|| Err(anyhow!("Codey stream stopped")))
    }
}

impl Drop for DesktopStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Management and desktop RPC are local-only. The peer sync service has
/// its own dispatcher and credentials.
///
/// Reuses a single persistent authenticated keep-alive connection when the
/// attached service advertises `rpc_session: true` (for non-blocking calls),
/// transparently reconnecting on socket reset and falling back to one-shot
/// connections for older services or long-polling waits.
pub fn desktop_call(method: &str, params: Value) -> Result<Value> {
    let long_poll = method == "snapshot" && params["wait"] == true;
    if !long_poll
        && crate::desktop_core::is_client()
        && crate::desktop_core::supports_rpc_session()
    {
        let socket = current_socket()?;
        return desktop_call_persistent(socket, method, params);
    }
    let reply = request(None, Command::Desktop { method: method.into(), params })?;
    Ok(serde_json::from_str(&reply)?)
}

fn desktop_call_persistent(socket: Socket, method: &str, params: Value) -> Result<Value> {
    let mut guard = DESKTOP_RPC.lock().unwrap();
    for attempt in 0..2 {
        let needs_connect = guard.as_ref().is_none_or(|rpc| rpc.socket != socket);
        if needs_connect {
            *guard = Some(PersistentRpc::connect(socket.clone())?);
        }
        let rpc = guard.as_mut().expect("connected persistent RPC");
        match rpc.call(method, params.clone()) {
            Ok(app_result) => return app_result,
            Err(io_err) => {
                // Transport dropped (e.g. idle reset or service restart): drop the
                // stale socket and retry once on a fresh keep-alive connection.
                *guard = None;
                if attempt == 1 {
                    return Err(io_err);
                }
            }
        }
    }
    unreachable!("persistent RPC retry loop always returns")
}

pub fn stop_core() -> Result<()> {
    current_socket()?.stop_core()
}

pub fn reopen_window() -> Result<()> {
    request_window(None, Command::Window).map(|_| ())
}

fn window_file() -> PathBuf {
    crate::paths::home().join("window.json")
}

pub enum WindowStartup {
    /// This process now owns the desktop window lock.
    Acquired(std::fs::File),
    /// Another desktop instance was already running and has been asked to show its window.
    Reopened,
}

const WINDOW_LOCK_WAIT: Duration = Duration::from_secs(12);
const WINDOW_LOCK_POLL: Duration = Duration::from_millis(150);

fn try_window_lock() -> Result<Option<std::fs::File>> {
    let home = crate::paths::home();
    std::fs::create_dir_all(&home)?;
    let path = home.join("window.lock");
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(err)) => {
            Err(err).with_context(|| format!("cannot lock {}", path.display()))
        }
    }
}

pub fn window_lock() -> Result<std::fs::File> {
    try_window_lock()?
        .ok_or_else(|| anyhow!("Another Codey window is already running"))
}

/// Acquire the desktop single-instance lock, or ask an already-running desktop
/// instance to show its window.
///
/// Retries briefly when `window.lock` is held while `window.json` is not yet
/// reachable — for example while a first launch is starting the background
/// service or while a closing/updating instance is finishing teardown.
pub fn acquire_or_reopen_window() -> Result<WindowStartup> {
    acquire_or_reopen_with(WINDOW_LOCK_WAIT, WINDOW_LOCK_POLL, try_window_lock, reopen_window)
}

fn acquire_or_reopen_with<L, R>(
    timeout: Duration,
    poll: Duration,
    mut try_lock: L,
    mut reopen: R,
) -> Result<WindowStartup>
where
    L: FnMut() -> Result<Option<std::fs::File>>,
    R: FnMut() -> Result<()>,
{
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(lock) = try_lock()? {
            return Ok(WindowStartup::Acquired(lock));
        }
        let err = match reopen() {
            Ok(()) => return Ok(WindowStartup::Reopened),
            Err(err) => err,
        };
        if std::time::Instant::now() >= deadline {
            bail!(
                "Another Codey instance is already starting or not responding ({err:#}).\n\nWait a moment and try again, or close the existing Codey process."
            );
        }
        std::thread::sleep(poll);
    }
}

static YIELD: OnceLock<tokio::sync::Notify> = OnceLock::new();
pub async fn yielded() {
    YIELD.get_or_init(tokio::sync::Notify::new).notified().await;
}

pub enum WindowAction { Show, Close }

/// Stop the service from the CLI. A desktop still watching the service
/// exits as well, so its reconnect loop cannot restart the stopped owner.
pub fn stop_from_cli() -> Result<()> {
    let _ = request_window(None, Command::CloseWindow);
    stop_core()
}

static WINDOWS: OnceLock<mpsc::UnboundedSender<WindowAction>> = OnceLock::new();

/// The devices, as `codey devices` lists them.
pub fn devices() -> Result<String> {
    request(None, Command::Devices)
}

/// Ask `device`'s `codey` service (`None`: this one's) through the
/// Codey running here; the JSON it answers.
pub fn call(device: Option<&str>, method: &str, params: Value) -> Result<Value> {
    let text = request(None, Command::Call { device: device.map(str::to_string), method: method.into(), params })?;
    Ok(serde_json::from_str(&text)?)
}

/// `codey pair <code>`: connect this machine to the device the
/// authorization code is from (its Settings → Devices), as the app does.
fn pair(code: &str) -> Result<String> {
    let offer: Value = serde_json::from_str(&request(None, Command::Pair { code: code.to_string() })?)?;
    let name = offer["name"].as_str().unwrap_or("the other device").to_string();
    println!("Asked {name} to connect. Accept it there; it shows the code {}", offer["code"].as_str().unwrap_or(""));
    let public_key = offer["public_key"].as_str().unwrap_or_default().to_string();
    let deadline = std::time::Instant::now() + Duration::from_secs(10 * 60);
    loop {
        std::thread::sleep(Duration::from_secs(2));
        let done = request(None, Command::PairCheck { public_key: public_key.clone() })?;
        if done == "true" {
            return Ok(format!("Connected to {name}: it can reach this machine now"));
        }
        if std::time::Instant::now() > deadline {
            bail!("{name} did not accept within 10 minutes");
        }
    }
}

fn absolute(cwd: &Path, path: &str) -> PathBuf {
    let path = match path.strip_prefix("~/") {
        Some(rest) => crate::paths::user_home().join(rest),
        None if path == "~" => crate::paths::user_home(),
        None => PathBuf::from(path),
    };
    if path.is_absolute() { path } else { cwd.join(path) }
}

pub fn file_name(path: &Path) -> Result<String> {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
        .ok_or_else(|| anyhow!("{} names no file", path.display()))
}

/// Where a sent file lands on the device: `dest` as given, or in it when it
/// is a folder (ends in `/`, or is the home or one of its usual folders).
fn remote_destination(dest: Option<&str>, name: &str) -> Result<String> {
    let dest = dest.unwrap_or("~/Downloads/");
    if !(dest.starts_with('/') || dest.starts_with("~/") || dest == "~") {
        bail!("a path on the other device starts with / or ~/ (got {dest})");
    }
    let folder = dest.ends_with('/')
        || matches!(dest.trim_end_matches('/'), "~" | "~/Downloads" | "~/Desktop" | "~/Documents");
    Ok(if folder {
        let base = if dest == "~" { "~/".to_string() } else { format!("{}/", dest.trim_end_matches('/')) };
        format!("{base}{name}")
    } else {
        dest.to_string()
    })
}

// ---- In the app ------------------------------------------------------------

/// A move the app's side must allow.
pub struct Ask {
    pub thread: Option<u64>,
    pub command: Command,
    pub device: String,
    pub reply: oneshot::Sender<Result<String, String>>,
}

pub fn is_always_allowed(thread_id: u64) -> bool {
    ALWAYS.lock().unwrap().as_ref().is_some_and(|s| s.contains(&thread_id))
}

pub fn mark_always_allowed(thread_id: u64) {
    ALWAYS.lock().unwrap().get_or_insert_with(HashSet::new).insert(thread_id);
}

static ASKS: OnceLock<mpsc::UnboundedSender<Ask>> = OnceLock::new();
/// Threads where "Always allow in this thread" was picked, until quit.
static ALWAYS: Mutex<Option<HashSet<u64>>> = Mutex::new(None);

/// Start the desktop window listener (`window.json`) synchronously before the
/// background service attach step so a second desktop launch during startup can
/// immediately signal this instance instead of failing on `window.lock`.
pub fn start_desktop_listener() -> Option<(mpsc::UnboundedReceiver<Ask>, mpsc::UnboundedReceiver<WindowAction>)> {
    let (ask_tx, asks) = mpsc::unbounded::<Ask>();
    if ASKS.set(ask_tx).is_err() {
        return None;
    }
    let (win_tx, windows) = mpsc::unbounded::<WindowAction>();
    let _ = WINDOWS.set(win_tx);
    let listener = match std::net::TcpListener::bind(("127.0.0.1", 0)) {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("codey: the desktop window listener could not bind: {err:#}");
            return Some((asks, windows));
        }
    };
    if let Err(err) = listener.set_nonblocking(true) {
        eprintln!("codey: the desktop window listener could not configure socket: {err:#}");
        return Some((asks, windows));
    }
    let port = match listener.local_addr() {
        Ok(addr) => addr.port(),
        Err(err) => {
            eprintln!("codey: the desktop window listener has no local address: {err:#}");
            return Some((asks, windows));
        }
    };
    let token = uuid::Uuid::new_v4().simple().to_string();
    let socket = Socket { port, token: token.clone() };
    if let Err(err) = write_socket_file(&window_file(), &socket) {
        eprintln!("codey: could not publish window.json: {err:#}");
        return Some((asks, windows));
    }
    *WINDOW_SOCKET.lock().unwrap() = Some(socket);
    let handle = agl_bridge::runtime().spawn(async move {
        match tokio::net::TcpListener::from_std(listener) {
            Ok(listener) => accept_loop(listener, token, true).await,
            Err(err) => eprintln!("codey: the desktop window listener is unavailable: {err:#}"),
        }
    });
    *WINDOW_TASK.lock().unwrap() = Some(handle);
    Some((asks, windows))
}

/// Listen for the command with no window to ask the person: a file moves
/// when the thread asking may change files (Full access, Auto edit), and
/// is refused otherwise. For `codey serve`; run on the engine's thread.
pub fn start_headless(engine: crate::rt::Model<crate::hub::Engine>) {
    let Some(mut asks) = listen(false) else { return };
    tokio::task::spawn_local(async move {
        while let Some(ask) = asks.next().await {
            let access = engine.read(|e| {
                let shared = e.shared();
                let s = shared.borrow();
                ask.thread.and_then(|id| s.thread(id).map(|t| t.access.clone()))
            });
            let answer = match access.as_deref() {
                Some("full" | "edit") => Ok("allow".into()),
                Some(access) if crate::threads::access_is_read_only(access) => {
                    Err("this thread is read only".into())
                }
                _ => {
                    // The desktop owns the prompt. Never block the engine
                    // thread while waiting for the user's decision.
                    tokio::task::spawn_blocking(move || {
                        let result = request_window(ask.thread, Command::Authorize {
                            device: ask.device, action: Box::new(ask.command),
                        }).map_err(|e| format!("a Codey window must approve this transfer: {e}"));
                        let _ = ask.reply.send(result);
                    });
                    continue;
                }
            };
            let _ = ask.reply.send(answer);
        }
    });
}

static HEADLESS_SOCKET: Mutex<Option<Socket>> = Mutex::new(None);
static HEADLESS_TASK: Mutex<Option<tokio::task::JoinHandle<()>>> = Mutex::new(None);
static WINDOW_SOCKET: Mutex<Option<Socket>> = Mutex::new(None);
static WINDOW_TASK: Mutex<Option<tokio::task::JoinHandle<()>>> = Mutex::new(None);

fn write_socket_file(path: &Path, socket: &Socket) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let bytes = serde_json::to_vec(socket)?;
    let mut last_err = None;
    for attempt in 0..5 {
        match agl::config::write_private(path, &bytes) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_err = Some(err);
                #[cfg(windows)]
                {
                    let _ = std::fs::remove_file(path);
                }
                if attempt < 4 {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let _ = std::fs::remove_file(tmp);
    Err(last_err.unwrap_or_else(|| anyhow!("write {}", path.display())))
}

fn remove_socket_if_matching(path: &Path, expected: &Socket) {
    if Socket::read(path).ok().as_ref() == Some(expected) {
        let _ = std::fs::remove_file(path);
    }
}

/// Stop accepting local CLI/desktop connections and remove `cli.json` if it
/// still points to this service.
pub fn stop_headless() {
    if let Some(task) = HEADLESS_TASK.lock().unwrap().take() {
        task.abort();
    }
    if let Some(socket) = HEADLESS_SOCKET.lock().unwrap().take() {
        remove_socket_if_matching(&socket_file(), &socket);
    }
}

/// Stop accepting local desktop window commands and remove `window.json` if it
/// still points to this desktop process.
pub fn stop_desktop_listener() {
    if let Some(task) = WINDOW_TASK.lock().unwrap().take() {
        task.abort();
    }
    if let Some(socket) = WINDOW_SOCKET.lock().unwrap().take() {
        remove_socket_if_matching(&window_file(), &socket);
    }
}

/// Serve the command; the person's say on moving files comes through the
/// receiver.
fn listen(window: bool) -> Option<mpsc::UnboundedReceiver<Ask>> {
    let (tx, rx) = mpsc::unbounded::<Ask>();
    if ASKS.set(tx).is_err() {
        return None;
    }
    let handle = agl_bridge::runtime().spawn(async move {
        if let Err(err) = serve(window).await {
            eprintln!("codey: the device command is unavailable: {err:#}");
        }
    });
    if !window {
        *HEADLESS_TASK.lock().unwrap() = Some(handle);
    }
    Some(rx)
}

async fn serve(window: bool) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let token = uuid::Uuid::new_v4().simple().to_string();
    let socket = Socket { port: listener.local_addr()?.port(), token: token.clone() };
    let path = if window { window_file() } else { socket_file() };
    write_socket_file(&path, &socket)?;
    if !window {
        *HEADLESS_SOCKET.lock().unwrap() = Some(socket);
    }
    accept_loop(listener, token, window).await;
    Ok(())
}

async fn accept_loop(listener: tokio::net::TcpListener, token: String, window: bool) {
    loop {
        let (stream, _) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(err) => {
                // Transient resource exhaustion (e.g. EMFILE/ENFILE) must not
                // permanently kill the control listener while the engine holds
                // engine.lock.
                eprintln!("codey: local control listener accept error: {err}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let token = token.clone();
        tokio::spawn(async move {
            let _ = stream.set_nodelay(true);
            let (read, mut write) = stream.into_split();
            let mut reader = tokio::io::BufReader::new(read);
            let mut line = String::new();
            if reader.read_line(&mut line).await.is_err() {
                return;
            }
            let mut stop = false;
            match serde_json::from_str::<Request>(&line) {
                Ok(r) if r.token == token => {
                    if !window {
                        match r.command {
                            Command::DesktopSubscribe { instance, since, deltas } => {
                                serve_desktop_stream(write, instance, since, deltas).await;
                                return;
                            }
                            Command::DesktopRpc => {
                                serve_desktop_rpc(reader, write).await;
                                return;
                            }
                            _ => {}
                        }
                    }
                    let reply = match if window {
                        handle_window(r.thread, r.command).await
                    } else if matches!(r.command, Command::Shutdown) {
                        stop = true;
                        Ok(String::new())
                    } else {
                        handle(r.thread, r.command).await
                    } {
                        Ok(text) => Reply { ok: true, text },
                        Err(err) => Reply { ok: false, text: format!("{err:#}") },
                    };
                    let mut out = serde_json::to_vec(&reply).unwrap_or_default();
                    out.push(b'\n');
                    let _ = write.write_all(&out).await;
                }
                _ => {
                    let reply = Reply { ok: false, text: "not a request from this Codey".into() };
                    let mut out = serde_json::to_vec(&reply).unwrap_or_default();
                    out.push(b'\n');
                    let _ = write.write_all(&out).await;
                }
            }
            if stop {
                YIELD.get_or_init(tokio::sync::Notify::new).notify_one();
            }
        });
    }
}

const STREAM_HEARTBEAT: Duration = Duration::from_secs(15);
const STREAM_COALESCE: Duration = Duration::from_millis(30);

async fn write_stream_reply(
    write: &mut tokio::net::tcp::OwnedWriteHalf,
    reply: &Reply,
) -> std::io::Result<()> {
    let mut out = serde_json::to_vec(reply).unwrap_or_default();
    out.push(b'\n');
    write.write_all(&out).await?;
    write.flush().await
}

/// Push incremental desktop snapshots over a single persistent TCP stream
/// whenever the engine revision clock advances, sending periodic heartbeats
/// while idle so dropped connections are detected without reconnecting.
async fn serve_desktop_stream(
    write: tokio::net::tcp::OwnedWriteHalf,
    instance: String,
    since: u64,
    deltas: bool,
) {
    let clock = crate::desktop_core::subscribe_clock();
    serve_desktop_stream_with(
        write,
        instance,
        since,
        deltas,
        clock,
        STREAM_HEARTBEAT,
        |inst, rev, use_deltas| async move {
            crate::desktop_core::request(
                "snapshot",
                json!({
                    "instance": inst,
                    "since": rev,
                    "deltas": use_deltas,
                    "wait": false,
                }),
            )
            .await
        },
    )
    .await;
}

async fn serve_desktop_stream_with<F, Fut>(
    mut write: tokio::net::tcp::OwnedWriteHalf,
    mut current_instance: String,
    mut current_since: u64,
    deltas: bool,
    mut clock: tokio::sync::watch::Receiver<u64>,
    heartbeat: Duration,
    mut fetch_snapshot: F,
) where
    F: FnMut(String, u64, bool) -> Fut,
    Fut: std::future::Future<Output = Result<Value>>,
{
    let mut first = true;
    loop {
        let rev_now = *clock.borrow_and_update();
        let needs_push = first
            || current_since == 0
            || current_instance != crate::desktop_core::core_state().instance()
            || rev_now != current_since;
        first = false;

        if needs_push {
            match fetch_snapshot(current_instance.clone(), current_since, deltas).await {
                Ok(value) => {
                    if let Some(inst) = value["instance"].as_str() {
                        current_instance = inst.to_string();
                    }
                    if let Some(rev) = value["revision"].as_u64() {
                        current_since = rev;
                    }
                    let reply = Reply { ok: true, text: value.to_string() };
                    if write_stream_reply(&mut write, &reply).await.is_err() {
                        break;
                    }
                }
                Err(err) => {
                    let reply = Reply { ok: false, text: format!("{err:#}") };
                    let _ = write_stream_reply(&mut write, &reply).await;
                    break;
                }
            }
        }

        if *clock.borrow_and_update() > current_since {
            tokio::time::sleep(STREAM_COALESCE).await;
            continue;
        }

        match tokio::time::timeout(heartbeat, clock.changed()).await {
            Ok(Ok(())) => {
                // Coalesce bursty streaming deltas from agents before pushing.
                tokio::time::sleep(STREAM_COALESCE).await;
            }
            Ok(Err(_)) => break,
            Err(_) => {
                let beat = Reply { ok: true, text: "null".into() };
                if write_stream_reply(&mut write, &beat).await.is_err() {
                    break;
                }
            }
        }
    }
}

/// Serve a persistent keep-alive desktop RPC channel over an already
/// authenticated loopback TCP socket (NDJSON `RpcFrame` -> `Reply`).
async fn serve_desktop_rpc(
    reader: tokio::io::BufReader<tokio::net::tcp::OwnedReadHalf>,
    write: tokio::net::tcp::OwnedWriteHalf,
) {
    serve_desktop_rpc_with(reader, write, |method, params| async move {
        handle_desktop_method(&method, params).await
    })
    .await;
}

async fn serve_desktop_rpc_with<F, Fut>(
    mut reader: tokio::io::BufReader<tokio::net::tcp::OwnedReadHalf>,
    mut write: tokio::net::tcp::OwnedWriteHalf,
    mut dispatch: F,
) where
    F: FnMut(String, Value) -> Fut,
    Fut: std::future::Future<Output = Result<Value>>,
{
    let ready = Reply { ok: true, text: "ready".into() };
    if write_stream_reply(&mut write, &ready).await.is_err() {
        return;
    }
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let reply = match serde_json::from_str::<RpcFrame>(&line) {
            Ok(frame) => match dispatch(frame.method, frame.params).await {
                Ok(value) => match serde_json::to_string(&value) {
                    Ok(text) => Reply { ok: true, text },
                    Err(err) => Reply { ok: false, text: format!("{err:#}") },
                },
                Err(err) => Reply { ok: false, text: format!("{err:#}") },
            },
            Err(err) => Reply { ok: false, text: format!("invalid RPC frame: {err}") },
        };
        if write_stream_reply(&mut write, &reply).await.is_err() {
            break;
        }
    }
}

async fn handle_desktop_method(method: &str, params: Value) -> Result<Value> {
    if method.starts_with("devices.") {
        crate::desktop_devices::serve(method, params).await
    } else if method.starts_with("imc.") {
        crate::imc::serve_desktop(method, params).await
    } else if method == "backend.open" {
        crate::agl_bridge::desktop_request(method, params).await
    } else {
        crate::desktop_core::request(method, params).await
    }
}

async fn handle_window(thread: Option<u64>, command: Command) -> Result<String> {
    match command {
        Command::Window | Command::CloseWindow => {
            let action = if matches!(command,Command::Window) { WindowAction::Show } else { WindowAction::Close };
            WINDOWS.get().context("window is starting")?.unbounded_send(action)?;
        }
        Command::Authorize { device, action } if matches!(*action, Command::Send { .. } | Command::Fetch { .. }) => {
            let (reply, receiver) = oneshot::channel();
            ASKS.get().context("window is starting")?.unbounded_send(Ask { thread, command: *action, device, reply })
                .map_err(|_| anyhow!("window closed"))?;
            return receiver.await?.map_err(|e| anyhow!(e));
        }
        Command::ApproveAutomation { .. } => {
            let (reply, receiver) = oneshot::channel();
            ASKS.get().context("window is starting")?.unbounded_send(Ask {
                thread,
                command,
                device: String::new(),
                reply,
            })
            .map_err(|_| anyhow!("window closed"))?;
            return receiver.await?.map_err(|e| anyhow!(e));
        }
        _ => bail!("unknown window request"),
    }
    Ok(String::new())
}

/// Ask an open Codey Desktop window to approve a browser site or Computer Use
/// app action, returning `"allow"`, `"allow_session"`, or `"allow_always"`.
pub async fn request_automation_approval(kind: &str, target: &str, label: &str, tool: &str) -> Result<String> {
    let cmd = Command::ApproveAutomation {
        kind: kind.to_string(),
        target: target.to_string(),
        label: label.to_string(),
        tool: tool.to_string(),
    };
    tokio::task::spawn_blocking(move || request_window(None, cmd))
        .await
        .map_err(|e| anyhow!("approval task failed: {e}"))?
}

async fn handle(thread: Option<u64>, command: Command) -> Result<String> {
    // What this Codey answers itself, without the devices.
    match &command {
        Command::Desktop { method, params } => {
            let value = handle_desktop_method(method, params.clone()).await?;
            return Ok(serde_json::to_string(&value)?);
        }
        Command::Call { device: None, method, params } => {
            return Ok(serde_json::to_string(&crate::sync::answer(method.clone(), params.clone()).await?)?);
        }
        Command::Pair { code } => {
            let offer = crate::peer::pair_with_code(code.clone()).await?;
            return Ok(json!({ "name": offer.name, "code": offer.code, "public_key": offer.public_key }).to_string());
        }
        Command::Invite => {
            // Another device connects through this one's sharing.
            if crate::peer::share() != Some(true) {
                crate::remote::set_hosting(true)?;
            }
            let code = crate::peer::new_invite();
            return Ok(format!("{code}\n\nOn the other machine: codey pair <this code> (or paste it in its Settings → Devices). It works for 10 minutes."));
        }
        Command::Requests => {
            let requests = crate::peer::requests();
            if requests.is_empty() {
                return Ok("No device is asking to connect".into());
            }
            return Ok(requests.iter().map(|r| format!("{}  code {}", r.name, r.code())).collect::<Vec<_>>().join("\n"));
        }
        Command::Accept { query } => {
            let q = query.to_lowercase();
            let requests = crate::peer::requests();
            let found: Vec<_> = requests.iter().filter(|r| r.name.to_lowercase() == q || r.public_key == *query || r.code() == *query).collect();
            let request = match found.as_slice() {
                [one] => *one,
                [] => bail!("no device named {query} is asking to connect (see `codey requests`)"),
                _ => bail!("several devices are called {query}; accept by code"),
            };
            let name = crate::peer::accept(&request.public_key).ok_or_else(|| anyhow!("that request is gone"))?;
            return Ok(format!("Connected to {name}"));
        }
        Command::PairCheck { public_key } => {
            let done = crate::peer::check(public_key).await?;
            // Connected: this machine serves itself to it from now on.
            if done && crate::peer::share() != Some(true) {
                crate::remote::set_hosting(true)?;
            }
            return Ok(done.to_string());
        }
        _ => {}
    }
    let devices: Vec<remote::Device> = {
        let mut devices: Vec<remote::Device> =
            remote::devices().await.unwrap_or_else(|_| remote::cached_devices()).into_iter().filter(|d| !d.is_self).collect();
        // Servers reached over SSH, by the name given them in Settings.
        devices.extend(crate::ssh::devices());
        devices
    };
    let (device, device_id) = match &command {
        Command::Devices => return Ok(list(&devices).await),
        Command::Pair { .. } | Command::PairCheck { .. } | Command::Invite | Command::Requests | Command::Accept { .. } => {
            unreachable!("answered above")
        }
        Command::Window | Command::CloseWindow | Command::Authorize { .. } | Command::ApproveAutomation { .. } | Command::Desktop { .. } | Command::DesktopRpc | Command::DesktopSubscribe { .. } | Command::Shutdown => bail!("unknown service request"),
        // The service, here or on another device: what it answers.
        Command::Call { device, method, params } => {
            let reply = match device {
                None => crate::sync::answer(method.clone(), params.clone()).await?,
                Some(query) => {
                    let d = find(&devices, query)?;
                    if !d.usable() {
                        bail!("{} cannot be reached now", d.name);
                    }
                    agl_bridge::backend_for(Some(&d.id), crate::sync::SERVICE).call(method, params.clone()).await?
                }
            };
            return Ok(serde_json::to_string(&reply)?);
        }
        Command::Send { device, .. } | Command::Fetch { device, .. } => {
            let d = find(&devices, device)?;
            if !d.usable() {
                bail!(
                    "{} cannot be reached now: it must be online, with “Share this machine” on in its Settings → Devices",
                    d.name
                );
            }
            (d.name.clone(), d.id.clone())
        }
    };
    // The person's say, through the app.
    let (tx, rx) = oneshot::channel();
    let asks = ASKS.get().ok_or_else(|| anyhow!("Codey is starting"))?;
    asks.unbounded_send(Ask { thread, command: command.clone(), device: device.clone(), reply: tx })
        .map_err(|_| anyhow!("Codey is closing"))?;
    rx.await.map_err(|_| anyhow!("Codey is closing"))?.map_err(|e| anyhow!(e))?;

    let backend = agl_bridge::backend(Some(&device_id));
    match command {
        Command::Send { local, remote, .. } => {
            let bytes = tokio::fs::read(&local).await.with_context(|| format!("cannot read {}", local.display()))?;
            let size = bytes.len();
            let call = backend.call(
                "fs.write",
                json!({ "path": remote, "content_base64": base64::engine::general_purpose::STANDARD.encode(bytes) }),
            );
            tokio::time::timeout(TRANSFER_TIMEOUT, call).await.map_err(|_| anyhow!("timed out"))??;
            Ok(format!("Sent {} ({}) to {device}: {remote}", local.display(), human_size(size)))
        }
        Command::Fetch { remote, local, .. } => {
            let call = backend.call("fs.read", json!({ "path": remote }));
            let reply = tokio::time::timeout(TRANSFER_TIMEOUT, call).await.map_err(|_| anyhow!("timed out"))??;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(reply["content_base64"].as_str().unwrap_or_default())
                .context("the device sent a broken file")?;
            if let Some(dir) = local.parent() {
                tokio::fs::create_dir_all(dir).await?;
            }
            tokio::fs::write(&local, &bytes).await.with_context(|| format!("cannot write {}", local.display()))?;
            Ok(format!("Fetched {remote} from {device} ({}) to {}", human_size(bytes.len()), local.display()))
        }
        _ => unreachable!(),
    }
}

/// A device by name (any case, or a unique start of it) or id.
fn find<'a>(devices: &'a [remote::Device], query: &str) -> Result<&'a remote::Device> {
    let q = query.trim().to_lowercase();
    if let Some(d) = devices.iter().find(|d| d.name.to_lowercase() == q || d.id == query) {
        return Ok(d);
    }
    let starts: Vec<_> = devices.iter().filter(|d| d.name.to_lowercase().starts_with(&q)).collect();
    match starts.as_slice() {
        [d] => Ok(d),
        [] => {
            let names: Vec<_> = devices.iter().map(|d| d.name.as_str()).collect();
            if names.is_empty() {
                bail!("no other devices are connected (Settings → Devices)")
            }
            bail!("no device called “{query}”; connected: {}", names.join(", "))
        }
        many => bail!("“{query}” could be {}", many.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(" or ")),
    }
}

async fn list(devices: &[remote::Device]) -> String {
    if devices.is_empty() {
        return "No other devices are connected (Settings → Devices in Codey).".into();
    }
    let mut out = format!("This device: {}\n", remote::this_name());
    for d in devices {
        let state = if d.usable() {
            "online, files can be sent and fetched"
        } else if d.online() {
            "online, not sharing (turn on “Share this machine” there)"
        } else {
            "offline"
        };
        out.push_str(&format!("\n{} ({state})\n", d.name));
        if !d.usable() {
            continue;
        }
        let workspaces = tokio::time::timeout(Duration::from_secs(8), crate::sync::device_workspaces(d.id.clone())).await;
        match workspaces {
            Ok(Ok(list)) if !list.is_empty() => {
                for w in list {
                    out.push_str(&format!("  workspace “{}”\n", w.title));
                    for p in &w.projects {
                        out.push_str(&format!("    {}\n", p.display()));
                    }
                }
            }
            Ok(Ok(_)) => out.push_str("  no workspaces\n"),
            _ => out.push_str("  workspaces unavailable\n"),
        }
    }
    out.trim_end().to_string()
}

fn human_size(bytes: usize) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1 << 20) as f64),
        b if b >= 1 << 10 => format!("{:.1} KB", b as f64 / 1024.),
        b => format!("{b} B"),
    }
}


/// What a new session of thread `id` on this machine is told, when other
/// devices are connected: their names and the command.
pub fn briefing(id: u64, devices: &[String]) -> Option<String> {
    if devices.is_empty() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let exe = shell_quote(&exe.to_string_lossy());
    Some(format!(
        "<codey-devices>\n\
         Codey on this computer is connected to other devices: {names}. \
         Use this command for them (not scp, ssh or Tailscale):\n\
         - {exe} devices --thread {id}   (lists them, whether they are reachable, and their workspaces and project folders)\n\
         - {exe} send --thread {id} <device> <file> [destination]   (destination absolute or ~/…, default ~/Downloads/; end a folder with /)\n\
         - {exe} fetch --thread {id} <device> <path there> [local destination]\n\
         One file of up to 100 MB at a time (zip a folder first). Moving a file may wait for the person to allow it.\n\
         </codey-devices>\n\n",
        names = devices.join(", "),
    ))
}

fn shell_quote(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c)) {
        s.to_string()
    } else if cfg!(windows) {
        format!("& \"{s}\"")
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        Socket, WindowStartup, acquire_or_reopen_with, is_codey_serve_cmdline, pid_alive,
        remote_destination, remove_socket_if_matching, write_socket_file,
    };

    fn temp_lock_file() -> (std::path::PathBuf, std::fs::File) {
        let dir = std::env::temp_dir().join(format!("codey-lock-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("window.lock"))
            .unwrap();
        (dir, file)
    }

    #[test]
    fn window_startup_retries_reopen_while_first_instance_starts() {
        let mut lock_calls = 0usize;
        let mut reopen_calls = 0usize;
        let result = acquire_or_reopen_with(
            Duration::from_secs(2),
            Duration::from_millis(5),
            || {
                lock_calls += 1;
                Ok(None)
            },
            || {
                reopen_calls += 1;
                if reopen_calls < 3 {
                    anyhow::bail!("no Codey window is listening");
                }
                Ok(())
            },
        )
        .unwrap();
        assert!(matches!(result, WindowStartup::Reopened));
        assert_eq!(lock_calls, 3);
        assert_eq!(reopen_calls, 3);
    }

    #[test]
    fn window_startup_acquires_lock_after_exiting_instance_releases_it() {
        let (dir, file) = temp_lock_file();
        let mut file = Some(file);
        let mut attempts = 0usize;
        let result = acquire_or_reopen_with(
            Duration::from_secs(2),
            Duration::from_millis(5),
            || {
                attempts += 1;
                if attempts < 3 {
                    Ok(None)
                } else {
                    Ok(file.take())
                }
            },
            || anyhow::bail!("no Codey window is listening"),
        )
        .unwrap();
        assert!(matches!(result, WindowStartup::Acquired(_)));
        assert_eq!(attempts, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn window_startup_fails_fast_on_lock_io_error() {
        let mut reopen_calls = 0usize;
        let err = acquire_or_reopen_with(
            Duration::from_secs(5),
            Duration::from_millis(5),
            || anyhow::bail!("permission denied"),
            || {
                reopen_calls += 1;
                Ok(())
            },
        )
        .err()
        .unwrap();
        assert!(err.to_string().contains("permission denied"));
        assert_eq!(reopen_calls, 0);
    }

    #[test]
    fn window_startup_timeout_reports_desktop_specific_error() {
        let err = acquire_or_reopen_with(
            Duration::from_millis(20),
            Duration::from_millis(5),
            || Ok(None),
            || anyhow::bail!("no Codey window is listening"),
        )
        .err()
        .unwrap();
        let msg = format!("{err:#}");
        assert!(msg.contains("Another Codey instance"));
        assert!(msg.contains("no Codey window is listening"));
        assert!(!msg.contains("codey serve"));
    }

    #[test]
    fn write_socket_file_overwrites_existing_entry() {
        let dir = std::env::temp_dir().join(format!("codey-sock-test-{}", uuid::Uuid::new_v4()));
        let path = dir.join("window.json");
        let first = Socket { port: 11111, token: "first".into() };
        let second = Socket { port: 22222, token: "second".into() };

        write_socket_file(&path, &first).unwrap();
        assert!(Socket::read_window(&path).unwrap() == first);

        write_socket_file(&path, &second).unwrap();
        assert!(Socket::read_window(&path).unwrap() == second);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn serve_cmdline_verification_matches_only_codey_serve() {
        assert!(is_codey_serve_cmdline("/Applications/Codey.app/Contents/MacOS/codey serve"));
        assert!(is_codey_serve_cmdline(
            "/Users/me/Codey Dev.app/Contents/MacOS/codey serve"
        ));
        assert!(is_codey_serve_cmdline("codey serve"));
        assert!(!is_codey_serve_cmdline("/Applications/Codey.app/Contents/MacOS/codey"));
        assert!(!is_codey_serve_cmdline(
            "/Applications/Codey.app/Contents/MacOS/codey __held /bin/sh"
        ));
        assert!(!is_codey_serve_cmdline("zsh -c 'echo codey && python3 serve'"));
    }

    #[test]
    fn sent_files_land_in_folders() {
        assert_eq!(remote_destination(None, "a.apk").unwrap(), "~/Downloads/a.apk");
        assert_eq!(remote_destination(Some("~/Desktop"), "a.apk").unwrap(), "~/Desktop/a.apk");
        assert_eq!(remote_destination(Some("/tmp/x/"), "a.apk").unwrap(), "/tmp/x/a.apk");
        assert_eq!(remote_destination(Some("~"), "a.apk").unwrap(), "~/a.apk");
        assert_eq!(remote_destination(Some("~/b.apk"), "a.apk").unwrap(), "~/b.apk");
        assert!(remote_destination(Some("rel/path"), "a.apk").is_err());
    }

    #[test]
    fn socket_cleanup_only_removes_matching_entry() {
        let dir = std::env::temp_dir().join(format!("codey-cli-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cli.json");
        let ours = Socket { port: 12345, token: "old-token".into() };
        let newer = Socket { port: 12346, token: "new-token".into() };

        std::fs::write(&path, serde_json::to_vec(&newer).unwrap()).unwrap();
        remove_socket_if_matching(&path, &ours);
        assert_eq!(Socket::read(&path).unwrap().token, "new-token");

        remove_socket_if_matching(&path, &newer);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn pid_alive_tracks_current_and_exited_process() {
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(0));
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let child_pid = child.id();
        let _ = child.wait().unwrap();
        assert!(!pid_alive(child_pid));
    }

    #[tokio::test]
    async fn desktop_stream_pushes_updates_and_heartbeats_over_single_connection() {
        use tokio::io::AsyncBufReadExt as _;

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = "stream-test-token".to_string();
        let (clock_tx, clock_rx) = tokio::sync::watch::channel(1u64);
        let server_token = token.clone();
        let instance_id = crate::desktop_core::core_state().instance().to_string();
        let server_instance = instance_id.clone();

        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, write) = stream.into_split();
            let mut line = String::new();
            tokio::io::BufReader::new(read).read_line(&mut line).await.unwrap();
            let req: super::Request = serde_json::from_str(&line).unwrap();
            assert_eq!(req.token, server_token);
            let super::Command::DesktopSubscribe { instance, since, deltas } = req.command else {
                panic!("expected DesktopSubscribe");
            };
            assert!(deltas);
            let clock_for_fetch = clock_rx.clone();
            super::serve_desktop_stream_with(
                write,
                instance,
                since,
                deltas,
                clock_rx,
                std::time::Duration::from_millis(80),
                move |_inst, _rev, _deltas| {
                    let rev = *clock_for_fetch.borrow();
                    let inst = server_instance.clone();
                    async move {
                        let snap = crate::desktop_core::Snapshot {
                            name: "test".into(),
                            instance: inst,
                            revision: rev,
                            reset: false,
                            events: Vec::new(),
                            order: Vec::new(),
                            threads: Vec::new(),
                            prefixes: Default::default(),
                            prefs: serde_json::json!({}),
                            workspaces: Vec::new(),
                            tasks: Vec::new(),
                            bots: Vec::new(),
                            groups: Vec::new(),
                            running: Default::default(),
                            member_turns: Default::default(),
                            active_peer_exchanges: Default::default(),
                            pending: Default::default(),
                            group_queued: Default::default(),
                            notes: Default::default(),
                            unread: Default::default(),
                            unloaded_remote: Default::default(),
                            loading_remote: Default::default(),
                            load_errors: Default::default(),
                            steer: Default::default(),
                            background: Default::default(),
                            seen_at: Default::default(),
                            hosts: Vec::new(),
                            agents: Vec::new(),
                            reach: Default::default(),
                            bots_unsupported: Default::default(),
                        };
                        Ok(serde_json::to_value(snap).unwrap())
                    }
                },
            )
            .await;
        });

        let mut client = super::DesktopStream::connect_socket(
            Socket { port, token },
            instance_id.clone(),
            0,
        );
        // 1. Immediate initial snapshot (revision 1).
        let first = client.next().await.unwrap().expect("initial snapshot");
        assert_eq!(first.revision, 1);

        // 2. Idle period produces a heartbeat (`Ok(None)`) without closing the socket.
        let beat = client.next().await.unwrap();
        assert!(beat.is_none());

        // 3. Bumping the revision clock pushes a fresh snapshot immediately over the same socket.
        clock_tx.send(2).unwrap();
        let second = loop {
            if let Some(snap) = client.next().await.unwrap() {
                break snap;
            }
        };
        assert_eq!(second.revision, 2);
        assert_eq!(second.instance, instance_id);
    }

    #[tokio::test]
    async fn desktop_rpc_session_reuses_single_connection_for_multiple_calls() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::io::AsyncBufReadExt as _;

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = "rpc-test-token".to_string();
        let accepts = Arc::new(AtomicUsize::new(0));
        let server_accepts = accepts.clone();
        let server_token = token.clone();

        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                server_accepts.fetch_add(1, Ordering::SeqCst);
                let expected = server_token.clone();
                tokio::spawn(async move {
                    let (read, write) = stream.into_split();
                    let mut reader = tokio::io::BufReader::new(read);
                    let mut line = String::new();
                    reader.read_line(&mut line).await.unwrap();
                    let req: super::Request = serde_json::from_str(&line).unwrap();
                    assert_eq!(req.token, expected);
                    assert!(matches!(req.command, super::Command::DesktopRpc));
                    super::serve_desktop_rpc_with(reader, write, |method, params| async move {
                        if method == "fail" {
                            anyhow::bail!("simulated error");
                        }
                        Ok(serde_json::json!({ "echo_method": method, "n": params["n"] }))
                    })
                    .await;
                });
            }
        });

        let socket = Socket { port, token };
        let result = tokio::task::spawn_blocking(move || {
            let mut client = super::PersistentRpc::connect(socket).unwrap();
            for n in 0..5u64 {
                let value = client.call("act", serde_json::json!({ "n": n })).unwrap().unwrap();
                assert_eq!(value["echo_method"], "act");
                assert_eq!(value["n"], n);
            }
            // Application error returns Err without tearing down the keep-alive socket.
            let err = client.call("fail", serde_json::json!({})).unwrap().unwrap_err();
            assert!(err.to_string().contains("simulated error"));
            // Subsequent call still works over the same connection.
            let after = client.call("act", serde_json::json!({ "n": 99 })).unwrap().unwrap();
            assert_eq!(after["n"], 99);
        })
        .await;
        result.unwrap();
        assert_eq!(accepts.load(Ordering::SeqCst), 1);
    }
}
