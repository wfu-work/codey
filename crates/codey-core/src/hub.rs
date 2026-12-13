//! What every main window shares: the threads and settings (`Store`), the
//! agl sessions driving turns, the messages waiting to be sent, and the
//! account's other devices. One per app; each window's `AgentPanel` is a
//! view of it, showing a workspace of its own.

use std::{
    cell::{Ref, RefCell, RefMut},
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
    ops::Range,
};

use agl::protocol::{AgentEvent, AgentInfo, BackgroundTask};
use futures::StreamExt as _;

use crate::rt::{self, Cx, Task};
use crate::{
    agl_bridge::{self, SessionOptions},
    bots::{self, Bot, GroupMessage},
    git,
    i18n::{t, tf},
    live, remote,
    tasks::{self, RunStatus, ScheduledTask, Target},
    threads::{ChatItem, Store, Thread, UserMessage, Worktree, delete_thread_files},
};

mod shared;
mod state;
mod scheduler;
mod remote_threads;
mod devices;
pub use devices::{ask_owner, other_machines, resolve_attachments_for_target};
mod bot_runtime;
mod events;
mod bot_support;
mod rpc;
mod session_launch;
mod turns;
#[cfg(test)]
mod tests;
pub use bot_support::{
    at_work, bot_chat_thread, bot_thread, ensure_bot_greeting, ensure_bot_greetings,
    link_historical_bot_work, member_reply, migrate_bot_chats, migrate_groups, name_worktrees,
    next_topic, retarget_chat_tasks, save_topic_transcript, set_bot_model, tidy_bot_folders,
    update_private_chat_defaults, worn,
};
#[cfg(test)]
pub use bot_support::{chat_messages, merge_folder, topic_title, turn_answer};

/// How often the account's other machines are looked up while signed in.
const HOSTS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);

/// How long changes here gather before the other devices are told.
const PUBLISH_DELAY: std::time::Duration = std::time::Duration::from_millis(100);

/// How often scheduled tasks are checked for one that is due.
const TASKS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(20);
/// How often background thread housekeeping (auto-archive & idle compaction) runs.
const HOUSEKEEPING_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
/// Brief startup delay before the first housekeeping pass runs.
const HOUSEKEEPING_INITIAL_DELAY: std::time::Duration = std::time::Duration::from_secs(15);
/// A run with no end after this long is given up on, so its task runs again.
const TASK_RUN_TIMEOUT_SECS: i64 = 24 * 60 * 60;

