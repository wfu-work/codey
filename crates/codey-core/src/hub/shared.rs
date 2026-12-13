//! Shared runtime state queries and lifecycle helpers.

use super::*;

impl Shared {
    pub fn hosts(&self) -> &[remote::Device] {
        &self.devices.hosts
    }

    pub fn hosts_mut(&mut self) -> &mut Vec<remote::Device> {
        &mut self.devices.hosts
    }

    pub fn agents_cache(&self) -> &HashMap<Option<String>, Result<Vec<AgentInfo>, String>> {
        &self.devices.agents_cache
    }

    pub fn agents_cache_mut(&mut self) -> &mut HashMap<Option<String>, Result<Vec<AgentInfo>, String>> {
        &mut self.devices.agents_cache
    }

    pub fn detecting_mut(&mut self) -> &mut HashSet<Option<String>> {
        &mut self.devices.detecting
    }

    pub fn new(store: Store) -> Self {
        Self {
            store,
            sessions: HashMap::new(),
            running: HashSet::new(),
            project_locks: state::ProjectLocks::new(),
            member_turns: HashMap::new(),
            pending_prompts: HashMap::new(),
            unread: HashSet::new(),
            notes: HashMap::new(),
            devices: state::DeviceState::new(),
            ui: state::UiState::new(),
            scheduler: state::SchedulerState::new(),
            foreign_prompts: HashMap::new(),
            remote: state::RemoteState::new(),
            bot_runtime: state::BotRuntimeState::new(),
            client_group_queued: HashSet::new(),
            idle_compacted_turn: HashMap::new(),
        }
    }

    /// Whether remote thread `id` has metadata in memory without its transcript loaded.
    pub fn is_remote_unloaded(&self, id: u64) -> bool {
        self.remote.unloaded.contains_key(&id)
    }

    /// Whether a thread has content to show in lists, matching [`crate::live`]'s
    /// cross-device visibility rule: bot chats, threads with transcript items,
    /// active/pending turns, or unloaded remote transcripts.
    pub fn is_visible_thread(&self, thread: &Thread) -> bool {
        thread.is_bot_space()
            || !thread.items.is_empty()
            || self.running.contains(&thread.id)
            || self.pending_prompts.contains_key(&thread.id)
            || self.is_remote_unloaded(thread.id)
    }

    pub fn is_current_tab(&self, id: u64) -> bool {
        let target = self.parent_chat(id).unwrap_or(id);
        self.store.tabs.iter().any(|set| set.current() == Some(id) || set.current() == Some(target))
    }

    pub fn touch_remote_lru(&mut self, id: u64, approx_bytes: usize) {
        self.remote.lru_tick = self.remote.lru_tick.wrapping_add(1);
        let tick = self.remote.lru_tick;
        self.remote.lru.insert(id, (tick, approx_bytes));
    }

    /// Evict the least-recently-used remote transcripts (clearing `items` while
    /// keeping metadata) until both thread count and byte budget fit within limits.
    pub fn evict_remote_transcripts(&mut self, max_threads: usize, max_bytes: usize) -> Vec<u64> {
        let mut evicted = Vec::new();
        loop {
            let total_threads = self.remote.lru.len();
            let total_bytes: usize = self.remote.lru.values().map(|(_, b)| *b).sum();
            if total_threads <= max_threads && total_bytes <= max_bytes {
                break;
            }
            let victim = self
                .remote
                .lru
                .iter()
                .filter(|(id, _)| {
                    !self.running.contains(*id)
                        && !self.remote.loading.contains(*id)
                        && !self.remote.outbox.contains_key(*id)
                        && !self.is_shown(**id)
                        && !self.is_current_tab(**id)
                        && self.remote.last_requested != Some(**id)
                })
                .min_by_key(|(_, (tick, _))| *tick)
                .map(|(id, _)| *id);
            let Some(id) = victim else { break };
            self.remote.lru.remove(&id);
            if let Some(thread) = self.thread_mut(id) {
                let len = thread.items.len();
                if len > 0 {
                    let content = crate::sync::wire_content_hash(&thread.items);
                    thread.items.clear();
                    thread.items.shrink_to_fit();
                    self.remote.unloaded.insert(id, RemoteTranscript { len, content });
                    evicted.push(id);
                }
            }
        }
        evicted
    }

    pub fn thread(&self, id: u64) -> Option<&Thread> {
        self.store.threads.iter().find(|t| t.id == id)
    }

    pub fn thread_mut(&mut self, id: u64) -> Option<&mut Thread> {
        self.store.threads.iter_mut().find(|t| t.id == id)
    }

