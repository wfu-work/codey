//! Value objects that group `Shared` state by ownership and lifecycle.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use agl::protocol::AgentInfo;
use agl::protocol::BackgroundTask;

use super::{PendingPrompt, RemoteTranscript, View};

pub struct DeviceState {
    pub hosts: Vec<crate::remote::Device>,
    pub agents_cache: HashMap<Option<String>, Result<Vec<AgentInfo>, String>>,
    pub detecting: HashSet<Option<String>>,
}

impl DeviceState {
    pub fn new() -> Self {
        Self { hosts: Vec::new(), agents_cache: HashMap::new(), detecting: HashSet::new() }
    }
}

pub struct SchedulerState {
    pub task_runs: HashMap<String, (String, u64)>,
    pub task_rows: HashMap<String, i64>,
    pub tasks: HashMap<u64, Vec<BackgroundTask>>,
    pub tasks_seen_at: HashMap<u64, u64>,
}

impl SchedulerState {
    pub fn new() -> Self {
        Self {
            task_runs: HashMap::new(),
            task_rows: HashMap::new(),
            tasks: HashMap::new(),
            tasks_seen_at: HashMap::new(),
        }
    }
}

pub struct RemoteState {
    pub pending: HashMap<u64, Vec<crate::live::Pending>>,
    pub outbox: HashMap<u64, Vec<PendingPrompt>>,
    pub steer: HashSet<u64>,
    pub recent_ends: HashMap<u64, std::collections::VecDeque<crate::live::Ended>>,
    pub unloaded: HashMap<u64, RemoteTranscript>,
    pub loading: HashSet<u64>,
    pub errors: HashMap<u64, String>,
    pub lru: HashMap<u64, (u64, usize)>,
    pub lru_tick: u64,
    pub last_requested: Option<u64>,
}

impl RemoteState {
    pub fn new() -> Self {
        Self {
            pending: HashMap::new(),
            outbox: HashMap::new(),
            steer: HashSet::new(),
            recent_ends: HashMap::new(),
            unloaded: HashMap::new(),
            loading: HashSet::new(),
            errors: HashMap::new(),
            lru: HashMap::new(),
            lru_tick: 0,
            last_requested: None,
        }
    }
}

pub struct BotRuntimeState {
    pub group_hops: HashMap<u64, u32>,
    pub group_queue: HashMap<u64, std::collections::VecDeque<agc_core::RouteTarget>>,
    pub bot_health: HashMap<String, agc_core::MemberHealth>,
    pub group_planning_tried: HashMap<u64, Vec<String>>,
    pub group_turn_can_plan: HashMap<u64, bool>,
    pub group_seen_backup: HashMap<u64, usize>,
    pub active_peer_exchanges: HashMap<u64, Vec<crate::bots::PeerExchange>>,
}

impl BotRuntimeState {
    pub fn new() -> Self {
        Self {
            group_hops: HashMap::new(),
            group_queue: HashMap::new(),
            bot_health: HashMap::new(),
            group_planning_tried: HashMap::new(),
            group_turn_can_plan: HashMap::new(),
            group_seen_backup: HashMap::new(),
            active_peer_exchanges: HashMap::new(),
        }
    }
}

pub struct ProjectLocks {
    owners: HashMap<PathBuf, u64>,
}

impl ProjectLocks {
    pub fn new() -> Self {
        Self { owners: HashMap::new() }
    }

    pub fn owner(&self, project: &Path) -> Option<u64> {
        let key = project.canonicalize().unwrap_or_else(|_| project.to_path_buf());
        self.owners.get(&key).copied()
    }

    pub fn reserve(&mut self, id: u64, project: &Path) {
        let key = project.canonicalize().unwrap_or_else(|_| project.to_path_buf());
        self.owners.insert(key, id);
    }

    pub fn release(&mut self, id: u64) {
        self.owners.retain(|_, owner| *owner != id);
    }
}

pub struct UiState {
    views: HashMap<u64, View>,
}

impl UiState {
    pub fn new() -> Self {
        Self { views: HashMap::new() }
    }

    pub fn views(&self) -> &HashMap<u64, View> {
        &self.views
    }

    pub fn views_mut(&mut self) -> &mut HashMap<u64, View> {
        &mut self.views
    }
}
