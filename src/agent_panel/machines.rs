//! Machine detection, scheduled tasks UI, overview pickers, and turn block rendering.

use super::*;

impl AgentPanel {
    // ---- Machines ---------------------------------------------------------

    /// The machine the composer talks to: the open thread's, or the next
    /// new thread's.
    pub(super) fn context_machine(&self) -> Option<String> {
        match self.active_thread() {
            Some(thread) => thread.machine.clone(),
            None => self.machine.clone(),
        }
    }

    pub(crate) fn machine_online(&self, machine: &str) -> bool {
        self.s().machine_online(machine)
    }

    pub(crate) fn machine_name(&self, id: &str, fallback: Option<&str>) -> String {
        self.s().machine_name(id, fallback)
    }

    // ---- Scheduled tasks ----------------------------------------------------

    /// Every scheduled task of this device.
    pub(crate) fn tasks(&self) -> Vec<ScheduledTask> {
        self.s().store.tasks.clone()
    }

    /// The open thread, and the tasks that continue it or started it.
    pub(crate) fn thread_tasks(&self) -> Option<(u64, Vec<ScheduledTask>)> {
        let thread = self.active_thread()?;
        let tasks = self.s().store.tasks.iter().filter(|task| task.concerns(&thread)).cloned().collect();
        Some((thread.id, tasks))
    }

    /// How large the open thread's context was after its last turn.
    pub(crate) fn thread_context(&self) -> Option<crate::threads::ContextUsage> {
        self.active_thread()?.context
    }

    pub(crate) fn thread_title(&self, id: u64) -> Option<String> {
        self.s().thread(id).filter(|t| t.can_open_chat()).map(|t| t.title.clone())
    }

    pub(crate) fn thread_machine(&self, id: u64) -> Option<String> {
        self.s().thread(id).and_then(|t| t.machine.clone())
    }

    /// Where a task made in thread `id` sends its runs: a bot's chat to the
    /// bot, a group's to the group (their chats run no agent of their own),
    /// any other thread to itself.
    pub(crate) fn task_target_for(&self, id: u64) -> crate::tasks::Target {
        use crate::tasks::Target;
        let s = self.s();
        let Some(thread) = s.thread(id) else { return Target::Thread(id) };
        match (&thread.bot, s.store.group_of(thread)) {
            (Some(bot), _) if thread.is_bot_chat() => Target::Bot(bot.clone()),
            (None, Some(group)) if thread.is_group_chat() => Target::Group(group.id.clone()),
            _ => Target::Thread(id),
        }
    }

    /// What a task's runs go to is called: the thread, the bot, the group.
    pub(crate) fn task_target_name(&self, target: &crate::tasks::Target) -> Option<String> {
        use crate::tasks::Target;
        let s = self.s();
        match target {
            Target::NewThread => None,
            Target::Thread(id) => s.thread(*id).map(|t| t.title.clone()),
            Target::Bot(id) => s.store.bot(id).map(|b| b.name.clone()),
            Target::Group(id) => s.store.group(id).map(|g| g.name.clone()),
        }
    }

    /// What a task made now starts its threads with: thread `thread`'s own
    /// choices, or the ones under the composer for the next new thread.
    pub(crate) fn task_context(&self, thread: Option<u64>) -> Option<RunContext> {
        if let Some(id) = thread {
            return self.s().thread(id).map(RunContext::of_thread);
        }
        let project = self.picked_project(None);
        let git = self.project_git.is_some() && self.git_project == self.project_target(None);
        Some(RunContext {
            machine: self.machine.clone(),
            machine_name: self.machine.as_deref().map(|machine| self.machine_name(machine, None)),
            project,
            workspace: self.workspace.clone(),
            agent: self.agent.clone()?,
            access: self.access.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
            // Going on in a worktree picked, or making one each run.
            worktree: git && self.use_worktree && self.reuse_worktree.is_none(),
            reuse_worktree: self.reuse_worktree.clone().filter(|_| git),
            start_branch: self.start_branch.clone().filter(|_| git && self.reuse_worktree.is_none()),
        })
    }

    /// What a task made for `device` starts its threads with: `thread`'s own
    /// choices, or the composer's choices when `device` matches it, or that
    /// device's defaults.
    pub(crate) fn task_context_for_device(&self, thread: Option<u64>, device: Option<&str>) -> Option<RunContext> {
        if thread.is_some() || device == self.machine.as_deref() {
            return self.task_context(thread);
        }
        let s = self.s();
        let enabled = s.store.enabled_agents_for(device);
        let key = device.map(str::to_owned);
        let agent = s
            .agents_cache()
            .get(&key)
            .and_then(|r| r.as_deref().ok())
            .and_then(|list| {
                list.iter()
                    .find(|a| a.available && enabled.contains(&a.id))
                    .or_else(|| list.iter().find(|a| a.available))
                    .map(|a| a.id.clone())
            })
            .or_else(|| enabled.first().cloned())
            .or_else(|| self.agent.clone())?;
        let machine = device.map(str::to_owned);
        let machine_name = device.map(|id| s.machine_name(id, None));
        let project = device
            .and_then(|id| s.store.remote_dirs.get(id).cloned())
            .or_else(|| {
                s.store
                    .workspaces
                    .iter()
                    .find(|w| w.device.as_deref() == device)
                    .and_then(|w| w.projects.first().cloned())
            });
        let workspace = s
            .store
            .workspaces
            .iter()
            .find(|w| w.device.as_deref() == device)
            .map(|w| w.id.clone());
        Some(RunContext {
            machine,
            machine_name,
            project,
            workspace,
            agent,
            access: self.access.clone(),
            model: None,
            effort: None,
            worktree: false,
            reuse_worktree: None,
            start_branch: None,
        })
    }