    pub fn reserve_shared_project(&mut self, id: u64, project: &std::path::Path) -> Result<(), String> {
        if let Some(owner) = self.project_locks.owner(project).filter(|owner| *owner != id) {
            let busy = self.sessions.contains_key(&owner)
                || self.running.contains(&owner)
                || self
                    .pending_prompts
                    .get(&owner)
                    .is_some_and(|pending| pending.iter().any(PendingPrompt::is_submitted));
            if busy {
                return Err(format!(
                    "project {} is already in use by active thread {owner}; choose a worktree for concurrent work",
                    project.display()
                ));
            }
        }
        self.project_locks.reserve(id, project);
        Ok(())
    }

    pub fn release_shared_project(&mut self, id: u64) {
        self.project_locks.release(id);
    }

    pub fn views(&self) -> &HashMap<u64, View> {
        self.ui.views()
    }

    pub fn views_mut(&mut self) -> &mut HashMap<u64, View> {
        self.ui.views_mut()
    }

    /// The thread's live agl session for its current agent, if open.
    pub fn live_agl_session(&self, id: u64) -> Option<&Session> {
        let thread = self.thread(id)?;
        self.sessions.get(&id).filter(|s| s.agent == thread.agent && s.machine == thread.machine)
    }

    /// A private chat owns the choices shown in its composer. Its current
    /// topic may still be finishing a turn with the previous choices.
    pub fn changed_private_chat(&self, id: u64) -> Option<&Thread> {
        let topic = self.thread(id)?;
        let chat = self.thread(topic.member_of?).filter(|chat| chat.is_bot_chat() && chat.bot == topic.bot)?;
        (topic.agent != chat.agent || topic.model != chat.model || topic.effort != chat.effort || topic.access != chat.access)
            .then_some(chat)
    }

    pub fn sync_private_topic(&mut self, id: u64) -> bool {
        let Some(chat) = self.changed_private_chat(id) else { return false };
        let (agent, model, effort, access) = (chat.agent.clone(), chat.model.clone(), chat.effort.clone(), chat.access.clone());
        let topic = self.thread_mut(id).expect("the topic was found");
        set_bot_model(topic, &agent, &model);
        topic.effort = effort;
        topic.access = access;
        true
    }

    pub fn can_steer(&self, id: u64) -> bool {
        self.running.contains(&id)
            // A scheduled prompt requesting a fresh session waits until the current turn is idle.
            && self.pending_prompts.get(&id).and_then(VecDeque::front).is_none_or(|p| !p.message.fresh)
            && self.changed_private_chat(id).is_none()
            && (self.remote.steer.contains(&id)
                || self.live_agl_session(id).is_some_and(|s| s.features.iter().any(|f| f == "steer")))
    }

    /// The device that keeps thread `id`'s record when it is another one
    /// (that device acts on it; this one only asks, and while it is out of
    /// reach the request fails). Legacy SSH records remain local until imported.
    pub fn remote_owner(&self, id: u64) -> Option<String> {
        self.thread(id)?.machine.clone().filter(|m| !crate::ssh::is_ssh(m) || crate::ssh::keeps_own(m))
    }

    /// The queue shown for another device's thread: what it has, then what
    /// is on its way there from here.
    pub fn rebuild_pending(&mut self, id: u64) {
        let mut queue: VecDeque<PendingPrompt> =
            self.remote.pending.get(&id).map(|list| list.iter().map(PendingPrompt::from_live).collect()).unwrap_or_default();
        for prompt in self.remote.outbox.get(&id).into_iter().flatten() {
            if !queue.iter().any(|p| p.turn_id == prompt.turn_id) {
                queue.push_back(prompt.clone());
            }
        }
        if queue.is_empty() {
            self.pending_prompts.remove(&id);
        } else {
            self.pending_prompts.insert(id, queue);
        }
    }

    /// What this device's thread `id` is doing, for the other devices.
    pub fn live_of(&self, id: u64) -> live::Live {
        live::Live {
            running: self.running.contains(&id),
            note: self.notes.get(&id).cloned(),
            steer: self.can_steer(id),
            pending: self.pending_prompts.get(&id).map(|q| q.iter().map(PendingPrompt::to_live).collect()).unwrap_or_default(),
            ended: self.remote.recent_ends.get(&id).map(|e| e.iter().cloned().collect()).unwrap_or_default(),
            tasks: self.scheduler.tasks.get(&id).cloned().unwrap_or_default(),
            member_turn: self.member_turns.get(&id).cloned(),
        }
    }

    /// Thread `id`'s background tasks to show: those running, then those
    /// that ended since its last message was sent here.
    pub fn shown_tasks(&self, id: u64) -> Vec<&BackgroundTask> {
        let since = self.scheduler.tasks_seen_at.get(&id).copied().unwrap_or(0);
        self.scheduler.tasks
            .get(&id)
            .map(|tasks| tasks.iter().filter(|t| t.running() || t.ended_at.unwrap_or(0) > since).collect())
            .unwrap_or_default()
    }

