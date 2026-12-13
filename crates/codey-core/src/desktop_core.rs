//! Authenticated local control of the background service. Only device_cli's
//! local listener dispatches here. Paired devices use the sync protocol.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use crate::{
    bots::{self, Bot, Group},
    hub::{Engine, HubEvent, PendingPrompt, Shared},
    live::{Patch, Reach},
    rt::{self, Cx, Signal},
    tasks::ScheduledTask,
    threads::{Store, Thread, UserMessage, Workspace},
};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const PROTOCOL: u64 = 1;
static BUILD_ID_CELL: OnceLock<&'static str> = OnceLock::new();

/// Set the workspace build hash once at binary startup (from `env!("CODEY_BUILD_ID")`).
pub fn set_build_id(id: &'static str) {
    let _ = BUILD_ID_CELL.set(id);
}

pub fn build_id() -> &'static str {
    BUILD_ID_CELL
        .get()
        .copied()
        .unwrap_or(env!("CARGO_PKG_VERSION"))
}
const DEFERRED_IDLE_DEBOUNCE: Duration = Duration::from_secs(2);
type Response = tokio::sync::oneshot::Sender<Result<Value>>;

const EVENT_RING_CAPACITY: usize = 512;

/// Encapsulated runtime state for the local desktop-core IPC bridge:
/// revision clock, bounded `HubEvent` journal, request channel, and deferred
/// upgrade handoff coordination. Can be instantiated standalone in unit tests.
pub struct CoreState {
    client: AtomicBool,
    requests: OnceLock<tokio::sync::mpsc::UnboundedSender<(String, Value, Response)>>,
    instance: String,
    clock: tokio::sync::watch::Sender<u64>,
    events: Mutex<VecDeque<(u64, HubEvent)>>,
    floor: std::sync::atomic::AtomicU64,
    draining_for_upgrade: AtomicBool,
    deferred_restart_ready: AtomicBool,
    deferred_waiter_active: AtomicBool,
    deferred_restart_notify: tokio::sync::Notify,
    deferred_restart_exe: Mutex<Option<std::path::PathBuf>>,
}

impl CoreState {
    pub fn new() -> Self {
        Self {
            client: AtomicBool::new(false),
            requests: OnceLock::new(),
            instance: uuid::Uuid::new_v4().to_string(),
            clock: tokio::sync::watch::channel(1).0,
            events: Mutex::new(VecDeque::new()),
            floor: std::sync::atomic::AtomicU64::new(0),
            draining_for_upgrade: AtomicBool::new(false),
            deferred_restart_ready: AtomicBool::new(false),
            deferred_waiter_active: AtomicBool::new(false),
            deferred_restart_notify: tokio::sync::Notify::new(),
            deferred_restart_exe: Mutex::new(None),
        }
    }

    pub fn instance(&self) -> &str {
        &self.instance
    }

    pub fn current_revision(&self) -> u64 {
        *self.clock.borrow()
    }

    pub fn subscribe_clock(&self) -> tokio::sync::watch::Receiver<u64> {
        self.clock.subscribe()
    }

    pub fn record_change(&self, signal: Signal<HubEvent>) {
        self.clock.send_modify(|rev| {
            *rev += 1;
            if let Signal::Emit(event) = signal {
                let mut events = self.events.lock().unwrap();
                events.push_back((*rev, event));
                if events.len() > EVENT_RING_CAPACITY {
                    self.floor.store(events.pop_front().unwrap().0, Ordering::Release);
                }
            }
        });
    }

    /// Collect `(current_revision, reset_required, events_after_since)` for a
    /// client resuming from `(client_instance, since)`.
    pub fn events_since(&self, client_instance: Option<&str>, since: u64) -> (u64, bool, Vec<HubEvent>) {
        let rev = *self.clock.borrow();
        let reset = client_instance != Some(self.instance.as_str())
            || since < self.floor.load(Ordering::Acquire)
            || since > rev
            || since == 0;
        let events = self
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|(r, _)| *r > since)
            .map(|(_, e)| e.clone())
            .collect();
        (rev, reset, events)
    }
}