    /// "Codex · GPT-5 · Mac mini · codey-desktop · New worktree".
    pub(crate) fn task_context_label(&self, context: &RunContext, cx: &App) -> String {
        let mut parts = Vec::new();
        if !context.agent.is_empty() {
            let agent = self
                .s()
                .agents_cache()
                .get(&context.machine)
                .and_then(|r| r.as_deref().ok())
                .and_then(|agents| agents.iter().find(|a| a.id == context.agent).map(|a| a.name.clone()))
                .or_else(|| {
                    self.local_agents()
                        .and_then(|agents| agents.into_iter().find(|a| a.id == context.agent).map(|a| a.name))
                })
                .unwrap_or_else(|| agent_name(&context.agent));
            parts.push(agent);
            if context.model.is_some() {
                parts.push(self.model_label(&context.agent, context.model.as_deref(), cx));
            }
        }
        parts.push(match context.machine.as_deref() {
            Some(machine) => self.machine_name(machine, context.machine_name.as_deref()),
            None => t("This device").to_string(),
        });
        parts.push(match &context.project {
            Some(project) => crate::threads::project_label(project),
            None => t("No project").to_string(),
        });
        if context.worktree {
            parts.push(t("New worktree").to_string());
        }
        if let Some(branch) = &context.start_branch {
            parts.push(branch.clone());
        }
        parts.join(" · ")
    }

    pub(crate) fn save_task(&mut self, task: ScheduledTask, cx: &mut Context<Self>) {
        self.hub.update(cx, |hub, cx| hub.save_task(task, cx));
    }

    pub(crate) fn delete_task(&mut self, id: &str, cx: &mut Context<Self>) {
        self.hub.update(cx, |hub, cx| hub.delete_task(id, cx));
    }

    pub(crate) fn set_task_enabled(&mut self, id: &str, enabled: bool, cx: &mut Context<Self>) {
        self.hub.update(cx, |hub, cx| hub.set_task_enabled(id, enabled, cx));
    }

    pub(crate) fn run_task_now(&mut self, id: &str, cx: &mut Context<Self>) {
        self.hub.update(cx, |hub, cx| hub.run_task_now(id, cx));
    }


    /// Look the account's machines up now, e.g. right after signing in.
    pub fn refresh_hosts(&mut self, cx: &mut Context<Self>) {
        self.hub.update(cx, |hub, cx| hub.refresh_hosts(cx));
    }

    /// Run the next new thread on `machine`; `None` is this one.
    pub(super) fn set_machine(&mut self, machine: Option<String>, cx: &mut Context<Self>) {
        // Another device has other projects.
        if machine != self.machine {
            self.shown_project = ProjectSelection::All;
        }
        self.machine = machine.clone();
        self.sm().store.machine = machine;
        self.s().store.save();
        self.project_picker_open = false;
        self.picked_bot = None;
        self.sync_machine(cx);
        cx.notify();
    }

    /// Show the agents of the machine the composer talks to.
    pub(super) fn sync_machine(&mut self, cx: &mut Context<Self>) {
        let machine = self.context_machine();
        if self.agents_machine == machine {
            // A different chat on the same device can have a different agent.
            if self.agents.is_some() {
                self.show_agents(cx);
            }
            return;
        }
        self.agents_machine = machine.clone();
        self.picker.update(cx, |picker, cx| picker.set_machine(machine.clone(), cx));
        let cached = matches!(self.s().agents_cache().get(&machine), Some(Ok(_)));
        if cached {
            self.show_agents(cx);
        } else {
            self.agents = None;
            self.detect_agents(machine, cx);
        }
        cx.notify();
    }

    /// Whether an agent is offered for threads on this device (Settings → Agents).
    pub fn agent_enabled(&self, agent: &str) -> bool {
        self.agent_enabled_on(None, agent)
    }

    /// Whether an agent is offered for threads on `machine` (`None` is this device).
    pub fn agent_enabled_on(&self, machine: Option<&str>, agent: &str) -> bool {
        self.s().store.is_agent_enabled_for(machine, agent)
    }

    /// Enabled (and installed, once detected) agent ids for `machine` (`None` is this device).
    pub(crate) fn enabled_agents_for(&self, machine: Option<&str>) -> Vec<String> {
        let s = self.s();
        let enabled = s.store.enabled_agents_for(machine);
        let key = machine.map(str::to_owned);
        if let Some(Ok(list)) = s.agents_cache().get(&key) {
            return enabled
                .iter()
                .filter(|id| list.iter().any(|a| &a.id == *id && a.available))
                .cloned()
                .collect();
        }
        enabled.to_vec()
    }