    /// Whether thread `id` has a background task running.
    pub fn has_running_task(&self, id: u64) -> bool {
        self.scheduler.tasks.get(&id).is_some_and(|tasks| tasks.iter().any(BackgroundTask::running))
    }

    pub fn record_end(&mut self, id: u64, turn_id: &str, error: Option<String>) {
        // TurnEnded may append an error and delimiter after this event.
        // The preceding items include the agent reply for this turn.
        let items_end = self.thread(id).map(|t|t.items.len());
        let ends = self.remote.recent_ends.entry(id).or_default();
        ends.push_back(live::Ended { turn_id: turn_id.to_string(), error, items_end });
        while ends.len() > live::KEPT_ENDS {
            ends.pop_front();
        }
    }

    pub fn is_busy(&self, id: u64) -> bool {
        self.running.contains(&id)
            || self.pending_prompts.get(&id).and_then(VecDeque::front).is_some_and(PendingPrompt::is_submitted)
    }

    /// Local/all group thread IDs that currently have queued sequential bot targets.
    pub fn active_group_queues(&self) -> HashSet<u64> {
        self.bot_runtime
            .group_queue
            .iter()
            .filter_map(|(&id, q)| (!q.is_empty()).then_some(id))
            .collect()
    }

    /// Whether no local agent turn, queued prompt, bot reply, sequential group
    /// queue, background task, peer exchange, or scheduled task is currently active
    /// on this device. Remote threads mirrored from other devices do not count as
    /// local work.
    pub fn is_idle(&self) -> bool {
        let is_local = |id: u64| self.thread(id).is_some_and(|t| t.machine.is_none());
        !self.running.iter().any(|&id| is_local(id))
            && !self
                .pending_prompts
                .iter()
                .any(|(&id, q)| !q.is_empty() && is_local(id))
            && !self.member_turns.keys().any(|&id| is_local(id))
            && !self
                .bot_runtime
                .group_queue
                .iter()
                .any(|(&id, q)| !q.is_empty() && is_local(id))
            && !self.client_group_queued.iter().any(|&id| is_local(id))
            && self.scheduler.task_runs.is_empty()
            && !self.store.tasks.iter().any(|task| {
                task.device.is_none() && task.last_status == crate::tasks::RunStatus::Running
            })
            && !self
                .scheduler
                .tasks
                .iter()
                .any(|(&id, list)| is_local(id) && list.iter().any(BackgroundTask::running))
            && !self
                .bot_runtime
                .active_peer_exchanges
                .iter()
                .any(|(&id, list)| !list.is_empty() && is_local(id))
    }