impl Default for CoreState {
    fn default() -> Self {
        Self::new()
    }
}

static CORE_STATE: LazyLock<CoreState> = LazyLock::new(CoreState::new);

pub fn core_state() -> &'static CoreState {
    &CORE_STATE
}

pub fn is_client() -> bool {
    CORE_STATE.client.load(Ordering::Acquire)
}

pub fn subscribe_clock() -> tokio::sync::watch::Receiver<u64> {
    CORE_STATE.subscribe_clock()
}

/// True once a newer desktop has asked this service to hand off after current
/// local work finishes. Used to pause starting new scheduled tasks while draining.
pub fn is_draining_for_upgrade() -> bool {
    CORE_STATE.draining_for_upgrade.load(Ordering::Acquire)
}

/// True only when the deferred-restart waiter has confirmed local work is idle
/// and signaled `serve::run` to exit and hand off to the updated binary.
pub fn is_deferred_restarting() -> bool {
    CORE_STATE.deferred_restart_ready.load(Ordering::Acquire)
}

pub fn take_deferred_restart_exe() -> Option<std::path::PathBuf> {
    CORE_STATE.deferred_restart_exe.lock().unwrap().take()
}

/// Future resolved once a deferred desktop upgrade is ready to swap binaries.
pub async fn deferred_restart_requested() {
    if CORE_STATE.deferred_restart_ready.load(Ordering::Acquire) {
        return;
    }
    CORE_STATE.deferred_restart_notify.notified().await;
}

pub fn changed(signal: Signal<HubEvent>) {
    CORE_STATE.record_change(signal);
}

fn hello_payload(local_idle: bool, deferred_upgrade: bool) -> Value {
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": PROTOCOL,
        "build": build_id(),
        "pid": std::process::id(),
        "instance": CORE_STATE.instance(),
        "executable": std::env::current_exe().ok(),
        "local_idle": local_idle,
        "deferred_upgrade": deferred_upgrade,
        "stream": true,
        "rpc_session": true,
    })
}

fn schedule_deferred_restart(
    engine: &rt::Model<Engine>,
    target_exe: Option<std::path::PathBuf>,
) -> Result<Value> {
    if let Some(ref exe) = target_exe {
        anyhow::ensure!(
            exe.is_absolute() && exe.parent().is_some_and(|dir| dir.is_dir()),
            "invalid restart target executable"
        );
    }
    *CORE_STATE.deferred_restart_exe.lock().unwrap() = target_exe;
    CORE_STATE.draining_for_upgrade.store(true, Ordering::Release);
    let local_idle = engine.update(|e, _| e.shared().borrow().is_idle());
    if !CORE_STATE.deferred_waiter_active.swap(true, Ordering::AcqRel) {
        let engine = engine.clone();
        tokio::task::spawn_local(async move {
            let mut clock = CORE_STATE.subscribe_clock();
            let mut idle_since: Option<std::time::Instant> = None;
            loop {
                let idle = engine.update(|e, _| e.shared().borrow().is_idle());
                if idle {
                    let since = *idle_since.get_or_insert_with(std::time::Instant::now);
                    let elapsed = since.elapsed();
                    if elapsed >= DEFERRED_IDLE_DEBOUNCE {
                        let target_ready = CORE_STATE
                            .deferred_restart_exe
                            .lock()
                            .unwrap()
                            .as_ref()
                            .is_none_or(|p| p.is_file());
                        if !target_ready && elapsed < Duration::from_secs(30) {
                            let _ = tokio::time::timeout(
                                Duration::from_millis(250),
                                clock.changed(),
                            )
                            .await;
                            continue;
                        }
                        eprintln!("codey: local work finished; handing off to updated service");
                        CORE_STATE.deferred_restart_ready.store(true, Ordering::SeqCst);
                        CORE_STATE.deferred_restart_notify.notify_waiters();
                        break;
                    }
                    let _ = tokio::time::timeout(
                        DEFERRED_IDLE_DEBOUNCE - elapsed,
                        clock.changed(),
                    )
                    .await;
                } else {
                    idle_since = None;
                    let _ = tokio::time::timeout(Duration::from_secs(1), clock.changed()).await;
                }
            }
        });
    }
    Ok(json!({ "scheduled": true, "local_idle": local_idle }))
}