    /// Display name for an agent id using detected agents if available, else
    /// the built-in registry name or a capitalized id.
    pub(crate) fn agent_display_name_on(&self, machine: Option<&str>, agent: &str) -> String {
        let key = machine.map(ToOwned::to_owned);
        if let Some(Ok(list)) = self.s().agents_cache().get(&key)
            && let Some(info) = list.iter().find(|a| a.id == agent || crate::agl_bridge::agent_base(&a.id) == agent)
        {
            return info.name.clone();
        }
        let cfg = agl::config::Config::load().unwrap_or_default();
        if let Some(def) = agl::agents::find_def(&cfg, agent) {
            return def.name;
        }
        let mut chars = agent.chars();
        match chars.next() {
            Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
            None => agent.to_string(),
        }
    }

    pub fn set_agent_enabled(&mut self, agent: &str, enabled: bool, cx: &mut Context<Self>) {
        self.set_agent_enabled_on(None, agent, enabled, cx);
    }

    pub fn set_agent_enabled_on(&mut self, machine: Option<&str>, agent: &str, enabled: bool, cx: &mut Context<Self>) {
        self.sm().store.set_agent_enabled_for(machine, agent, enabled);
        self.s().store.save();
        // Every window's picker offers what is on now.
        self.hub.update(cx, |hub, cx| hub.announce(HubEvent::AgentsChanged, cx));
    }

    pub(crate) fn workspace_machine(&self) -> Option<String> {
        self.machine.clone()
    }

    pub(crate) fn settings_devices(&self) -> Vec<(String, String)> {
        self.s().hosts().iter().filter(|host| !host.is_self && (host.shares || host.ssh))
            .map(|host| (host.id.clone(), host.name.clone())).collect()
    }

    pub(crate) fn device_agents_result(&self, machine: &str) -> Option<Result<Vec<AgentInfo>, String>> {
        self.s().agents_cache().get(&Some(machine.to_owned())).cloned()
    }

    pub(crate) fn load_device_agents(&mut self, machine: String, refresh: bool, cx: &mut Context<Self>) {
        if refresh {
        self.sm().agents_cache_mut().remove(&Some(machine.clone()));
        }
        if self.device_agents_result(&machine).is_none() {
            self.detect_agents(Some(machine), cx);
        }
    }

    /// This machine's agents, once detected (Settings → Agents).
    pub fn local_agents(&self) -> Option<Vec<AgentInfo>> {
        match self.s().agents_cache().get(&None) {
            Some(Ok(agents)) => Some(agents.clone()),
            _ => None,
        }
    }

    /// How looking for this machine's agents went: `None` while it runs or
    /// before it has (a thread on another device looks there instead).
    pub fn local_agents_result(&self) -> Option<Result<Vec<AgentInfo>, String>> {
        self.s().agents_cache().get(&None).cloned()
    }

    /// Look for this machine's agents again, after they could not be listed.
    pub fn retry_local_agents(&mut self, cx: &mut Context<Self>) {
        self.sm().agents_cache_mut().remove(&None);
        self.detect_agents(None, cx);
        cx.notify();
    }

    /// Look for the agents of the machine the composer talks to again, after
    /// they could not be listed.
    pub(super) fn retry_agents(&mut self, cx: &mut Context<Self>) {
        let machine = self.agents_machine.clone();
        self.sm().agents_cache_mut().remove(&machine);
        self.agents = None;
        self.detect_agents(machine, cx);
        cx.notify();
    }

    /// Look for this machine's agents again, after their settings changed.
    pub fn redetect_local_agents(&mut self, cx: &mut Context<Self>) {
        self.detect_agents(None, cx);
    }

    /// The arguments appended to an agent's launch arguments here.
    pub fn agent_args(&self, agent: &str) -> Vec<String> {
        self.s().store.agent_args.get(agent).cloned().unwrap_or_default()
    }

    pub fn set_agent_args(&mut self, agent: &str, args: Vec<String>, cx: &mut Context<Self>) {
        if args.is_empty() {
            self.sm().store.agent_args.remove(agent);
        } else {
            self.sm().store.agent_args.insert(agent.to_string(), args);
        }
        self.s().store.save();
        cx.notify();
    }

    pub(super) fn detect_agents(&mut self, machine: Option<String>, cx: &mut Context<Self>) {
        self.hub.update(cx, |hub, cx| hub.detect_agents(machine, cx));
    }