    /// The bots of group chat `id` at work on an answer, by bot id.
    pub fn group_busy(&self, id: u64) -> Vec<String> {
        self.thread(id)
            .and_then(|t| t.group.as_ref())
            .map(|g| {
                g.bots
                    .iter()
                    .filter(|b| g.members.get(*b).is_some_and(|m| at_work(self, *m)))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn bot_reply_turn(&self, chat: u64, message: &GroupMessage) -> Option<(u64, Range<usize>)> {
        let member = self.thread(message.thread?)?;
        let work = message.work.clone()?;
        let items = member.items.get(work.clone())?;
        (member.member_of == Some(chat) && member.bot.as_ref()? == message.from.as_ref()?
            && matches!(items.first(), Some(ChatItem::User(_))))
            .then_some((member.id, work))
    }

    pub fn bot_active_turn(&self, chat: u64, bot: &str) -> Option<(u64, Range<usize>)> {
        let id = *self.thread(chat)?.group.as_ref()?.members.get(bot)?;
        let member = self.thread(id)?;
        let (_, start) = self.member_turns.get(&id)?;
        (member.member_of == Some(chat) && member.bot.as_deref() == Some(bot)
            && matches!(member.items.get(*start), Some(ChatItem::User(_))))
            .then_some((id, *start..member.items.len()))
    }

    /// The conversation a user opens for `id`: its parent bot/group chat when
    /// `id` is a hidden member/topic thread.
    pub fn parent_chat(&self, id: u64) -> Option<u64> {
        self.thread(id).and_then(|t| t.member_of)
    }

    /// Whether some window shows thread `id`, or its parent bot/group chat.
    pub fn is_shown(&self, id: u64) -> bool {
        let target = self.parent_chat(id).unwrap_or(id);
        self.views().values().any(|v| v.active == Some(id) || v.active == Some(target))
    }

    /// The window showing workspace `id`, other than panel `except`'s.
    pub fn view_of(&self, workspace: &str, except: u64) -> Option<View> {
        self.views()
            .iter()
            .find(|(panel, v)| **panel != except && v.workspace.as_deref() == Some(workspace))
            .map(|(_, v)| v.clone())
    }

    /// Whether `machine` can run a conversation now: its connection is up,
    /// or the device list says it is reachable.
    pub fn machine_online(&self, machine: &str) -> bool {
        agl_bridge::is_connected(machine) || self.hosts().iter().any(|h| h.id == machine && h.usable())
    }

    /// Whether `machine` is no longer one of the account's devices or
    /// paired devices (an old route to one), so what came through it is
    /// left over. A server reached over SSH is kept here alone, never gone.
    pub fn machine_gone(&self, machine: &str) -> bool {
        !crate::ssh::is_ssh(machine)
            && !agl_bridge::is_connected(machine)
            && !self.hosts().iter().any(|h| h.id == machine)
            && !crate::remote::cached_devices().iter().any(|d| d.id == machine)
    }

    /// Once no thread is left on gone route `machine`, the workspaces made
    /// here to show its threads go too.
    /// Whether any went. The caller switches the migrating thread first.
    pub fn drop_route(&mut self, machine: &str) -> bool {
        if self.store.threads.iter().any(|t| t.machine.as_deref() == Some(machine)) {
            return false;
        }
        let before = self.store.workspaces.len();
        self.store.workspaces.retain(|w| w.device.as_deref() != Some(machine));
        self.store.workspaces.len() != before
    }

    /// A machine's name: as the relay lists it, else as it was when a
    /// thread started there.
    pub fn machine_name(&self, id: &str, fallback: Option<&str>) -> String {
        self.hosts()
            .iter()
            .find(|h| h.id == id)
            .map(|h| h.name.clone())
            .or_else(|| fallback.map(str::to_string))
            .or_else(|| Some(remote::name_of(id)).filter(|name| name != id))
            .unwrap_or_else(|| "another machine".into())
    }

    /// Forget the panels of windows that closed (an editor window can keep
    /// its main window's panel alive).
    pub fn prune(&mut self, alive: impl Fn(&View) -> bool) {
        let before = self.views().len();
        self.views_mut().retain(|_, v| alive(v));
        if self.views().len() != before {
            self.save_windows();
        }
    }

    /// Remember which workspaces the windows show, to open them next time.
    pub fn save_windows(&mut self) {
        if QUITTING.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let mut views: Vec<&View> = self.views().values().collect();
        views.sort_by_key(|v| v.order);
        let mut windows: Vec<String> = Vec::new();
        for id in views.into_iter().filter_map(|v| v.workspace.clone()) {
            if !windows.contains(&id) {
                windows.push(id);
            }
        }
        if windows != self.store.windows {
            self.store.windows = windows;
            self.store.save();
        }
    }

    /// The workspaces the windows of the last run showed, still here.
    pub fn windows_to_restore(&self) -> Vec<String> {
        self.store.windows.iter().filter(|id| self.store.workspaces.iter().any(|w| &w.id == *id)).cloned().collect()
    }

    /// A workspace no window shows, the one used last first.
    pub fn free_workspace(&self) -> Option<String> {
        let free = |id: &String| !self.views().values().any(|v| v.workspace.as_ref() == Some(id));
        self.store
            .active_workspace
            .clone()
            .filter(free)
            .or_else(|| self.store.workspaces.iter().map(|w| w.id.clone()).find(free))
    }

    pub fn take_pending_prompt(&mut self, id: u64, turn_id: &str) -> Option<PendingPrompt> {
        let prompts = self.pending_prompts.get_mut(&id)?;
        prompts.front().filter(|prompt| prompt.turn_id == turn_id)?;
        let pending = prompts.pop_front();
        if prompts.is_empty() {
            self.pending_prompts.remove(&id);
        }
        pending
    }

    /// Close the record of task `id`'s run under way with how the task
    /// says it went.
    pub fn close_task_row(&mut self, id: &str) {
        let Some(row) = self.scheduler.task_rows.remove(id) else { return };
        if let Some(task) = self.store.tasks.iter().find(|task| task.id == id) {
            self.store.finish_task_run(row, task.last_status, task.last_error.as_deref(), task.last_thread);
        }
    }

    /// Whether turn `turn_id` of thread `id` is a message sent from here.
    pub fn is_own_turn(&self, id: u64, turn_id: &str) -> bool {
        self.pending_prompts.get(&id).is_some_and(|prompts| prompts.iter().any(|p| p.turn_id == turn_id))
    }

    /// The message of a turn another device started, once it starts.
    pub fn take_foreign_prompt(&mut self, id: u64, turn_id: &str) -> Option<UserMessage> {
        let prompts = self.foreign_prompts.get_mut(&id)?;
        let message = prompts.remove(turn_id);
        if prompts.is_empty() {
            self.foreign_prompts.remove(&id);
        }
        message
    }

    pub fn pending_prompt_mut(&mut self, id: u64, turn_id: &str) -> Option<&mut PendingPrompt> {
        self.pending_prompts.get_mut(&id)?.front_mut().filter(|p| p.turn_id == turn_id)
    }
}