pub fn start(engine: &rt::Model<Engine>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(String, Value, Response)>();
    let _ = CORE_STATE.requests.set(tx);
    let engine = engine.clone();
    tokio::task::spawn_local(async move {
        let mut history = DesktopHistory::default();
        while let Some((method, params, reply)) = rx.recv().await {
            if method == "hello" {
                let local_idle = engine.update(|e, _| e.shared().borrow().is_idle());
                let _ = reply.send(Ok(hello_payload(local_idle, is_draining_for_upgrade())));
                continue;
            }
            if method == "defer_restart" {
                let target = params["executable"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(std::path::PathBuf::from);
                let result = schedule_deferred_restart(&engine, target);
                let _ = reply.send(result);
                continue;
            }
            if method == "act" {
                match serde_json::from_value::<Action>(params) {
                    Ok(action) => {
                        match remote_bot_machine(&engine, &action) {
                            Ok(Some(machine)) => {
                                let engine = engine.clone();
                                tokio::task::spawn_local(async move {
                                    let result = act_remote_bot(engine, machine, action).await;
                                    let _ = reply.send(result);
                                });
                                continue;
                            }
                            Ok(None) => {
                                let result = engine.update(|engine, cx| act(engine, cx, action));
                                let _ = reply.send(result);
                            }
                            Err(err) => {
                                let _ = reply.send(Err(err));
                            }
                        }
                    }
                    Err(err) => {
                        let _ = reply.send(Err(err.into()));
                    }
                }
                continue;
            }
            let result = engine.update(|engine, _| match method.as_str() {
                "snapshot" => snapshot(&engine.shared().borrow(), &params, &mut history),
                _ => bail!("unknown desktop method {method}"),
            });
            let _ = reply.send(result);
        }
    });
}

pub async fn request(method: &str, params: Value) -> Result<Value> {
    let sender = CORE_STATE.requests.get().context("Codey is starting")?;
    if sender.is_closed() {
        bail!("Codey is stopping");
    }
    if method == "snapshot" && params["wait"] == true && params["instance"] == CORE_STATE.instance() {
        let mut clock = CORE_STATE.subscribe_clock();
        if params["since"].as_u64() == Some(*clock.borrow_and_update()) {
            let _ = tokio::time::timeout(Duration::from_secs(5), clock.changed()).await;
            if params["since"].as_u64() == Some(*clock.borrow()) {
                return Ok(Value::Null);
            }
        }
        // Coalesce adjacent deltas from streaming agents.
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let (reply, recv) = tokio::sync::oneshot::channel();
    sender
        .send((method.into(), params, reply))
        .map_err(|_| anyhow!("Codey is stopping"))?;
    recv.await?
}

mod actions;
mod attach;
pub mod client;
mod snapshot;
#[cfg(test)]
mod tests;

pub use actions::{Action, BotProfile, Edits, check_profile_id, set_preferences};
pub use attach::{
    AttachState, PendingServiceUpgrade, attach, complete_pending_upgrade, force_upgrade_service,
    pending_upgrade, set_pending_upgrade_switching, supports_rpc_session, supports_stream,
};
pub use snapshot::{Snapshot, SnapshotAgentEntry, snapshot_is_local_idle};

use actions::{act, act_remote_bot, preferences, remote_bot_machine};
use snapshot::{DesktopHistory, snapshot};