    /// Hand `agents_machine`'s detected agents to the composer and picker.
    pub(super) fn show_agents(&mut self, cx: &mut Context<Self>) {
        let machine = self.agents_machine.clone();
        let agents = self.s().agents_cache().get(&machine).cloned();
        self.agents = agents;
        if let Some(Ok(agents)) = &self.agents {
            let enabled = self.s().store.enabled_agents_for(machine.as_deref()).to_vec();
            let usable = |a: &AgentInfo| a.available && enabled.contains(&a.id);
            // The next new thread's agent must be one installed and enabled there.
            if machine == self.machine && self.agent.as_deref().is_none_or(|id| !agents.iter().any(|a| a.id == id && usable(a))) {
                self.agent = agents.iter().find(|a| usable(a)).map(|a| a.id.clone());
                self.model = None;
            }
            // Starred models of agents turned off stay starred, out of sight.
            let favorites: Vec<(String, String)> =
                self.s().store.favorites.iter().filter(|(a, _)| enabled.contains(a)).cloned().collect();
            let agent = self.composer_selection(self.active_thread().as_deref()).0;
            // The picker offers the enabled agents, and the open thread's
            // own even if it has been turned off since.
            let offered: Vec<AgentInfo> = agents
                .iter()
                .filter(|a| usable(a) || agent.as_deref() == Some(a.id.as_str()))
                .cloned()
                .collect();
            self.picker.update(cx, |picker, cx| {
                picker.set_agents(&offered, cx);
                picker.set_favorites(favorites, cx);
                // Load the agent's models for its label and efforts.
                if let Some(agent) = agent.filter(|id| !id.is_empty()) {
                    picker.ensure_models(&agent, cx);
                }
            });
        }
        cx.notify();
    }


