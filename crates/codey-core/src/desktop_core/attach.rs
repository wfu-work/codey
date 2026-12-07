//! Desktop-to-service attachment, build compatibility checks, hung-service recovery,
//! and deferred zero-disruption upgrade handoff.

use super::*;

/// Encapsulated desktop attachment and upgrade handoff state.
/// Can be instantiated standalone in unit tests without mutating process globals.
pub struct AttachState {
    pending_upgrade: Mutex<Option<PendingServiceUpgrade>>,
    attach_lock: Mutex<()>,
    supports_stream: AtomicBool,
    supports_rpc_session: AtomicBool,
}

impl AttachState {
    pub fn new() -> Self {
        Self {
            pending_upgrade: Mutex::new(None),
            attach_lock: Mutex::new(()),
            supports_stream: AtomicBool::new(false),
            supports_rpc_session: AtomicBool::new(false),
        }
    }

    pub fn supports_stream(&self) -> bool {
        self.supports_stream.load(Ordering::Acquire)
    }

    pub fn set_supports_stream(&self, supported: bool) {
        self.supports_stream.store(supported, Ordering::Release);
    }

    pub fn supports_rpc_session(&self) -> bool {
        self.supports_rpc_session.load(Ordering::Acquire)
    }

    pub fn set_supports_rpc_session(&self, supported: bool) {
        self.supports_rpc_session.store(supported, Ordering::Release);
    }

    pub fn pending_upgrade(&self) -> Option<PendingServiceUpgrade> {
        self.pending_upgrade.lock().unwrap().clone()
    }

    pub fn set_pending_upgrade(&self, status: Option<PendingServiceUpgrade>) {
        *self.pending_upgrade.lock().unwrap() = status;
    }

    pub fn set_pending_upgrade_switching(&self, switching: bool) {
        if let Some(pending) = self.pending_upgrade.lock().unwrap().as_mut() {
            pending.switching = switching;
        }
    }
}

impl Default for AttachState {
    fn default() -> Self {
        Self::new()
    }
}

