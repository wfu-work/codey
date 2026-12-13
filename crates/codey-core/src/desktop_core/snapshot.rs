//! Incremental desktop state snapshots and transcript prefix delta tracking.

use super::*;

pub type SnapshotAgentEntry = (Option<String>, Result<Vec<agl::protocol::AgentInfo>, String>);

#[derive(Serialize, Deserialize)]
pub struct Snapshot {
    pub name: String,
    pub instance: String,
    pub revision: u64,
    pub reset: bool,
    pub events: Vec<HubEvent>,
    pub order: Vec<u64>,
    pub threads: Vec<Thread>,
    /// For a changed transcript, retain this many items from the requested revision.
    pub prefixes: HashMap<u64, usize>,
    pub prefs: Value,
    pub workspaces: Vec<Workspace>,
    pub tasks: Vec<ScheduledTask>,
    #[serde(default)]
    pub bots: Vec<Bot>,
    #[serde(default)]
    pub groups: Vec<Group>,
    pub running: HashSet<u64>,
    #[serde(default)]
    pub member_turns: HashMap<u64, (String, usize)>,
    #[serde(default)]
    pub active_peer_exchanges: HashMap<u64, Vec<crate::bots::PeerExchange>>,
    #[serde(default)]
    pub group_queued: HashSet<u64>,
    pub pending: HashMap<u64, VecDeque<PendingPrompt>>,
    pub notes: HashMap<u64, String>,
    pub unread: HashSet<u64>,
    pub steer: HashSet<u64>,
    pub background: HashMap<u64, Vec<agl::protocol::BackgroundTask>>,
    pub seen_at: HashMap<u64, u64>,
    pub hosts: Vec<crate::remote::Device>,
    pub agents: Vec<SnapshotAgentEntry>,
    pub reach: HashMap<String, Reach>,
    #[serde(default)]
    pub bots_unsupported: HashSet<String>,
    #[serde(default)]
    pub unloaded_remote: HashSet<u64>,
    #[serde(default)]
    pub loading_remote: HashSet<u64>,
    #[serde(default)]
    pub load_errors: HashMap<u64, String>,
}

#[derive(Default)]
pub(super) struct DesktopHistory {
    revision: u64,
    items: HashMap<u64, Vec<u64>>,
}

impl DesktopHistory {
    pub(super) fn thread(&mut self, thread: &Thread, incremental: bool) -> (Thread, usize) {
        let hashes: Vec<_> = thread.items.iter().map(crate::live::item_hash).collect();
        let from = self
            .items
            .get(&thread.id)
            .filter(|_| incremental)
            .map_or(0, |old| {
                old.iter().zip(&hashes).take_while(|(a, b)| a == b).count()
            });
        self.items.insert(thread.id, hashes);
        let mut delta = thread.meta_clone();
        delta.items.extend_from_slice(&thread.items[from..]);
        (delta, from)
    }
}

pub(super) fn snapshot(s: &Shared, params: &Value, history: &mut DesktopHistory) -> Result<Value> {
    let since = params["since"].as_u64().unwrap_or(0);
    let (rev, reset, events) = CORE_STATE.events_since(params["instance"].as_str(), since);
    let full = reset
        || events
            .iter()
            .any(|e| matches!(e, HubEvent::WorkspacesChanged));
    let changed: HashSet<_> = events
        .iter()
        .filter_map(|e| match e {
            HubEvent::ThreadChanged(id) => Some(*id),
            _ => None,
        })
        .collect();
    let threads = &s.store.threads;
    let reach = s
        .store
        .workspaces
        .iter()
        .filter_map(|w| w.device.as_ref())
        .map(|m| (m.clone(), crate::live::reach(m)))
        .collect();
    let supports_deltas = params["deltas"] == true;
    let same_base = !reset && history.revision == since;
    let mut records = Vec::new();
    let mut prefixes = HashMap::new();
    if supports_deltas {
        let present: HashSet<_> = threads.iter().map(|t| t.id).collect();
        history.items.retain(|id, _| present.contains(id));
    }
    for thread in threads {
        if full
            || changed.contains(&thread.id)
            || (supports_deltas && !history.items.contains_key(&thread.id))
        {
            if supports_deltas {
                let (record, from) = history.thread(thread, same_base);
                if from != 0 {
                    prefixes.insert(thread.id, from);
                }
                records.push(record);
            } else {
                records.push(thread.clone());
            }
        }
    }
    if supports_deltas {
        history.revision = rev;
    }
    Ok(serde_json::to_value(Snapshot {
        name: crate::remote::cached_devices()
            .into_iter()
            .find(|d| d.is_self)
            .map(|d| d.name)
            .unwrap_or_else(crate::remote::this_name),
        instance: CORE_STATE.instance().to_string(),
        revision: rev,
        reset,
        events,
        order: threads.iter().map(|t| t.id).collect(),
        threads: records,
        prefixes,
        prefs: preferences(&s.store),
        workspaces: s.store.workspaces.clone(),
        tasks: s.store.tasks.clone(),
        bots: s.store.bots.clone(),
        groups: s.store.groups.clone(),
        running: s.running.clone(),
        member_turns: s.member_turns.clone(),
        active_peer_exchanges: s.bot_runtime.active_peer_exchanges.clone(),
        group_queued: s.active_group_queues(),
        pending: s.pending_prompts.clone(),
        notes: s.notes.clone(),
        unread: s.unread.clone(),
        steer: s
            .running
            .iter()
            .filter(|id| s.can_steer(**id))
            .copied()
            .collect(),
        background: s.scheduler.tasks.clone(),
        seen_at: s.scheduler.tasks_seen_at.clone(),
        hosts: s.hosts().to_vec(),
        agents: s
            .agents_cache()
            .iter()
            .map(|(m, a)| (m.clone(), a.clone()))
            .collect(),
        reach,
        bots_unsupported: crate::sync::bots_unsupported(),
        unloaded_remote: s.remote.unloaded.keys().copied().collect(),
        loading_remote: s.remote.loading.clone(),
        load_errors: s.remote.errors.clone(),
    })?)
}

/// Inspect a full (non-delta) snapshot to determine whether any local work is
/// currently active. Used as a compatibility probe when attaching to an older
/// `codey serve` whose `hello` payload does not report `local_idle`.
pub fn snapshot_is_local_idle(snapshot: &Snapshot) -> bool {
    let local_threads: HashSet<u64> = snapshot
        .threads
        .iter()
        .filter(|t| t.machine.is_none())
        .map(|t| t.id)
        .collect();
    !snapshot.running.iter().any(|id| local_threads.contains(id))
        && !snapshot
            .pending
            .iter()
            .any(|(id, q)| !q.is_empty() && local_threads.contains(id))
        && !snapshot
            .member_turns
            .keys()
            .any(|id| local_threads.contains(id))
        && !snapshot
            .active_peer_exchanges
            .iter()
            .any(|(id, list)| !list.is_empty() && local_threads.contains(id))
        && !snapshot
            .group_queued
            .iter()
            .any(|id| local_threads.contains(id))
        && !snapshot.background.iter().any(|(id, list)| {
            local_threads.contains(id) && list.iter().any(agl::protocol::BackgroundTask::running)
        })
        && !snapshot.tasks.iter().any(|task| {
            task.device.is_none() && task.last_status == crate::tasks::RunStatus::Running
        })
}