    /// What changed in the shared state, for this window.
    pub(super) fn on_hub_event(&mut self, _: &Entity<Hub>, event: &HubEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            HubEvent::TurnFinished => {
                // Re-probe remote file mtimes and inline image previews on the
                // next render so newly generated/overwritten remote files update.
                self.remote_file_mtimes.borrow_mut().clear();
                self.remote_image_previews.borrow_mut().clear();
                cx.emit(AgentPanelEvent::TurnFinished);
            }
            HubEvent::ThreadChanged(id) => {
                if self.active == Some(*id) {
                    self.follow_to_bottom();
                } else if self.group_follow
                    && self.s().thread(*id).and_then(|member| member.member_of).is_some_and(|chat| self.active == Some(chat))
                {
                    self.group_list.scroll_to_end();
                }
            }
            HubEvent::ThreadRemoved(id) => {
                let id = *id;
                let current = self.navigation_history.get(self.navigation_index).copied();
                self.navigation_history.retain(|visited| *visited != id);
                self.navigation_index = current
                    .and_then(|current| self.navigation_history.iter().position(|visited| *visited == current))
                    .unwrap_or_else(|| self.navigation_history.len().saturating_sub(1));
                if self.active == Some(id) {
                    let current = self.tab_set_mut().current();
                    self.active = current;
                    self.sync_machine(cx);
                }
            }
            HubEvent::AgentsDetected(machine) => {
                self.refresh_bot_dialog_agents(Some(machine.as_deref()), cx);
                if &self.agents_machine == machine {
                    self.show_agents(cx);
                }
            }
            HubEvent::AgentsChanged => {
                self.refresh_bot_dialog_agents(None, cx);
                self.show_agents(cx);
            }
            HubEvent::WorkspacesChanged => self.leave_gone_workspace(window, cx),
            HubEvent::TasksChanged => cx.emit(AgentPanelEvent::TasksChanged),
        }
        cx.notify();
    }

    pub(super) fn on_picker_event(
        &mut self,
        _: &Entity<ModelPicker>,
        event: &ModelPickerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ModelPickerEvent::Select { agent, model, effort, done } => {
                self.choose_model(agent.clone(), model.clone(), effort.clone(), cx);
                // Picking a model leaves the picker open for its effort;
                // picking the effort (or a model without any) closes it.
                if *done {
                    self.picker_open = false;
                    if self.overview_picker_open {
                        self.overview_picker_open = false;
                        cx.emit(AgentPanelEvent::CloseOverview);
                    }
                    self.focus_composer(window, cx);
                }
            }
            ModelPickerEvent::OpenAgentSettings => {
                self.picker_open = false;
                if self.overview_picker_open {
                    self.overview_picker_open = false;
                    cx.emit(AgentPanelEvent::CloseOverview);
                }
                cx.emit(AgentPanelEvent::OpenAgentSettings);
            }
            ModelPickerEvent::SignIn { command } => {
                self.picker_open = false;
                if self.overview_picker_open {
                    self.overview_picker_open = false;
                    cx.emit(AgentPanelEvent::CloseOverview);
                }
                cx.emit(AgentPanelEvent::RunInTerminal(command.clone()));
            }
            ModelPickerEvent::ToggleFavorite { agent, model } => {
                let key = (agent.clone(), model.clone());
                if let Some(ix) = self.s().store.favorites.iter().position(|f| *f == key) {
                    self.sm().store.favorites.remove(ix);
                } else {
                    self.sm().store.favorites.push(key);
                }
                let favorites = self.s().store.favorites.clone();
                self.picker
                    .update(cx, |picker, cx| picker.set_favorites(favorites.clone(), cx));
                if let Some((dialog, _)) = &self.bot_dialog {
                    dialog.update(cx, |dialog, cx| dialog.set_favorites(favorites, cx));
                }
                self.s().store.save();
            }
        }
        cx.notify();
    }

    /// A model's display name, e.g. "Claude Sonnet 5.5"; `None` is the agent's default.
    pub(super) fn model_label(&self, agent: &str, model: Option<&str>, cx: &App) -> String {
        let models = self.picker.read(cx).models(agent).unwrap_or_default();
        let info = match model {
            Some(id) => models.iter().find(|m| m.id == id),
            None => models.iter().find(|m| m.default).or_else(|| models.first()),
        };
        match (info, model) {
            (Some(info), _) => model_display_name(agent, info),
            (None, Some(id)) => id.to_string(),
            (None, None) => self.agent_display_name(agent),
        }
    }

    /// The efforts the agent's model accepts.
    pub(super) fn model_efforts(&self, agent: &str, model: Option<&str>, cx: &App) -> Vec<String> {
        let models = self.picker.read(cx).models(agent).unwrap_or_default();
        match model {
            Some(id) => models.iter().find(|m| m.id == id),
            None => models.iter().find(|m| m.default).or_else(|| models.first()),
        }
        .map(|m| m.efforts.clone())
        .unwrap_or_default()
    }

    /// Pick the agent and model: for the open thread (a handoff when the
    /// agent changes), or for the next new one.
    pub(super) fn choose_model(&mut self, agent: String, model: Option<String>, effort: Option<Option<String>>, cx: &mut Context<Self>) {
        // The default model is the one with no explicit choice.
        let model = model.filter(|m| m != "default");
        let private_chat = self.active_thread().is_some_and(|thread| thread.is_bot_chat());
        let active = {
            let s = self.s();
            self.active.filter(|id| {
                private_chat
                    || s.thread(*id).is_some_and(|t| {
                        !t.items.is_empty() || s.pending_prompts.contains_key(id) || s.is_remote_unloaded(*id)
                    })
            })
        };
        if let Some(id) = active {
            let Some((from_agent, from_model)) = self.s().thread(id).map(|t| (t.agent.clone(), t.model.clone())) else {
                return;
            };
            let from_label = self.model_label(&from_agent, from_model.as_deref(), cx);
            let to_label = self.model_label(&agent, model.as_deref(), cx);
            if let Some(mut thread) = self.thread_mut(id) {
                thread.switch(agent.clone(), model.clone(), from_label, to_label);
            }
            self.follow_to_bottom();
        }
        if let Some(effort) = &effort
            && let Some(mut thread) = self.active.and_then(|id| self.thread_mut(id))
        {
            thread.effort = effort.clone();
        }
        if private_chat {
            let bot_update = self.active_thread().and_then(|thread| {
                let bot = self.s().store.bot(thread.bot.as_deref()?)?.clone();
                Some((
                    bot.id,
                    crate::desktop_core::BotProfile {
                        name: bot.name,
                        avatar: bot.avatar,
                        description: bot.description,
                        instructions: None,
                        agent: Some(agent.clone()),
                        model: model.clone(),
                        effort: thread.effort.clone(),
                        access: None,
                    },
                ))
            });
            if let Some((bot_id, profile)) = bot_update {
                self.hub.update(cx, |hub, cx| {
                    let _ = hub.edit_bot_profile(&bot_id, profile, cx);
                });
            }
        } else {
            self.agent = Some(agent.clone());
            self.model = model.clone();
            self.sm().store.agent = Some(agent.clone());
            self.sm().store.model = model;
            if let Some(effort) = effort {
                self.effort = effort.clone();
                self.sm().store.effort = effort;
            }
        }
        self.picker.update(cx, |picker, cx| picker.ensure_models(&agent, cx));
        self.s().store.save();
        cx.notify();
    }

    pub(crate) fn picker(&self) -> Entity<ModelPicker> {
        self.picker.clone()
    }

    pub(crate) fn open_overview_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let (agent, model, effort) = self.composer_selection(self.active_thread().as_deref());
        let Some(agent) = agent else {
            return false;
        };
        self.overview_picker_open = true;
        self.picker.update(cx, |picker, cx| picker.open(agent, model, effort, window, cx));
        cx.notify();
        true
    }

    pub(crate) fn close_overview_picker(&mut self) {
        self.overview_picker_open = false;
    }

    /// Open the model picker for the active conversation (in the top-right
    /// overview popover for bot chats, or in the composer for normal chats).
    pub(crate) fn request_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_thread().as_deref().is_some_and(Thread::is_bot_chat) {
            cx.emit(AgentPanelEvent::OpenOverviewModelPicker);
        } else if self.composer_selection(self.active_thread().as_deref()).0.is_some() {
            self.set_picker_open(true, window, cx);
        } else {
            cx.emit(AgentPanelEvent::OpenAgentSettings);
        }
    }

    pub(crate) fn active_bot(&self) -> Option<crate::bots::Bot> {
        let thread = self.active_thread().filter(|t| t.is_bot_chat())?;
        let id = thread.bot.as_deref()?;
        self.s().store.bot(id).cloned()
    }

    pub(crate) fn active_chat_has_bots(&self) -> bool {
        self.active_thread().is_some_and(|thread| thread.is_bot_chat() || thread.is_group_chat())
    }

    pub(crate) fn active_group_overview(&self) -> Option<GroupOverview> {
        let state = self.s();
        let thread = state.thread(self.active?).filter(|thread| thread.is_group_chat())?;
        let chat = thread.group.as_ref()?;
        let profile = state.store.group_of(thread);
        let member_names = chat.bots.iter()
            .filter_map(|id| state.store.bot(id).map(|bot| bot.name.clone()))
            .take(2)
            .collect();
        let mut member_access = chat.bots.iter().map(|id| {
            chat.members.get(id)
                .and_then(|id| state.thread(*id))
                .map(|member| member.access.as_str())
                .or_else(|| state.store.bot(id).map(|bot| bot.access.as_str()))
        });
        let shared_access = member_access.next().flatten()
            .filter(|&access| member_access.all(|other| other == Some(access)))
            .map(str::to_owned);
        Some(GroupOverview {
            thread: thread.id,
            title: profile.map_or(&thread.title, |group| &group.name).clone(),
            member_names,
            member_count: chat.bots.len(),
            shared_access,
            folder: chat.folder.clone(),
            editable: profile.is_some(),
        })
    }

    /// A plain chat on another device needs its thread id to find its working directory there.
    pub(crate) fn active_remote_chat_thread_id(&self) -> Option<u64> {
        let thread = self.active_thread()?;
        (thread.machine.is_some() && thread.project.is_none() && !thread.is_bot_space()).then_some(thread.id)
    }

    pub(crate) fn active_bot_workspace(&self) -> Option<crate::threads::Workspace> {
        let bot = self.active_bot()?;
        let s = self.s();
        s.store.bot_workspace(&bot).cloned().or_else(|| s.store.active_workspace().cloned())
    }

    pub(crate) fn active_bot_model_state(&self, cx: &App) -> BotModelState {
        let thread = self.active_thread();
        let running = thread
            .as_ref()
            .is_some_and(|t| !self.hub.read(cx).group_busy(t.id).is_empty() || self.s().running.contains(&t.id));
        let (agent, model, effort) = self.composer_selection(thread.as_deref());
        let needs_choice = thread.as_deref().is_some_and(|t| needs_private_agent_choice(t, agent.as_deref()));
        match (&self.agents, agent) {
            (None, _) => BotModelState::Detecting,
            (Some(Err(_)), _) => BotModelState::Failed,
            (Some(Ok(agents)), None) if agents.iter().any(|a| a.available) => BotModelState::EnableAgents,
            (Some(Ok(_)), None) if self.agents_machine.is_none() => BotModelState::InstallLocal,
            (Some(Ok(_)), None) => BotModelState::NoneInstalled,
            (Some(Ok(_)), Some(agent)) => {
                let unknown_default = model.is_none()
                    && !self.picker.read(cx).models(&agent).is_some_and(|models| models.iter().any(|m| m.default));
                let icon_agent = thread
                    .as_deref()
                    .filter(|_| needs_choice)
                    .map_or(agent.as_str(), |t| t.agent.as_str())
                    .to_string();
                let label = if let Some(t) = thread.as_deref().filter(|_| needs_choice) {
                    format!("{} · {}", self.model_label(&t.agent, t.model.as_deref(), cx), crate::i18n::t("Not installed"))
                } else if unknown_default {
                    self.agent_display_name(&agent)
                } else {
                    crate::bot_dialog::format_agent_model(
                        &self.agent_display_name(&agent),
                        &self.model_label(&agent, model.as_deref(), cx),
                    )
                };
                let effort_label = (!needs_choice
                    && !unknown_default
                    && !self.model_efforts(&agent, model.as_deref(), cx).is_empty())
                    .then(|| crate::model_picker::effort_label(effort.as_deref()));
                BotModelState::Ready {
                    agent: icon_agent,
                    label,
                    effort: effort_label,
                    running,
                }
            }
        }
    }

    pub(super) fn composer_selection(&self, thread: Option<&Thread>) -> (Option<String>, Option<String>, Option<String>) {
        match thread {
            Some(t) if t.is_bot_chat() => {
                let detected = self.agents.as_ref().and_then(|r| r.as_deref().ok());
                let state = self.s();
                let enabled = state.store.enabled_agents_for(t.machine.as_deref());
                private_chat_selection(t, detected, enabled, state.store.agent.as_deref())
            }
            Some(t) => (Some(t.agent.clone()), t.model.clone(), t.effort.clone()),
            None => (self.agent.clone(), self.model.clone(), self.effort.clone()),
        }
    }

    pub(super) fn set_picker_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.picker_open = open;
        if open {
            let (agent, model, effort) = self.composer_selection(self.active_thread().as_deref());
            if let Some(agent) = agent {
                self.picker.update(cx, |picker, cx| picker.open(agent, model, effort, window, cx));
            } else {
                self.picker_open = false;
            }
        } else {
            self.focus_composer(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn active_bot_access(&self) -> Option<String> {
        let thread = self.active_thread()?;
        thread.is_bot_chat().then(|| thread.access.clone())
    }

    pub(crate) fn set_access(&mut self, access: &str, cx: &mut Context<Self>) {
        let private_chat = self.active_thread().is_some_and(|thread| thread.is_bot_chat());
        if !private_chat {
            self.access = access.to_string();
            self.sm().store.access = access.to_string();
        }
        // The open thread changes too; agl keeps the conversation.
        if let Some(id) = self.active
            && let Some(mut thread) = self.thread_mut(id) {
                thread.access = access.to_string();
            }
        if private_chat {
            let bot_update = self.active_thread().and_then(|thread| {
                let bot = self.s().store.bot(thread.bot.as_deref()?)?.clone();
                Some((
                    bot.id,
                    crate::desktop_core::BotProfile {
                        name: bot.name,
                        avatar: bot.avatar,
                        description: bot.description,
                        instructions: None,
                        agent: None,
                        model: None,
                        effort: None,
                        access: Some(access.to_string()),
                    },
                ))
            });
            if let Some((bot_id, profile)) = bot_update {
                self.hub.update(cx, |hub, cx| {
                    let _ = hub.edit_bot_profile(&bot_id, profile, cx);
                });
            }
        }
        self.s().store.save();
        cx.notify();
    }

    /// Copy, time and token usage under a finished turn.
    pub(super) fn render_turn_actions(&self, thread_id: u64, items: &[ChatItem], turn: &Turn, end: usize, cx: &mut Context<Self>) -> AnyElement {
        let ChatItem::TurnEnd { at, usage, .. } = items[end] else { return div().into_any_element() };
        let answer = turn.copyable_answer(items);
        if answer.is_none() && usage.is_none() {
            return div().into_any_element();
        }
        let (ix, text) = answer.unzip();
        self.render_reply_footer((thread_id, ix.unwrap_or(end)), text, at, Some((items, end)), cx)
    }

    pub(super) fn render_reply_footer(
        &self,
        key: (u64, usize),
        answer: Option<String>,
        at: Option<u64>,
        source: Option<(&[ChatItem], usize)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let usage = source.and_then(|(items, end)| match items.get(end) {
            Some(ChatItem::TurnEnd { usage: Some(usage), .. }) => Some((end, *usage, crate::threads::cache_miss(items, end))),
            _ => None,
        });
        let answer = answer.filter(|text| !text.trim().is_empty());
        let has_actions = usage.is_some() || answer.is_some();
        div()
            .mt(layout::SPACE_1)
            .flex()
            .items_center()
            .gap(layout::SPACE_2)
            .text_size(TEXT)
            .text_color(theme.muted_foreground)
            .when(has_actions, |row| {
                row.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(layout::SPACE_1)
                        .when_some(usage, |this, (end, usage, miss)| {
                            this.child(render_turn_usage(end, usage, miss, cx))
                        })
                        .when_some(answer, |this, text| {
                            let copied = self.copied == Some(key);
                            this.child(
                                Button::new(("copy-answer", key.1))
                                    .ghost()
                                    .size(layout::CONTROL)
                                    .w(layout::CONTROL)
                                    .h(layout::CONTROL)
                                    .p_0()
                                    .text_color(theme.muted_foreground)
                                    .app_icon(if copied { IconName::Check } else { IconName::Copy })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                                        this.copied = Some(key);
                                        cx.notify();
                                    }))
                                    .app_tooltip(t("Copy")),
                            )
                        }),
                )
            })
            .when_some(at, |this, at| this.child(clock_time(at)))
            .into_any_element()
    }

    pub(super) fn toggle_group(&mut self, key: (u64, usize), open: bool, cx: &mut Context<Self>) {
        self.groups.insert(key, !open);
        cx.notify();
    }

    /// Items laid out with tool runs grouped. While `live`, the active tool
    /// run opens in tail mode so ongoing work stays visible without flooding
    /// the view, and folds automatically once the next message or thought starts.
    pub(super) fn render_blocks(
        &self,
        thread_id: u64,
        items: &[ChatItem],
        ixs: &[usize],
        at_top: bool,
        live: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let blocks = group_items(items, ixs);
        let block_count = blocks.len();
        let live_tail_ix = live
            .then(|| ixs.iter().rev().copied().find(|&ix| !is_hidden(&items[ix])))
            .flatten();
        let is_step_block = |block: &Block| match block {
            Block::Group(_) => true,
            Block::Gallery(_) => false,
            Block::Single(ix) => is_step(&items[*ix]),
        };
        let mut previous_step: Option<bool> = None;
        let mut out = Vec::new();
        for (block_ix, block) in blocks.into_iter().enumerate() {
            let step = is_step_block(&block);
            let gap = match previous_step {
                None if at_top => px(0.),
                None => layout::SPACE_3,
                Some(prev) if prev && step => px(2.),
                Some(_) => layout::SPACE_4,
            };
            previous_step = Some(step);
            let element = match block {
                Block::Single(ix) => self.render_item(thread_id, ix, &items[ix], live_tail_ix == Some(ix), cx),
                Block::Gallery(ixs) => self.render_gallery(thread_id, items, &ixs, cx),
                Block::Group(ixs) => {
                    let key = (thread_id, ixs[0]);
                    let has_running = ixs.iter().any(|&ix| {
                        matches!(&items[ix], ChatItem::Tool { status: ToolStatus::Running, .. })
                    });
                    let active_live = live && (block_ix + 1 == block_count || has_running);
                    let user_choice = self.groups.get(&key).copied();
                    let open = user_choice.unwrap_or(active_live);
                    let auto_tail = open && user_choice.is_none() && active_live;
                    self.render_group(thread_id, items, ixs, open, auto_tail, cx)
                }
            };
            out.push(div().mt(gap).child(element).into_any_element());
        }
        out
    }

    /// Images generated in a row: one heading, the pictures side by side,
    /// wrapping when the panel is narrow. A click opens one full size.
    pub(super) fn render_gallery(&self, thread_id: u64, items: &[ChatItem], ixs: &[usize], cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let (machine, _) = self.thread_location(thread_id);
        let images: Vec<PathBuf> = ixs.iter().flat_map(|&ix| generated_images(&items[ix])).collect();
        let resolved = self.resolve_attachment_items(&images, machine.as_deref(), cx);
        let label = match images.len() {
            1 => t("Generated image").to_string(),
            n => tf("Generated {n} images", &[("n", n.to_string())]),
        };
        div()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .h(layout::CONTROL)
                    .flex()
                    .items_center()
                    .gap(layout::SPACE_2)
                    .text_size(TEXT)
                    .text_color(theme.muted_foreground)
                    .child(Icon::new(IconName::Image).size(ICON))
                    .child(label),
            )
            .child(render_attachment_items(
                "gallery-image",
                ixs[0],
                &resolved,
                false,
                (380., 300.),
                machine,
                cx.entity().downgrade(),
                &theme,
            ))
            .into_any_element()
    }

    /// A run of tool calls folded into one line, Codex-style.
    pub(super) fn render_group(
        &self,
        thread_id: u64,
        items: &[ChatItem],
        ixs: Vec<usize>,
        open: bool,
        auto_tail: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const LIVE_GROUP_TAIL: usize = 6;
        let theme = cx.theme().clone();
        let (summary, failed, icon) = summarize_group(items, &ixs);
        let running = ixs.iter().any(|&ix| {
            matches!(&items[ix], ChatItem::Tool { status: ToolStatus::Running, .. })
        });
        let key = (thread_id, ixs[0]);
        let visible: Vec<usize> = ixs
            .iter()
            .copied()
            .filter(|&ix| !is_hidden(&items[ix]))
            .collect();
        let (hidden_earlier, shown_ixs): (usize, Vec<usize>) =
            if open && auto_tail && visible.len() > LIVE_GROUP_TAIL {
                let tail_start = visible.len() - LIVE_GROUP_TAIL;
                let shown: Vec<usize> = visible
                    .iter()
                    .enumerate()
                    .filter(|&(pos, &ix)| {
                        pos >= tail_start
                            || matches!(&items[ix], ChatItem::Tool { status: ToolStatus::Running, .. })
                    })
                    .map(|(_, &ix)| ix)
                    .collect();
                (visible.len().saturating_sub(shown.len()), shown)
            } else if open {
                (0, visible)
            } else {
                (0, Vec::new())
            };
        let mut children: Vec<AnyElement> = Vec::with_capacity(shown_ixs.len() + usize::from(hidden_earlier > 0));
        if hidden_earlier > 0 {
            let label = if hidden_earlier == 1 {
                t("Show 1 earlier step").to_string()
            } else {
                tf("Show {n} earlier steps", &[("n", hidden_earlier.to_string())])
            };
            children.push(
                div()
                    .id(("tool-group-earlier", ixs[0]))
                    .h(layout::CONTROL)
                    .flex()
                    .items_center()
                    .gap(layout::SPACE_2)
                    .text_size(TEXT)
                    .text_color(theme.muted_foreground.opacity(0.75))
                    .cursor_pointer()
                    .hover(|this| this.text_color(theme.foreground))
                    .child(Icon::new(IconName::ChevronRight).size(ICON).flex_none())
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.groups.insert(key, true);
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        children.extend(
            shown_ixs
                .into_iter()
                .map(|ix| self.render_item(thread_id, ix, &items[ix], false, cx)),
        );
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .id(("tool-group", ixs[0]))
                    .h(layout::CONTROL)
                    .flex()
                    .items_center()
                    .gap(layout::SPACE_2)
                    .text_size(TEXT)
                    .text_color(theme.foreground)
                    .cursor_pointer()
                    .child(Icon::new(icon).size(ICON).flex_none().text_color(theme.muted_foreground))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(summary),
                    )
                    .when(failed > 0, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .text_color(theme.danger)
                                .child(tf("· {n} failed", &[("n", failed.to_string())])),
                        )
                    })
                    .when(running, |this| this.child(Spinner::new().with_size(crate::style::size::icon_pixels(cx))))
                    .child(
                        Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                            .size(ICON)
                            .flex_none()
                            .text_color(theme.muted_foreground.opacity(0.6)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(key, open, cx))),
            )
            .when(open, |this| {
                this.child(div().flex().flex_col().gap(px(2.)).children(children))
            })
            .into_any_element()
    }

    pub(super) fn toggle_expanded(&mut self, key: (u64, usize), cx: &mut Context<Self>) {
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
        cx.notify();
    }

}