static ATTACH_STATE: LazyLock<AttachState> = LazyLock::new(AttachState::new);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BuildDecision {
    /// Use the running service as-is (exact match, or compatible newer release).
    Use,
    /// Running service is an older version with the same protocol:
    /// can defer replacement while it has active local work.
    UpgradeCompatible,
    /// Running service is an older version with an older protocol:
    /// must be replaced before this desktop can talk to it.
    UpgradeIncompatible,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingServiceUpgrade {
    pub running_version: String,
    pub target_version: String,
    pub pid: Option<u32>,
    pub server_managed: bool,
    pub switching: bool,
}


pub fn supports_stream() -> bool {
    ATTACH_STATE.supports_stream()
}

fn set_supports_stream(supported: bool) {
    ATTACH_STATE.set_supports_stream(supported);
}

pub fn supports_rpc_session() -> bool {
    ATTACH_STATE.supports_rpc_session()
}

fn set_supports_rpc_session(supported: bool) {
    ATTACH_STATE.set_supports_rpc_session(supported);
}

pub fn pending_upgrade() -> Option<PendingServiceUpgrade> {
    ATTACH_STATE.pending_upgrade()
}

fn set_pending_upgrade(status: Option<PendingServiceUpgrade>) {
    ATTACH_STATE.set_pending_upgrade(status);
}

pub fn set_pending_upgrade_switching(switching: bool) {
    ATTACH_STATE.set_pending_upgrade_switching(switching);
}

/// A package upgrade follows the service manager's normal restart path.
/// Equal-version preview builds may be unrelated, with active work in
/// either one. Only the same build can supply this desktop's sessions.
pub(super) fn classify_running_build(info: &Value, current: &str, build: &str) -> Result<BuildDecision> {
    let version = info["version"].as_str().context("missing service version")?;
    let protocol = info["protocol"].as_u64().context("missing service protocol")?;
    let service = info["executable"].as_str().unwrap_or("the running Codey service");
    let order = semver::Version::parse(version)?.cmp_precedence(&semver::Version::parse(current)?);
    if order.is_gt() && protocol == PROTOCOL {
        // An older desktop can still use a newer protocol-compatible release.
        return Ok(BuildDecision::Use);
    }
    if order.is_gt() || protocol > PROTOCOL {
        bail!("A newer Codey background service is running ({version}, {service}). Open its matching desktop or update this app.");
    }
    if order.is_lt() {
        return Ok(if protocol == PROTOCOL {
            BuildDecision::UpgradeCompatible
        } else {
            BuildDecision::UpgradeIncompatible
        });
    }
    anyhow::ensure!(protocol == PROTOCOL && info["build"] == build,
        "A different build of Codey {version} is running at {service}. After its tasks finish, stop that background service and reopen this app.");
    Ok(BuildDecision::Use)
}

#[cfg(test)]
pub(super) fn use_running_build(info: &Value, current: &str, build: &str) -> Result<bool> {
    Ok(matches!(
        classify_running_build(info, current, build)?,
        BuildDecision::Use
    ))
}

const ATTACH_TIMEOUT: Duration = Duration::from_secs(25);
pub(super) const SERVICE_RETRY_DELAY: Duration = Duration::from_millis(1500);
pub(super) const SERVICE_FALLBACK_DELAY: Duration = Duration::from_millis(2500);
pub(super) const STALE_UPGRADE_GRACE: Duration = Duration::from_secs(4);
pub(super) const HUNG_SERVICE_GRACE: Duration = Duration::from_secs(10);
pub(super) const FRESH_START_GRACE: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ServiceStart {
    Idle,
    /// Started via the OS service manager (LaunchAgent / systemd / Task Scheduler).
    Managed {
        started_at: std::time::Instant,
        retried: bool,
    },
    /// Spawned directly by this desktop process.
    Direct {
        started_at: std::time::Instant,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartAction {
    Wait,
    StartManaged,
    RetryManaged,
    FallbackDirect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum HungAction {
    Wait,
    Recover(u32),
    NewerVersion(String),
}

pub(super) fn hung_service_action(
    state: ServiceStart,
    held_for: Duration,
    owner: Option<(u32, Option<&str>)>,
    current_version: &str,
    already_recovered: &HashSet<u32>,
) -> HungAction {
    let Some((pid, version)) = owner else {
        return HungAction::Wait;
    };
    let version_order = version.and_then(|v| {
        Some(
            semver::Version::parse(v)
                .ok()?
                .cmp_precedence(&semver::Version::parse(current_version).ok()?),
        )
    });
    if version_order.is_some_and(|ord| ord.is_gt()) {
        if held_for >= HUNG_SERVICE_GRACE {
            return HungAction::NewerVersion(version.unwrap_or_default().to_string());
        }
        return HungAction::Wait;
    }
    if already_recovered.contains(&pid) {
        return HungAction::Wait;
    }
    let grace = if version_order.is_some_and(|ord| ord.is_lt()) {
        STALE_UPGRADE_GRACE
    } else if matches!(state, ServiceStart::Managed { .. } | ServiceStart::Direct { .. }) {
        FRESH_START_GRACE
    } else {
        HUNG_SERVICE_GRACE
    };
    if held_for >= grace {
        HungAction::Recover(pid)
    } else {
        HungAction::Wait
    }
}

pub(super) fn next_start_action(
    state: ServiceStart,
    lock_free: bool,
    now: std::time::Instant,
) -> StartAction {
    if !lock_free {
        return StartAction::Wait;
    }
    match state {
        ServiceStart::Idle => StartAction::StartManaged,
        ServiceStart::Managed {
            started_at,
            retried,
        } => {
            let elapsed = now.saturating_duration_since(started_at);
            if !retried && elapsed >= SERVICE_RETRY_DELAY {
                StartAction::RetryManaged
            } else if retried && elapsed >= SERVICE_FALLBACK_DELAY {
                StartAction::FallbackDirect
            } else {
                StartAction::Wait
            }
        }
        ServiceStart::Direct { .. } => StartAction::Wait,
    }
}

fn spawn_serve_directly() -> Result<std::process::Child> {
    use std::process::Stdio;
    let log = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(crate::paths::home().join("serve.log"))?;
    let exe = std::env::current_exe()?;
    Ok(crate::command(exe)
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?)
}

pub fn attach() -> Result<()> {
    attach_inner(true)
}

/// Complete a previously deferred service upgrade once the running older
/// service is confirmed locally idle. If new local work arrived in the
/// meantime, leaves the service running and returns `Ok(())`.
pub fn complete_pending_upgrade() -> Result<()> {
    let _guard = ATTACH_STATE.attach_lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok((endpoint, info)) = crate::device_cli::desktop_hello()
        && matches!(
            classify_running_build(&info, env!("CARGO_PKG_VERSION"), build_id())?,
            BuildDecision::UpgradeCompatible
        )
    {
        let idle = probe_running_local_idle(&endpoint, &info);
        if idle == Some(false) {
            set_pending_upgrade_switching(false);
            return Ok(());
        }
    }
    set_pending_upgrade_switching(true);
    let result = attach_locked(false);
    if result.is_err() {
        set_pending_upgrade_switching(false);
    }
    result
}

/// Immediately replace a running older service without waiting for local tasks
/// to finish (invoked when the user explicitly clicks "Restart Now").
pub fn force_upgrade_service() -> Result<()> {
    let _guard = ATTACH_STATE.attach_lock.lock().unwrap_or_else(|e| e.into_inner());
    set_pending_upgrade_switching(true);
    let result = attach_locked(false);
    if result.is_err() {
        set_pending_upgrade_switching(false);
    }
    result
}

fn probe_running_local_idle(
    endpoint: &crate::device_cli::Socket,
    info: &Value,
) -> Option<bool> {
    if let Some(idle) = info["local_idle"].as_bool() {
        return Some(idle);
    }
    // Older `codey serve` builds do not include `local_idle` in `hello`.
    // Fetch one full snapshot: this both verifies Snapshot deserialization
    // compatibility and checks whether local work is active.
    let value = endpoint.desktop_call("snapshot", json!({})).ok()?;
    let snapshot: Snapshot = serde_json::from_value(value).ok()?;
    Some(snapshot_is_local_idle(&snapshot))
}

fn attach_inner(allow_defer: bool) -> Result<()> {
    let _guard = ATTACH_STATE.attach_lock.lock().unwrap_or_else(|e| e.into_inner());
    attach_locked(allow_defer)
}

fn attach_locked(allow_defer: bool) -> Result<()> {
    use std::time::Instant;
    CORE_STATE.client.store(true, Ordering::Release);
    let mut deadline = Instant::now() + ATTACH_TIMEOUT;
    let mut state = ServiceStart::Idle;
    let mut child: Option<std::process::Child> = None;
    let mut lock_held_since: Option<Instant> = None;
    let mut recovered_pids: HashSet<u32> = HashSet::new();
    loop {
        if let Some(process) = child.as_mut()
            && let Some(status) = process.try_wait()?
        {
            bail!(
                "Codey service exited with {status}. See {}",
                crate::paths::home().join("serve.log").display()
            );
        }
        if let Ok((endpoint, info)) = crate::device_cli::desktop_hello() {
            match classify_running_build(&info, env!("CARGO_PKG_VERSION"), build_id())? {
                BuildDecision::Use => {
                    set_pending_upgrade(None);
                    set_supports_stream(info["stream"].as_bool().unwrap_or(false));
                    set_supports_rpc_session(info["rpc_session"].as_bool().unwrap_or(false));
                    crate::device_cli::use_desktop_endpoint(endpoint);
                    if let Some(mut child) = child.take() {
                        std::thread::spawn(move || {
                            let _ = child.wait();
                        });
                    }
                    return Ok(());
                }
                BuildDecision::UpgradeCompatible if allow_defer && matches!(state, ServiceStart::Idle) => {
                    if probe_running_local_idle(&endpoint, &info) == Some(false) {
                        let running_version = info["version"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string();
                        let pid = info["pid"].as_u64().and_then(|p| u32::try_from(p).ok());
                        let exe = std::env::current_exe().ok();
                        let server_managed = endpoint
                            .desktop_call(
                                "defer_restart",
                                json!({
                                    "executable": exe,
                                    "version": env!("CARGO_PKG_VERSION"),
                                    "build": build_id(),
                                }),
                            )
                            .is_ok();
                        eprintln!(
                            "codey: background service v{running_version} has active local tasks; deferring upgrade to v{} (server_managed={server_managed})",
                            env!("CARGO_PKG_VERSION")
                        );
                        set_pending_upgrade(Some(PendingServiceUpgrade {
                            running_version,
                            target_version: env!("CARGO_PKG_VERSION").to_string(),
                            pid,
                            server_managed,
                            switching: false,
                        }));
                        set_supports_stream(info["stream"].as_bool().unwrap_or(false));
                        set_supports_rpc_session(info["rpc_session"].as_bool().unwrap_or(false));
                        crate::device_cli::use_desktop_endpoint(endpoint);
                        if let Some(mut child) = child.take() {
                            std::thread::spawn(move || {
                                let _ = child.wait();
                            });
                        }
                        return Ok(());
                    }
                }
                BuildDecision::UpgradeCompatible | BuildDecision::UpgradeIncompatible => {}
            }
            if matches!(state, ServiceStart::Idle) {
                let pid = info["pid"].as_u64().and_then(|p| u32::try_from(p).ok());
                endpoint.stop_core_with_pid(pid)?;
                // Give the replacement service its own full startup budget after
                // waiting for the older service to drain and exit.
                lock_held_since = None;
                deadline = Instant::now() + ATTACH_TIMEOUT;
            }
        }
        let now = Instant::now();
        let should_probe_lock = match state {
            ServiceStart::Idle => true,
            ServiceStart::Managed {
                started_at,
                retried,
            } => {
                let threshold = if retried {
                    SERVICE_FALLBACK_DELAY
                } else {
                    SERVICE_RETRY_DELAY
                };
                now.saturating_duration_since(started_at) >= threshold
            }
            ServiceStart::Direct { started_at } => {
                now.saturating_duration_since(started_at) >= FRESH_START_GRACE
            }
        };
        if should_probe_lock {
            if let Ok(lock) = crate::serve::lock() {
                drop(lock);
                lock_held_since = None;
                match next_start_action(state, true, now) {
                    StartAction::StartManaged => match crate::service::start_for_desktop() {
                        Ok(true) => {
                            state = ServiceStart::Managed {
                                started_at: Instant::now(),
                                retried: false,
                            };
                            continue;
                        }
                        Ok(false) => {
                            child = Some(spawn_serve_directly()?);
                            state = ServiceStart::Direct {
                                started_at: Instant::now(),
                            };
                        }
                        Err(err) => {
                            eprintln!(
                                "codey: could not start the login service: {err:#}; starting Codey directly"
                            );
                            child = Some(spawn_serve_directly()?);
                            state = ServiceStart::Direct {
                                started_at: Instant::now(),
                            };
                        }
                    },
                    StartAction::RetryManaged => match crate::service::start_for_desktop() {
                        Ok(true) => {
                            state = ServiceStart::Managed {
                                started_at: Instant::now(),
                                retried: true,
                            };
                            continue;
                        }
                        Ok(false) => {
                            child = Some(spawn_serve_directly()?);
                            state = ServiceStart::Direct {
                                started_at: Instant::now(),
                            };
                        }
                        Err(err) => {
                            eprintln!(
                                "codey: could not restart the login service: {err:#}; starting Codey directly"
                            );
                            child = Some(spawn_serve_directly()?);
                            state = ServiceStart::Direct {
                                started_at: Instant::now(),
                            };
                        }
                    },
                    StartAction::FallbackDirect => {
                        eprintln!(
                            "codey: login service did not start; starting Codey directly"
                        );
                        child = Some(spawn_serve_directly()?);
                        state = ServiceStart::Direct {
                            started_at: Instant::now(),
                        };
                    }
                    StartAction::Wait => {}
                }
            } else {
                // `engine.lock` is held, yet `desktop_hello()` did not respond.
                // Anchor the wait time to when we started a managed/direct service
                // (or when we first saw an existing lock holder).
                let anchor = match state {
                    ServiceStart::Managed { started_at, .. }
                    | ServiceStart::Direct { started_at } => started_at,
                    ServiceStart::Idle => now,
                };
                let held_since = *lock_held_since.get_or_insert(anchor);
                let held_for = now.saturating_duration_since(held_since);
                let owner = crate::serve::recorded_owner();
                let owner_ref = owner.as_ref().map(|(pid, v)| (*pid, v.as_deref()));
                match hung_service_action(
                    state,
                    held_for,
                    owner_ref,
                    env!("CARGO_PKG_VERSION"),
                    &recovered_pids,
                ) {
                    HungAction::Recover(pid) => {
                        recovered_pids.insert(pid);
                        eprintln!(
                            "codey: background service pid {pid} is unresponsive while holding engine.lock; recovering"
                        );
                        match crate::device_cli::terminate_service_pid(pid, None) {
                            Ok(()) => {
                                state = ServiceStart::Idle;
                                lock_held_since = None;
                                deadline = Instant::now() + ATTACH_TIMEOUT;
                                continue;
                            }
                            Err(err) => {
                                eprintln!(
                                    "codey: could not terminate unresponsive service pid {pid}: {err:#}"
                                );
                            }
                        }
                    }
                    HungAction::NewerVersion(version) => {
                        bail!(
                            "A newer Codey background service is running ({version}). Open its matching desktop or update this app."
                        );
                    }
                    HungAction::Wait => {}
                }
            }
        }
        if Instant::now() >= deadline {
            bail!(
                "could not connect to the Codey background service in {} (see {})",
                crate::paths::home().display(),
                crate::paths::home().join("serve.log").display()
            );
        }
        std::thread::sleep(Duration::from_millis(75));
    }
}