/// A thread's live agl session, for its current agent.
pub struct Session {
    pub id: String,
    pub agent: String,
    /// The nex device the session runs on; `None` is this machine.
    pub machine: Option<String>,
    pub features: Vec<String>,
    _events: Task<()>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub enum PromptState {
    Waiting,
    Sending,
    Accepted { queued: bool },
    Failed(String),
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct PendingPrompt {
    pub turn_id: String,
    pub message: UserMessage,
    pub state: PromptState,
}

impl PendingPrompt {
    pub fn new(message: UserMessage) -> Self {
        Self { turn_id: uuid::Uuid::new_v4().to_string(), message, state: PromptState::Waiting }
    }

    pub fn is_submitted(&self) -> bool {
        matches!(self.state, PromptState::Sending | PromptState::Accepted { .. })
    }

    /// As another device is told about it.
    fn to_live(&self) -> live::Pending {
        let (state, error) = match &self.state {
            PromptState::Waiting => ("waiting", None),
            PromptState::Sending => ("sending", None),
            PromptState::Accepted { queued: false } => ("accepted", None),
            PromptState::Accepted { queued: true } => ("queued", None),
            PromptState::Failed(err) => ("failed", Some(err.clone())),
        };
        live::Pending { turn_id: self.turn_id.clone(), message: self.message.clone(), state: state.into(), error }
    }

    fn from_live(pending: &live::Pending) -> Self {
        let state = match pending.state.as_str() {
            "sending" => PromptState::Sending,
            "accepted" => PromptState::Accepted { queued: false },
            "queued" => PromptState::Accepted { queued: true },
            "failed" => PromptState::Failed(pending.error.clone().unwrap_or_default()),
            _ => PromptState::Waiting,
        };
        Self { turn_id: pending.turn_id.clone(), message: pending.message.clone(), state }
    }
}

/// What a window shows, for the others to know.
#[derive(Clone)]
pub struct View {
    /// The window and its panel, as the app knows them (the engine does not).
    pub handle: Rc<dyn std::any::Any>,
    pub workspace: Option<String>,
    pub active: Option<u64>,
    /// The order windows opened in, to open them again in it.
    order: u64,
}

impl View {
    pub fn new(handle: Rc<dyn std::any::Any>, workspace: Option<String>) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let order = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self { handle, workspace, active: None, order }
    }
}

/// Set as Codey quits: the windows closing then are the ones to reopen.
static QUITTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn quitting() {
    QUITTING.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The windows show again (Codey ran without them): they are remembered
/// as they open and close from now on.
pub fn showing() {
    QUITTING.store(false, std::sync::atomic::Ordering::Relaxed);
}

/// Maximum number of remote thread transcripts kept loaded in memory at once.
const REMOTE_CACHE_MAX_THREADS: usize = 20;
/// Maximum approximate bytes of remote thread transcripts kept in memory.
const REMOTE_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;

/// Expected remote transcript metadata for a thread owned by another device
/// whose `items` have not been loaded yet (or were evicted to cap memory).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteTranscript {
    pub len: usize,
    pub content: u64,
}

fn estimate_items_bytes(items: &[crate::threads::ChatItem]) -> usize {
    use crate::threads::ChatItem;
    items
        .iter()
        .map(|item| {
            64 + match item {
                ChatItem::User(m) => {
                    m.text.len() + m.images.iter().map(|p| p.as_os_str().len()).sum::<usize>()
                }
                ChatItem::Assistant(s) | ChatItem::Thinking(s) | ChatItem::Error(s) => s.len(),
                ChatItem::Tool { id, title, detail, path, output, code, images, .. } => {
                    id.len()
                        + title.len()
                        + detail.as_ref().map_or(0, String::len)
                        + path.as_ref().map_or(0, |p| p.as_os_str().len())
                        + output.as_ref().map_or(0, String::len)
                        + code.as_ref().map_or(0, String::len)
                        + images.iter().map(|p| p.as_os_str().len()).sum::<usize>()
                }
                ChatItem::Approval { request_id, title, detail, options, decision } => {
                    request_id.len()
                        + title.len()
                        + detail.as_ref().map_or(0, String::len)
                        + options.iter().map(String::len).sum::<usize>()
                        + decision.as_ref().map_or(0, String::len)
                }
                ChatItem::Question { request_id, questions, answers, resolved_by } => {
                    request_id.len()
                        + questions
                            .iter()
                            .map(|q| {
                                q.id.len()
                                    + q.prompt.len()
                                    + q.options.iter().map(|o| o.label.len()).sum::<usize>()
                            })
                            .sum::<usize>()
                        + answers
                            .as_ref()
                            .map_or(0, |m| {
                                m.iter()
                                    .map(|(k, v)| k.len() + v.iter().map(String::len).sum::<usize>())
                                    .sum()
                            })
                        + resolved_by.as_ref().map_or(0, String::len)
                }
                ChatItem::Plan(entries) => {
                    entries.iter().map(|e| e.content.len() + e.status.len() + 16).sum()
                }
                ChatItem::Handoff { from_agent, from_label, to_agent, to_label } => {
                    from_agent.len() + from_label.len() + to_agent.len() + to_label.len()
                }
                ChatItem::TurnEnd { .. } => 0,
            }
        })
        .sum()
}

pub struct Shared {
    pub store: Store,
    pub sessions: HashMap<u64, Session>,
    pub running: HashSet<u64>,
    /// Local project folders currently used by an active thread without a
    /// dedicated worktree. Git and non-Git projects both use this guard when
    /// they are opened directly, so two agents cannot edit the same checkout
    /// concurrently.
    project_locks: state::ProjectLocks,
    /// A member's started turn and the index of its first user message. Queued prompts
    /// and background work after a turn ends never point to an earlier transcript.
    pub member_turns: HashMap<u64, (String, usize)>,
    /// Only the first pending prompt can be submitted to agl. The others
    /// wait here so they can be removed or explicitly steered.
    pub pending_prompts: HashMap<u64, VecDeque<PendingPrompt>>,
    /// Threads that finished a turn while no window showed them, until opened.
    pub unread: HashSet<u64>,
    /// A transient note on the "Working…" line: retries, stalls.
    pub notes: HashMap<u64, String>,
    /// The account's other machines and detected agents.
    devices: state::DeviceState,
    /// Each window's agent panel and what it shows.
    /// By the panel's entity id.
    ui: state::UiState,
    /// Runtime state for scheduled tasks and the background tasks they report.
    pub scheduler: state::SchedulerState,
    /// Messages another device (or the phone) sent into a thread's session,
    /// by thread and turn id: added to the transcript when their turn starts,
    /// so every copy of the thread has them, not only the sender's.
    foreign_prompts: HashMap<u64, HashMap<String, UserMessage>>,
    /// Remote thread queues, transcript loading metadata, and recent endings.
    pub remote: state::RemoteState,
    /// Group routing state and in-flight peer exchanges.
    pub bot_runtime: state::BotRuntimeState,
    /// Client-side mirror of server-owned `group_queue` keys (populated from
    /// `desktop_core::Snapshot` so desktop-side `is_idle()` matches).
    pub client_group_queued: HashSet<u64>,
    /// Last turn timestamp (`TurnEnd.at`) for which proactive `BeforeCacheExpires`
    /// idle compaction was already dispatched, keyed by thread id.
    idle_compacted_turn: HashMap<u64, u64>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum HubEvent {
    /// A turn ended.
    TurnFinished,
    /// Thread `id` is gone.
    ThreadRemoved(u64),
    /// Thread `id` grew (a reply streams in, another device wrote it).
    ThreadChanged(u64),
    /// The agents of a machine were detected.
    AgentsDetected(Option<String>),
    /// The agents turned on in Settings changed.
    AgentsChanged,
    /// A workspace was deleted.
    WorkspacesChanged,
    /// A scheduled task was added, changed, removed, or ran.
    TasksChanged,
}

impl Engine {
    /// Tell every window.
    pub fn announce(&mut self, event: HubEvent, cx: &mut Cx<Self>) {
        cx.emit(event);
        cx.notify();
    }
}

/// What runs the threads: one per process, with or without a window
/// (see [`crate::rt`]). The app shows it through [`crate::hub_view::Hub`].
pub struct Engine {
    shared: Rc<RefCell<Shared>>,
    /// A publish to the other devices is due shortly.
    publishing: bool,
    migrating_servers: HashSet<String>,
}

impl rt::Entity for Engine {
    type Event = HubEvent;
}

/// Start the engine: `spawner` runs its tasks on this thread, `sink` hears
/// what it says.
pub fn start(spawner: rt::Spawner, sink: impl Fn(rt::Signal<HubEvent>) + 'static) -> rt::Model<Engine> {
    let model = rt::Model::new(spawner, sink, Engine::new);
    // The other devices see this one's threads as they change, and as they
    // are now from the start.
    model.after_notify(|this, cx| this.schedule_publish(cx));
    model.update(|this, cx| {
        crate::sync::saved_workspaces(&this.s().store.workspaces);
        crate::sync::saved_bots(&this.s().store.bots, &this.s().store.groups);
        this.schedule_publish(cx);
        if this.s().store.bots.iter().any(|bot| bot.device.is_none() && bot.agent.is_empty()) {
            this.detect_agents(None, cx);
        }
    });
    model
}


/// The biggest file sent along with a message to another device.
const MAX_UPLOAD: u64 = 25 * 1024 * 1024;

pub fn delete_pasted_images(images: &[std::path::PathBuf]) {
    let dir = crate::paths::images();
    for path in images {
        if path.starts_with(&dir) {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Engine {
    fn new(cx: &mut Cx<Self>) -> Self {
        let mut store = Store::load();
        let dropped_empty = store.drop_empty_threads();
        // Everything from before workspaces lands in one.
        store.ensure_workspaces(&remote::this_name());
        store.machine = store.active_workspace().and_then(|w| w.device.clone());
        // Tabs of threads deleted or settled since are gone.
        let live: HashSet<u64> = store.threads.iter().filter(|t| !t.settled).map(|t| t.id).collect();
        for set in &mut store.tabs {
            set.retain_threads(|id| live.contains(&id));
        }
        // And tabs that strayed into another workspace's row go too.
        store.drop_foreign_tabs();

        let migrated =
            migrate_bot_chats(&mut store) | ensure_bot_greetings(&mut store) | link_historical_bot_work(&mut store) | migrate_groups(&mut store) | name_worktrees(&mut store) | retarget_chat_tasks(&mut store);
        if tidy_bot_folders(&mut store) || migrated || dropped_empty {
            store.save();
        }

        // Threads written here by other devices, and theirs to mirror.
        let mut inbox = crate::sync::start(&store.threads);
        cx.spawn(async move |this, cx| {
            while let Some(incoming) = inbox.next().await {
                if this.update(cx, |this, cx| this.apply_incoming(incoming, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        // A run Codey quit in the middle of never reports how it ended.
        let mut interrupted = false;
        let mut interrupted_ids = Vec::new();
        for task in store.tasks.iter_mut().filter(|task| task.last_status == RunStatus::Running) {
            task.last_status = RunStatus::Failed;
            task.last_error = Some(t("Codey quit before the run finished.").into());
            interrupted_ids.push(task.id.clone());
            interrupted = true;
        }
        for id in &interrupted_ids {
            store.fail_open_task_runs(id, t("Codey quit before the run finished."));
        }
        if interrupted {
            store.save();
        }
        cx.spawn(async move |this, cx| {
            loop {
                rt::sleep(TASKS_INTERVAL).await;
                if this.update(cx, |this, cx| this.run_due_tasks(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        // Auto-archive inactive threads and proactively compact idle Claude threads.
        cx.spawn(async move |this, cx| {
            rt::sleep(HOUSEKEEPING_INITIAL_DELAY).await;
            loop {
                if this
                    .update(cx, |this, cx| {
                        this.sweep_auto_archive(cx);
                        this.sweep_idle_compaction(cx);
                    })
                    .is_err()
                {
                    break;
                }
                rt::sleep(HOUSEKEEPING_INTERVAL).await;
            }
        })
        .detach();

        // The account's other machines come online and go.
        cx.spawn(async move |this, cx| {
            loop {
                let hosts = other_machines().await;
                let alive = this.update(cx, |this, cx| {
                    this.set_hosts(hosts, cx);
                    this.sweep_unpaired_routes(cx);
                });
                if alive.is_err() {
                    break;
                }
                rt::sleep(HOSTS_INTERVAL).await;
            }
        })
        .detach();

        Self {
            shared: Rc::new(RefCell::new(Shared::new(store))),
            publishing: false,
            migrating_servers: HashSet::new(),
        }
    }

    /// The state the windows read; borrow it briefly, and never across a
    /// call that may change it.
    pub fn shared(&self) -> Rc<RefCell<Shared>> {
        self.shared.clone()
    }

    fn s(&self) -> Ref<'_, Shared> {
        self.shared.borrow()
    }

    fn sm(&self) -> RefMut<'_, Shared> {
        self.shared.borrow_mut()
    }

    // ---- Publishing and lifecycle coordination ------------------------------

    /// Publish this device's threads to the others shortly, once however
    /// often it changes meanwhile.
    fn schedule_publish(&mut self, cx: &mut Cx<Self>) {
        if self.publishing {
            return;
        }
        self.publishing = true;
        cx.spawn(async move |this, cx| {
            rt::sleep(PUBLISH_DELAY).await;
            this.update(cx, |this, _| {
                this.publishing = false;
                let s = this.s();
                live::publish(
                    s.store.threads.iter().filter(|t| t.machine.is_none()).map(|t| (t, Some(s.live_of(t.id)))),
                );
            })
            .ok();
        })
        .detach();
    }

    /// Another device asks to act on a thread or bot that runs here.
    /// What another device changed on thread `id`, which runs here.
    pub fn patch(&mut self, id: u64, params: &serde_json::Value, cx: &mut Cx<Self>) -> Result<(), String> {
        let mut s = self.sm();
        let existing_patch = s.thread(id).map(live::Patch::of).ok_or_else(|| "thread is gone".to_string())?;
        let patch: live::Patch = match serde_json::from_value::<live::Patch>(params.clone()) {
            Ok(full) => full,
            Err(_) => {
                // Allow partial patches (e.g. CLI/MCP `configure_thread`) by
                // merging only the keys supplied in `params`.
                let mut merged = serde_json::to_value(&existing_patch).map_err(|e| e.to_string())?;
                if let (Some(dst), Some(src)) = (merged.as_object_mut(), params.as_object()) {
                    for key in ["title", "workspace", "agent", "model", "effort", "access", "settled"] {
                        if let Some(val) = src.get(key) {
                            dst.insert(key.to_string(), val.clone());
                        }
                    }
                }
                serde_json::from_value(merged).map_err(|e| e.to_string())?
            }
        };
        let workspace_here = patch
            .workspace
            .as_ref()
            .is_none_or(|w| s.store.workspaces.iter().any(|ws| &ws.id == w && Some(&ws.device) == s.thread(id).map(|t| &t.machine)));
        let session = s.live_agl_session(id).map(|session| (session.id.clone(), session.machine.clone()));
        let Some(thread) = s.thread_mut(id) else { return Err("thread is gone".into()) };
        let mut configure = (None, None, None);
        if patch.agent != thread.agent || patch.model != thread.model {
            let from_label = params["from_label"].as_str().map(str::to_string).unwrap_or_else(|| {
                thread.model.clone().unwrap_or_else(|| thread.agent.clone())
            });
            let to_label = params["to_label"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| patch.model.clone().unwrap_or_else(|| patch.agent.clone()));
            if patch.agent == thread.agent {
                configure.1 = Some(patch.model.clone().unwrap_or_else(|| "default".into()));
            }
            thread.switch(patch.agent.clone(), patch.model.clone(), from_label, to_label);
        }
        if patch.effort != thread.effort {
            thread.effort = patch.effort.clone();
            configure.2 = patch.effort.clone();
        }
        if patch.access != thread.access {
            thread.access = patch.access.clone();
            configure.0 = Some(patch.access.clone());
        }
        thread.title = patch.title;
        let newly_settled = patch.settled && !thread.settled;
        if patch.settled != thread.settled {
            thread.mark_settled(patch.settled, crate::threads::now_secs());
        }
        if workspace_here {
            thread.workspace = patch.workspace;
        }
        if newly_settled {
            for set in &mut s.store.tabs {
                set.retain_threads(|t| t != id);
            }
            if !s.is_busy(id)
                && !s.has_running_task(id)
                && let Some(live_session) = s.sessions.remove(&id)
            {
                agl_bridge::backend(live_session.machine.as_deref()).close(live_session.id);
            }
        }
        s.store.save();
        drop(s);
        if let Some((session, machine)) = session
            && (configure.0.is_some() || configure.1.is_some() || configure.2.is_some())
        {
            agl_bridge::backend(machine.as_deref()).configure(&session, configure.0, configure.1, configure.2);
        }
        cx.emit(HubEvent::ThreadChanged(id));
        cx.notify();
        Ok(())
    }

    /// Delete workspace `id` here (one of another device's is only removed
    /// from here); the windows showing it move on.
    pub fn delete_workspace(&mut self, id: &str, cx: &mut Cx<Self>) {
        let id = &id.to_string();
        if !crate::threads::Workspace::deletable(&self.s().store.workspaces, id) {
            return;
        }
        let Some(ws) = self.s().store.workspaces.iter().find(|w| &w.id == id).cloned() else { return };
        if ws.device.is_none() {
            // Its threads and projects go to the first workspace left here.
            for thread in self.sm().store.threads.iter_mut().filter(|t| t.workspace.as_ref() == Some(id)) {
                thread.workspace = None;
            }
            for bot in self.sm().store.bots.iter_mut().filter(|b| b.device.is_none() && b.workspace.as_ref() == Some(id)) {
                bot.workspace = None;
            }
            let projects = ws.projects.clone();
            if let Some(first) = self.sm().store.workspaces.iter_mut().find(|w| w.device.is_none() && &w.id != id) {
                for p in projects {
                    if !first.projects.contains(&p) {
                        first.projects.push(p);
                    }
                }
            }
        }
        // A server's workspace is kept here alone: its conversations
        // go with it, or they would bring it right back.
        if ws.on_ssh_server() {
            let threads: Vec<u64> = {
                let s = self.s();
                s.store.threads.iter().filter(|t| s.store.workspace_of(t).is_some_and(|w| &w.id == id)).map(|t| t.id).collect()
            };
            for thread in threads {
                self.remove_thread(thread, false, cx);
            }
        }
        self.sm().store.workspaces.retain(|w| &w.id != id);
        self.sm().store.ensure_workspaces(&remote::this_name());
        self.s().store.save();
        // This window and any other showing it move on.
        self.announce(HubEvent::WorkspacesChanged, cx);
        cx.notify();
    }
}

fn save_group_transcript(s: &Shared, id: u64) {
    let Some(thread) = s.thread(id) else { return };
    let Some(group) = &thread.group else { return };
    // A private chat keeps a transcript of each topic, the latest changing.
    if let Some(bot) = &thread.bot {
        if !group.topics.is_empty() {
            save_topic_transcript(&s.store, bot, group, group.topics.len() - 1);
        }
        return;
    }
    let name_of = |from: &Option<String>| match from {
        None => "User".to_string(),
        Some(bot) => s.store.bot(bot).map_or_else(|| "(removed bot)".into(), |b| b.handle()),
    };
    let lines: Vec<(String, String)> =
        group.messages.iter().filter(|m| !m.error).map(|m| (name_of(&m.from), m.text.clone())).collect();
    let started = if thread.creation_key.is_some() {
        s.store.group_of(thread).map(|g| g.created_at).or_else(|| group.messages.first().map(|m| m.at)).unwrap_or(thread.updated_at)
    } else {
        thread.id / 1000 // Preserve transcript filenames from timestamp-based ids.
    };
    let text = bots::transcript(&format!("Group chat: {}", thread.title), started, &lines);
    for bot in &group.bots {
        bots::save_transcript(bot, &bots::transcript_name("group-", id, started), &text);
    }
}
