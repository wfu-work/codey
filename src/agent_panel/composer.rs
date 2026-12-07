//! Message composer, project/workspace/branch pickers, attachments, and prompt queues.

use super::*;

impl AgentPanel {
    /// Shown only while the device the agent runs on is offline: the
    /// workspace already says which device it is (another device is another
    /// workspace), so the bar names it just to say why nothing runs.
    pub(super) fn render_offline_device(&self, thread: Option<&Thread>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (machine, fallback) = match thread {
            Some(thread) => (thread.machine.as_deref()?, thread.machine_name.as_deref()),
            None => (self.machine.as_deref()?, None),
        };
        if self.machine_online(machine) {
            return None;
        }
        let label = tf("{name} · offline", &[("name", self.machine_name(machine, fallback))]);
        Some(self.context_label("machine", IconName::Monitor, label, None, cx))
    }

    /// The bot picked on the new-conversation screen, while it still belongs to
    /// the shown workspace.
    pub(super) fn active_picked_bot(&self) -> Option<crate::bots::Bot> {
        if self.active.is_some() || !self.workspace_has_bots() {
            return None;
        }
        let id = self.picked_bot.as_deref()?;
        self.workspace_bots().into_iter().find(|b| b.id == id)
    }

    /// The project or bot a new conversation targets, on the workspace's device.
    pub(super) fn render_project_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let picked_bot = self.active_picked_bot();
        let current = self.picked_project(None);
        let trigger = if let Some(bot) = &picked_bot {
            Button::new("project-picker")
                .ghost()
                .small()
                .h(layout::CONTROL)
                .child(crate::bots::avatar(&bot.avatar, &bot.id, px(16.), cx))
                .child(div().text_size(TEXT).child(bot.name.clone()))
                .text_size(TEXT)
                .text_color(cx.theme().muted_foreground)
                .dropdown_caret(true)
        } else {
            let label = current.as_ref().map(|p| project_label(p)).unwrap_or_else(|| t("Chats only").into());
            let icon = if current.is_some() { IconName::Folder } else { IconName::MessageCircle };
            Self::context_button("project-picker", icon, label, cx)
        };
        let picker = self.project_picker.clone();
        Popover::new("project-picker")
            .anchor(Anchor::BottomLeft)
            .open(self.project_picker_open)
            .on_open_change(cx.listener(|this, open: &bool, window, cx| {
                this.project_picker_open = *open;
                if *open {
                    let projects = this.device_projects();
                    let bots_enabled = this.workspace_has_bots();
                    let bots = this.picker_bots();
                    let selected = if let Some(bot) = this.active_picked_bot() {
                        ProjectPickerSelection::Bot(bot.id)
                    } else if let Some(dir) = this.picked_project(None) {
                        ProjectPickerSelection::Project(dir)
                    } else {
                        ProjectPickerSelection::NoProject
                    };
                    this.project_picker
                        .update(cx, |picker, cx| picker.open(projects, bots, bots_enabled, selected, window, cx));
                }
                cx.notify();
            }))
            .p_0()
            .trigger(trigger)
            .content(move |_, _, _| picker.clone())
            .into_any_element()
    }

    pub(crate) fn conversation_project(&self) -> Option<PathBuf> {
        self.picked_project(self.active_thread().as_deref())
    }

    pub(crate) fn draft_project(&self) -> Option<PathBuf> {
        self.picked_project(None)
    }

    /// The project of `thread`, or the one the next new thread works in:
    /// this window's here, the folder last picked on another device.
    pub(super) fn picked_project(&self, thread: Option<&Thread>) -> Option<PathBuf> {
        match (thread, &self.machine) {
            (Some(thread), _) => thread.project.clone(),
            (None, None) => self.project.clone(),
            (None, Some(machine)) => self.s().store.remote_dirs.get(machine).cloned(),
        }
    }

    pub(super) fn on_project_picker(
        &mut self,
        _: &Entity<ProjectPicker>,
        event: &ProjectPickerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.project_picker_open = false;
        match event {
            ProjectPickerEvent::New => {
                self.picked_bot = None;
                self.open_project_dialog(None, window, cx);
            }
            ProjectPickerEvent::NewBot => {
                self.picked_bot = None;
                self.open_bot_dialog(None, window, cx);
            }
            ProjectPickerEvent::PickBot(bot_id) => {
                self.picked_bot = Some(bot_id.clone());
                self.focus_composer(window, cx);
            }
            ProjectPickerEvent::Pick(project) => {
                self.picked_bot = None;
                match self.machine.clone() {
                    None => {
                        // Picked for the conversation being written: it stays
                        // that one, in the other project.
                        if *project != self.project {
                            // Switched here first, to a new conversation's tab;
                            // the window then follows, and finds it done.
                            self.project = project.clone();
                            self.tab_set_mut().open_new();
                            self.active = None;
                            self.s().store.save();
                            self.sync_machine(cx);
                            cx.emit(AgentPanelEvent::SwitchProject(project.clone()));
                        }
                    }
                    // A folder on that device: the next thread works in it there.
                    Some(machine) => {
                        match project.clone() {
                            Some(dir) => self.sm().store.remote_dirs.insert(machine, dir),
                            None => self.sm().store.remote_dirs.remove(&machine),
                        };
                        self.s().store.save();
                    }
                }
                self.focus_composer(window, cx);
            }
        }
        cx.notify();
    }

    /// Where the agent edits: the project folder itself, or a git worktree
    /// of it on a branch of the thread's own.
    pub(super) fn render_workspace_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        // Only a git repository can have worktrees.
        let git = self.project_git.is_some();
        let reuse = self.reuse_worktree.clone().filter(|_| git);
        let worktree = self.use_worktree && git && reuse.is_none();
        let existing = if git { self.project_worktrees() } else { Vec::new() };
        let label: SharedString = match &reuse {
            Some(w) => worktree_label(w).into(),
            None => t(if worktree { "New worktree" } else { "Current folder" }).into(),
        };
        let entity = cx.entity().downgrade();
        Self::context_button("workspace-picker", IconName::FolderGit2, label, cx)
            .dropdown_menu(move |menu, _, _| {
                let local = entity.clone();
                let new = entity.clone();
                let mut menu = menu
                    .item(crate::style::menu_item(t("Current folder")).checked(!worktree && reuse.is_none()).on_click(move |_, _, cx| {
                        local.update(cx, |this, cx| this.set_use_worktree(false, cx)).ok();
                    }))
                    .item(
                        crate::style::menu_item(t(if git { "New worktree" } else { "New worktree (needs git)" }))
                            .checked(worktree)
                            .disabled(!git)
                            .on_click(move |_, _, cx| {
                                new.update(cx, |this, cx| this.set_use_worktree(true, cx)).ok();
                            }),
                    );
                // Or go on in one the project's threads already work in.
                if !existing.is_empty() {
                    menu = menu.separator();
                }
                for w in &existing {
                    let panel = entity.clone();
                    let pick = w.clone();
                    menu = menu.item(
                        crate::style::menu_item(worktree_label(w))
                            .checked(reuse.as_ref().is_some_and(|r| r.same(w)))
                            .on_click(move |_, _, cx| {
                                panel.update(cx, |this, cx| this.set_reuse_worktree(Some(pick.clone()), cx)).ok();
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    /// The worktrees of the repository of the project a new thread goes in,
    /// on the same device, that threads work in (of any project in the
    /// repository): the latest first, each once.
    pub(super) fn project_worktrees(&self) -> Vec<Worktree> {
        let Some((machine, _)) = self.project_target(None) else { return Vec::new() };
        let Some(repo) = self.project_git.as_ref().map(|g| g.repo.clone()) else { return Vec::new() };
        let s = self.s();
        let mut threads: Vec<&Thread> = s
            .store
            .threads
            .iter()
            .filter(|t| t.machine == machine && t.worktree.as_ref().is_some_and(|w| w.repo == repo))
            .collect();
        threads.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
        let mut found: Vec<Worktree> = Vec::new();
        for worktree in threads.into_iter().filter_map(|t| t.worktree.clone()) {
            if !found.iter().any(|w| w.same(&worktree)) {
                found.push(worktree);
            }
        }
        found
    }

    pub(crate) fn thread_branch(&self, thread: &Thread) -> Option<String> {
        thread.worktree.as_ref().map(|worktree| worktree.branch.clone())
            .or_else(|| thread.start_branch.clone())
            .or_else(|| {
                let target = self.project_target(Some(thread))?;
                if self.git_project.as_ref() != Some(&target) {
                    return None;
                }
                if let Some(branch) = &self.ssh_branch {
                    return Some(Self::ssh_branch_label(branch));
                }
                let git = self.project_git.as_ref()?;
                Some(git.branch.clone().unwrap_or_else(|| t("Detached HEAD").into()))
            })
    }

    pub(super) fn ssh_branch_label(branch: &str) -> String {
        if branch == "HEAD" { t("Detached HEAD").into() } else { branch.into() }
    }

    pub(super) fn render_branch_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // A worktree gone on in keeps its branch.
        if let Some(worktree) = self.reuse_worktree.as_ref().filter(|_| self.project_git.is_some()) {
            return Some(self.context_label("branch", IconName::GitBranch, worktree.branch.clone(), Some(t("The worktree's branch").into()), cx));
        }
        if let Some(branch) = &self.ssh_branch {
            return Some(self.context_label("branch", IconName::GitBranch, Self::ssh_branch_label(branch), Some(t("Current branch").into()), cx));
        }
        let git = self.project_git.as_ref()?;
        let picked = self.start_branch.clone();
        let current = git.branch.clone();
        let label = picked.clone().or_else(|| current.clone()).unwrap_or_else(|| t("Detached HEAD").into());
        let branches = git.branches.clone();
        if branches.is_empty() {
            return Some(self.context_label("branch", IconName::GitBranch, label, None, cx));
        }
        let entity = cx.entity().downgrade();
        Some(Self::context_button("branch-picker", IconName::GitBranch, label, cx)
            .dropdown_menu(move |mut menu, _, _| {
                let panel = entity.clone();
                menu = menu.item(crate::style::menu_item(t("Current branch"))
                    .checked(picked.is_none())
                    .on_click(move |_, _, cx| {
                        panel.update(cx, |this, cx| {
                            this.start_branch = None;
                            cx.notify();
                        }).ok();
                    }));
                for branch in &branches {
                    let panel = entity.clone();
                    let branch = branch.clone();
                    menu = menu.item(crate::style::menu_item(branch.clone())
                        .checked(picked.as_ref() == Some(&branch))
                        .on_click(move |_, _, cx| {
                            panel.update(cx, |this, cx| {
                                this.start_branch = Some(branch.clone());
                                cx.notify();
                            }).ok();
                        }));
                }
                menu
            })
            .into_any_element())
    }

    pub(super) fn set_use_worktree(&mut self, on: bool, cx: &mut Context<Self>) {
        self.use_worktree = on;
        self.reuse_worktree = None;
        cx.notify();
    }

    pub(super) fn set_reuse_worktree(&mut self, worktree: Option<Worktree>, cx: &mut Context<Self>) {
        self.reuse_worktree = worktree;
        cx.notify();
    }

    /// A bot chat's working folder or the active thread's worktree, shown
    /// in place of the project.
    pub fn work_dir(&self) -> Option<PathBuf> {
        let thread = self.active_thread().filter(|t| t.machine.is_none())?;
        if thread.is_bot_chat() || thread.is_group_chat() {
            let dir = thread.chat_workspace()?;
            let _ = std::fs::create_dir_all(&dir);
            return dir.exists().then_some(dir);
        }
        let dir = thread.worktree.as_ref()?.dir_for(thread.project.as_deref()?);
        dir.exists().then_some(dir)
    }

    /// The other device the conversation shown runs on (the open thread's,
    /// or a new thread's) and its folder there; `None` on this device. The
    /// workspace points its surfaces there.
    pub fn remote_location(&self) -> Option<(String, Option<PathBuf>)> {
        match self.active_thread() {
            Some(thread) => {
                let machine = thread.machine.clone()?;
                let folder = match &thread.worktree {
                    Some(worktree) => worktree
                        .checkout_dir
                        .clone()
                        .or_else(|| thread.project.as_deref().map(|project| worktree.dir_for(project)))
                        .or_else(|| (!worktree.path.as_os_str().is_empty()).then(|| worktree.path.clone()))
                        .or_else(|| thread.project.clone()),
                    None => thread
                        .project
                        .clone()
                        .or_else(|| thread.group.as_ref().and_then(|g| g.folder.clone()))
                        .or_else(|| {
                            thread
                                .bot
                                .as_deref()
                                .and_then(|id| self.s().store.bot(id).and_then(|b| b.folder.clone()))
                        }),
                };
                Some((machine, folder))
            }
            None => {
                let machine = self.machine.clone()?;
                let dir = self.s().store.remote_dirs.get(&machine).cloned();
                Some((machine, dir))
            }
        }
    }

    pub(super) fn render_composer(&mut self, thread: Option<&Thread>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        // A group chat runs no agent of its own: its bots work, each in its
        // own thread, and anything written goes to all of them.
        let group = thread.filter(|t| t.group.is_some());
        let picked_bot = thread.is_none().then(|| self.active_picked_bot()).flatten();
        let is_bot_composer = thread.is_some_and(|t| t.is_bot_chat() || t.is_group_chat());
        let show_agent_controls = !is_bot_composer && picked_bot.is_none();
        let show_model_picker = show_agent_controls;
        self.sync_composer_for_mode(thread, is_bot_composer, window, cx);
        let group_busy = group.is_some_and(|t| !self.hub.read(cx).group_busy(t.id).is_empty());
        let running = group_busy || thread.is_some_and(|t| self.s().running.contains(&t.id));
        let composer = self.composer.read(cx).value();
        let is_artifacts = self.is_artifacts_command(&composer);
        let has_text = !composer.trim().is_empty() || !self.attachments.is_empty();
        let (agent, model, effort) = self.composer_selection(thread);
        let needs_choice = thread.is_some_and(|t| needs_private_agent_choice(t, agent.as_deref()));
        let can_send = is_artifacts
            || has_text
                && !needs_choice
                && (agent.is_some() || picked_bot.is_some() || thread.is_some_and(Thread::is_group_chat));
        let will_queue = !is_artifacts && group.is_none()
            && thread.is_some_and(|t| self.is_busy(t.id) || self.s().pending_prompts.contains_key(&t.id));
        let entity = cx.entity().downgrade();

        // Agent and model, for the open thread or the next new one.
        let agent_picker = match (&self.agents, agent) {
            _ if !show_model_picker => div().into_any_element(),
            (None, _) => div()
                .px_2()
                .text_size(TEXT)
                .text_color(theme.muted_foreground)
                .child(t("Detecting agents…"))
                .into_any_element(),
            // Short where the agent goes; the reason, and a retry, on click.
            (Some(Err(err)), _) => {
                let error: SharedString = display_error(err).into();
                let retry = entity.clone();
                Popover::new("agents-error")
                    .anchor(Anchor::BottomLeft)
                    .trigger(
                        Button::new("agents-error-button")
                            .ghost()
                            .small()
                            .h(layout::CONTROL)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(layout::SPACE_2)
                                    .text_size(TEXT)
                                    .text_color(theme.danger)
                                    .child(Icon::new(IconName::CircleAlert).size(ICON))
                                    .child(t("Agents unavailable")),
                            ),
                    )
                    .content(move |_, _, cx| {
                        let retry = retry.clone();
                        div()
                            .w(px(360.))
                            .p(layout::SPACE_3)
                            .flex()
                            .flex_col()
                            .gap(layout::SPACE_2)
                            .child(
                                div()
                                    .text_size(TEXT)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(t("Agents unavailable")),
                            )
                            .child(
                                div()
                                    .text_size(TEXT)
                                    .text_color(cx.theme().muted_foreground)
                                    .child(error.clone()),
                            )
                            .child(
                                div().flex().justify_end().child(
                                    Button::new("agents-retry")
                                        .small()
                                        .app_label(t("Try again"))
                                        .on_click(move |_, _, cx| {
                                            retry.update(cx, |panel, cx| panel.retry_agents(cx)).ok();
                                        }),
                                ),
                            )
                    })
                    .into_any_element()
            }
            // Installed but every one turned off: Settings → Agents turns
            // them on (the choice holds for every device).
            (Some(Ok(agents)), None) if agents.iter().any(|a| a.available) => Button::new("enable-agents")
                .ghost()
                .small()
                .text_color(theme.muted_foreground)
                .app_icon(IconName::Bot)
                .app_label(t("Enable an agent first"))
                .on_click(cx.listener(|_, _, _, cx| cx.emit(AgentPanelEvent::OpenAgentSettings)))
                .into_any_element(),
            // Settings → Agents installs this device's agents.
            (Some(Ok(_)), None) if self.agents_machine.is_none() => Button::new("install-agents")
                .ghost()
                .small()
                .text_color(theme.muted_foreground)
                .app_icon(IconName::Bot)
                .app_label(t("Install a local agent first"))
                .on_click(cx.listener(|_, _, _, cx| cx.emit(AgentPanelEvent::OpenAgentSettings)))
                .into_any_element(),
            (Some(Ok(_)), None) => div()
                .px_2()
                .text_size(TEXT)
                .text_color(theme.muted_foreground)
                .child(t("No agent installed"))
                .into_any_element(),
            (Some(Ok(_)), Some(agent)) => {
                // A new bot runs the provider's default. Only name that model
                // when the provider actually identified it as the default.
                let unknown_default = model.is_none() && thread.is_some_and(Thread::is_bot_chat)
                    && !self.picker.read(cx).models(&agent).is_some_and(|models| models.iter().any(|m| m.default));
                let label = if let Some(t) = thread.filter(|_| needs_choice) {
                    format!("{} · {}", self.model_label(&t.agent, t.model.as_deref(), cx), crate::i18n::t("Not installed"))
                } else if unknown_default {
                    self.agent_display_name(&agent)
                } else {
                    self.model_label(&agent, model.as_deref(), cx)
                };
                let icon = thread.filter(|_| needs_choice).map_or(agent.as_str(), |t| t.agent.as_str());
                // The effort rides along, where the model offers a choice.
                let effort_label = (!needs_choice && !unknown_default && !self.model_efforts(&agent, model.as_deref(), cx).is_empty())
                    .then(|| crate::model_picker::effort_label(effort.as_deref()));
                let picker = self.picker.clone();
                Popover::new("model-picker")
                    .anchor(Anchor::BottomLeft)
                    .open(self.picker_open && !running)
                    .on_open_change(cx.listener(|this, open: &bool, window, cx| {
                        this.set_picker_open(*open, window, cx)
                    }))
                    .p_0()
                    .border(px(0.5))
                    .border_color(theme.border.opacity(0.55))
                    .trigger(
                        Button::new("agent-picker")
                            .ghost()
                            .small().h(layout::CONTROL)
                            .disabled(running)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(layout::SPACE_2)
                                    .text_size(TEXT)
                                    .child(agent_icon(icon, crate::style::size::icon_pixels(cx), cx))
                                    .child(label)
                                    .when_some(effort_label, |this, effort| {
                                        this.child(div().text_color(theme.muted_foreground).child(effort))
                                    })
                                    .child(
                                        Icon::new(IconName::ChevronDown)
                                            .size(ICON)
                                            .text_color(theme.muted_foreground),
                                    ),
                            ),
                    )
                    .content(move |_, _, _| picker.clone())
                    .into_any_element()
            }
        };

        // The context bar under the box: where a new conversation runs, and
        // how. A conversation's own is settled, and the project overview in
        // the title bar shows it, so it only says when its device is offline.
        let offline_device = self.render_offline_device(thread, cx);
        let choosing = thread.is_none();
        let project_picker = choosing.then(|| self.render_project_picker(cx));
        let has_project = choosing && picked_bot.is_none() && self.project_target(None).is_some();
        let workspace_picker = has_project.then(|| self.render_workspace_picker(cx));
        let branch = has_project.then(|| self.render_branch_picker(cx)).flatten();
        let bar_empty = offline_device.is_none() && project_picker.is_none();

        let access = thread.map_or(&self.access, |t| &t.access).clone();
        let access_picker = Button::new("access-picker")
            .ghost()
            .small().h(layout::CONTROL)
            .app_icon(match access.as_str() {
                    "edit" => IconName::FilePen,
                    "ask" => IconName::ShieldQuestionMark,
                    "read_only" => IconName::Lock,
                    _ => IconName::LockOpen,
            })
            .child(div().text_size(TEXT).child(access_name(&access)))
            .text_size(TEXT)
            .text_color(theme.muted_foreground)
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for (id, name) in ACCESS_LEVELS {
                    let entity = entity.clone();
                    menu = menu.item(crate::style::menu_item(t(name)).checked(access == id).on_click(
                        move |_, _, cx| {
                            entity.update(cx, |this, cx| this.set_access(id, cx)).ok();
                        },
                    ));
                }
                menu
            });

        let action_size = if is_bot_composer { px(32.) } else { layout::CONTROL };
        let action = div()
            .id("composer-action")
            .size(action_size)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .map(|this| {
                if can_send {
                    this.bg(theme.primary)
                        .cursor_pointer()
                        .hover(|this| this.bg(theme.primary_hover))
                        .child(
                            Icon::new(if will_queue { IconName::ListEnd } else { IconName::ArrowUp })
                                .size(ICON)
                                .text_color(theme.primary_foreground),
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
                } else if running {
                    this.bg(theme.foreground)
                        .cursor_pointer()
                        .child(div().size(px(10.)).rounded(px(2.)).bg(theme.background))
                        .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                } else {
                    this.bg(theme.secondary)
                        .child(Icon::new(IconName::ArrowUp).size(ICON).text_color(theme.muted_foreground))
                }
            });

        // Back at a large conversation after its cache expired: the next
        // message pays for all of it again, which a new thread avoids.
        let stale_notice = thread
            .filter(|t| !running && !self.stale_dismissed.contains(&t.id))
            .and_then(|t| Some((t.id, t.stale_large_context(now_secs())?)))
            .map(|(id, tokens)| {
                let button = |key: &'static str, label: &'static str, primary: bool| {
                    div()
                        .id(key)
                        .h(layout::CONTROL)
                        .px_3()
                        .flex()
                        .items_center()
                        .rounded(layout::RADIUS)
                        .text_size(TEXT)
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .map(|this| {
                            if primary {
                                this.bg(theme.primary)
                                    .text_color(theme.primary_foreground)
                                    .hover(|this| this.bg(theme.primary_hover))
                            } else {
                                this.bg(theme.secondary).hover(|this| this.bg(theme.secondary_hover))
                            }
                        })
                        .child(t(label))
                };
                div()
                    .mb(layout::SPACE_2)
                    .p(layout::SPACE_3)
                    .flex()
                    .flex_col()
                    .gap(layout::SPACE_2)
                    .rounded(layout::RADIUS)
                    .border_1()
                    .border_color(theme.warning.opacity(0.35))
                    .bg(theme.warning.opacity(0.06))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(layout::SPACE_2)
                            .text_size(TEXT)
                            .child(Icon::new(IconName::CircleAlert).size(ICON).text_color(theme.warning))
                            .child(div().flex_1().min_w_0().child(tf(
                                "Over an hour since the last reply, so the agent's cache has expired: your next message sends all {tokens} tokens of this conversation again, using much more of your quota. For a new task, a new thread is far cheaper.",
                                &[("tokens", format_tokens(tokens))],
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(layout::SPACE_2)
                            .child(
                                button("stale-new-thread", "Start a new thread", true)
                                    .on_click(cx.listener(|this, _, window, cx| this.new_thread(window, cx))),
                            )
                            .child(button("stale-continue", "Continue here", false).on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.stale_dismissed.insert(id);
                                    this.focus_composer(window, cx);
                                    cx.notify();
                                },
                            ))),
                    )
            });

        let attachments_view = (!self.attachments.is_empty()).then(|| self.render_composer_attachments(&theme, cx));
        let input_box = if is_bot_composer {
            let expanded = self.update_bot_composer_expanded(&composer, cx);
            self.render_bot_composer_box(expanded, attachments_view, action, will_queue && can_send, &theme, cx)
        } else {
            self.with_composer_file_drop(
                div()
                    .id("composer")
                    .w_full()
                    .min_w_0()
                    .rounded(layout::BUBBLE_RADIUS)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .shadow_sm()
                    .p(layout::SPACE_3)
                    .flex()
                    .flex_col()
                    .gap(layout::SPACE_2),
                cx,
            )
            .children(attachments_view)
                .child(
                    div()
                        .text_size(TEXT)
                        // The textarea pads its text on every side and offers no
                        // way to turn that off; step out by as much, so the text
                        // sits the box's own padding from its edges, like the
                        // attachments and buttons do. On the left it stays in
                        // line with the "+" glyph below, which its button and
                        // icon inset by about 4px; the top keeps the same gap
                        // to the box's edge as the left (the line's own leading
                        // already makes up most of it).
                        .ml(-gpui_kit::component::Size::default().input_px() + px(4.))
                        .mr(-gpui_kit::component::Size::default().input_px())
                        .mt(-gpui_kit::component::Size::default().input_py() + px(2.))
                        .child({
                            let panel = cx.entity().downgrade();
                            Textarea::new(&self.composer).text_size(TEXT)
                                .appearance(false)
                                .bordered(false)
                                .on_paste(move |item, _, cx| {
                                    panel.update(cx, |this, cx| this.paste(item, cx)).unwrap_or(false)
                                })
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(layout::SPACE_1)
                        // Icon buttons have room around their glyphs; pull them
                        // left by that, so the glyph lines up with the text.
                        // (Not down: the round send button on the right is drawn
                        // to its edge and already keeps the box's padding.)
                        .ml(px(-5.))
                        // One "+" in every composer; what it adds is in its menu.
                        // Files for an agent on another machine are copied there
                        // when the message is sent.
                        .child({
                            let panel = cx.entity().downgrade();
                            crate::style::chrome_button("composer-add")
                                .app_icon(IconName::Plus)
                                .text_color(theme.muted_foreground)
                                .dropdown_menu(move |menu, _, _| {
                                    let panel = panel.clone();
                                    menu.item(
                                        crate::style::menu_item_with_icon(t("Upload attachment"), IconName::Paperclip)
                                            .on_click(move |_, window, cx| {
                                                panel.update(cx, |this, cx| this.attach_images(window, cx)).ok();
                                            }),
                                    )
                                })
                        })
                        .when(show_agent_controls, |this| this.child(access_picker))
                        .child(div().flex_1())
                        .when(will_queue && can_send, |this| {
                            this.child(
                                div()
                                    .mr_2()
                                    .text_size(TEXT)
                                    .text_color(theme.muted_foreground)
                                    .child(t("Enter to queue")),
                            )
                        })
                        .when(show_model_picker, |this| {
                            this.child(agent_picker).child(div().w(layout::SPACE_1))
                        })
                        .child(action),
                )
                .into_any_element()
        };

        let divider = || div().w(px(1.)).h(px(14.)).mx_1().bg(theme.border);
        let context_bar = div()
            .px(layout::SPACE_2)
            .pt(layout::SPACE_2)
            .flex()
            .items_center()
            .flex_wrap()
            .gap(layout::SPACE_1)
            // The divider only parts the project from an offline device's notice.
            .when_some(offline_device, |this, notice| {
                this.child(notice).when(project_picker.is_some(), |this| this.child(divider()))
            })
            .children(project_picker)
            .when_some(workspace_picker, |this, picker| {
                this.child(
                    div()
                        .ml_auto()
                        .flex()
                        .items_center()
                        .gap(layout::SPACE_1)
                        .child(picker)
                        .when_some(branch, |this, branch| this.child(branch)),
                )
            });

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .when_some(thread.and_then(|t| self.render_background_tasks(t.id, cx)), |this, tasks| this.child(tasks))
            .when_some(thread.and_then(|t| self.render_pending_prompts(t.id, cx)), |this, queue| this.child(queue))
            .children(stale_notice)
            .child(self.with_mention_menu(thread, input_box, window, cx))
            .when(!bar_empty, |this| this.child(context_bar))
            .into_any_element()
    }

    /// Match the shared textarea's minimum row count and placeholder to whether
    /// it is serving a bot conversation (single-line pill) or a normal chat.
    pub(super) fn sync_composer_for_mode(
        &mut self,
        thread: Option<&Thread>,
        is_bot_composer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.composer_single_line != is_bot_composer {
            self.composer_single_line = is_bot_composer;
            if !is_bot_composer {
                self.bot_composer_expanded = false;
            }
            let min_rows = if is_bot_composer { 1 } else { 2 };
            self.composer.update(cx, |composer, cx| composer.set_auto_grow(min_rows, 12, cx));
        }
        let placeholder: SharedString = if is_bot_composer {
            let name = thread.and_then(|t| {
                t.bot
                    .as_deref()
                    .and_then(|id| self.s().store.bot(id).map(|b| b.name.clone()))
                    .or_else(|| {
                        let title = display_title(&t.title);
                        (!title.is_empty()).then_some(title)
                    })
            });
            match name {
                Some(name) => tf("Message {name}", &[("name", name)]).into(),
                None => t("Ask anything, or describe a change to make").into(),
            }
        } else {
            t("Ask anything, or describe a change to make").into()
        };
        if self.composer.read(cx).presentation().placeholder().as_ref() != placeholder.as_ref() {
            self.composer.update(cx, |composer, cx| composer.set_placeholder(placeholder, window, cx));
        }
    }

    /// Track whether the bot composer should show as a single-line pill or an
    /// expanded multi-line card.
    pub(super) fn update_bot_composer_expanded(&mut self, text: &str, cx: &App) -> bool {
        let state = self.composer.read(cx);
        let wrap_rows = state.display_map().wrap_row_count();
        let fits_single_line = if text.is_empty() {
            true
        } else if let (Some(bounds), Some(line_height)) =
            (state.range_to_bounds(&(0..text.len())), state.line_height())
        {
            // Expanded mode removes the two 32px side buttons (~72px wider);
            // add hysteresis margin so soft-wrapped text never oscillates.
            let single_width = (state.input_bounds().size.width - px(104.)).max(px(80.));
            bounds.size.height <= line_height * 1.5 && bounds.size.width < single_width
        } else {
            false
        };
        self.bot_composer_expanded = next_bot_composer_expanded(
            self.bot_composer_expanded,
            text,
            !self.attachments.is_empty(),
            wrap_rows,
            fits_single_line,
        );
        self.bot_composer_expanded
    }

    pub(super) fn render_composer_attachments(
        &self,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel = cx.entity().downgrade();
        div()
            .flex()
            .flex_wrap()
            .gap(layout::SPACE_2)
            .children(self.attachments.iter().enumerate().map(|(ix, path)| {
                let open_path = path.clone();
                let source_machine = self.remote_attachments.get(path).cloned();
                let click_machine = source_machine.clone();
                let click_panel = panel.clone();
                let remove = cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.remove_attachment(ix, cx)
                });
                let image_display = if is_image_path(path) {
                    match &source_machine {
                        Some(device) if !path.is_file() => self.resolve_remote_image_preview(device, path, cx),
                        _ => Some(path.clone()),
                    }
                } else {
                    None
                };
                // A non-image file (or remote image still loading): compact chip with ×.
                let Some(display_path) = image_display else {
                    return div()
                        .id(("attachment", ix))
                        .h(px(32.))
                        .max_w(px(240.))
                        .pl(layout::SPACE_2)
                        .pr(px(4.))
                        .flex()
                        .items_center()
                        .gap(px(2.))
                        .rounded(layout::RADIUS)
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.secondary)
                        .cursor_pointer()
                        .hover(|this| this.bg(theme.secondary_hover))
                        .child(file_label(path, theme))
                        .child(
                            div()
                                .id(("remove-attachment", ix))
                                .flex_none()
                                .size(px(20.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.))
                                .text_color(theme.muted_foreground)
                                .hover(|this| this.bg(theme.foreground.opacity(0.08)).text_color(theme.foreground))
                                .child(Icon::new(IconName::X).size(px(12.)))
                                .on_click(remove),
                        )
                        .on_click(move |_, _, cx| {
                            let _ = click_panel.update(cx, |_, cx| {
                                cx.emit(AgentPanelEvent::OpenFile {
                                    machine: click_machine.clone(),
                                    path: open_path.clone(),
                                });
                            });
                        })
                        .into_any_element();
                };
                div()
                    .id(("attachment", ix))
                    .group("attachment")
                    .relative()
                    .size(px(64.))
                    .rounded(layout::RADIUS)
                    .overflow_hidden()
                    .border_1()
                    .border_color(theme.border)
                    .cursor_pointer()
                    .child(img(display_path).size_full().object_fit(ObjectFit::Cover))
                    .on_click(move |_, _, cx| {
                        let _ = click_panel.update(cx, |_, cx| {
                            cx.emit(AgentPanelEvent::OpenFile {
                                machine: click_machine.clone(),
                                path: open_path.clone(),
                            });
                        });
                    })
                    .child(
                        div()
                            .id(("remove-attachment", ix))
                            .absolute()
                            .top(px(3.))
                            .right(px(3.))
                            .size(rems(1.5))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(theme.foreground.opacity(0.7))
                            .invisible()
                            .group_hover("attachment", |this| this.visible())
                            .child(
                                Icon::new(IconName::X)
                                    .size(ICON)
                                    .text_color(theme.background),
                            )
                            .on_click(remove),
                    )
                    .into_any_element()
            }))
            .into_any_element()
    }

    /// Accept dropped files — from the file tree (local or remote) or from the OS — into the composer.
    pub(super) fn with_composer_file_drop(&self, composer: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        composer
            .can_drop(|drag, _, _| can_drop_composer_attachment(drag))
            .drag_over::<DraggedFile>(|style, _, _, cx| style.border_color(cx.theme().primary))
            .drag_over::<ExternalPaths>(|style, _, _, cx| style.border_color(cx.theme().primary))
            .on_drop(cx.listener(|this, file: &DraggedFile, window, cx| {
                this.attach_dragged_file(file.machine.clone(), file.path.clone(), cx);
                this.focus_composer(window, cx);
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                let files = droppable_attachment_paths(paths.paths());
                if !files.is_empty() {
                    this.attach_files(files, cx);
                    this.focus_composer(window, cx);
                }
            }))
    }

    /// Bot chat composer: starts as a single-line pill with concentric circular
    /// "+" and send buttons, and expands into a rounded multi-line card as text
    /// grows or files are attached.
    pub(super) fn render_bot_composer_box(
        &self,
        expanded: bool,
        attachments: Option<AnyElement>,
        action: impl IntoElement,
        show_queue_hint: bool,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const BUTTON: Pixels = px(32.);
        const INSET: Pixels = px(6.);
        const RADIUS: Pixels = px(22.); // BUTTON / 2 + INSET, concentric in both modes

        let panel = cx.entity().downgrade();
        let add_bg = theme.secondary;
        let add_fg = theme.foreground.opacity(0.75);
        let add_button = Button::new("composer-add")
            .custom(
                gpui_kit::component::button::ButtonCustomVariant::new(cx)
                    .color(add_bg)
                    .hover(theme.secondary_hover)
                    .active(theme.secondary_active)
                    .foreground(add_fg)
                    .shadow(false),
            )
            .flex_none()
            .size(BUTTON)
            .w(BUTTON)
            .h(BUTTON)
            .p_0()
            .rounded(BUTTON / 2.)
            .rounded_full()
            .bg(add_bg)
            .border_1()
            .border_color(theme.border)
            .text_color(add_fg)
            .app_icon(IconName::Plus)
            .dropdown_menu(move |menu, _, _| {
                let panel = panel.clone();
                menu.item(
                    crate::style::menu_item_with_icon(t("Upload attachment"), IconName::Paperclip)
                        .on_click(move |_, window, cx| {
                            panel.update(cx, |this, cx| this.attach_images(window, cx)).ok();
                        }),
                )
            });

        let panel = cx.entity().downgrade();
        let textarea = Textarea::new(&self.composer)
            .small()
            .text_size(TEXT)
            .appearance(false)
            .bordered(false)
            .on_paste(move |item, _, cx| {
                panel.update(cx, |this, cx| this.paste(item, cx)).unwrap_or(false)
            });

        let shell = self.with_composer_file_drop(
            div()
                .id("composer")
                .w_full()
                .min_w_0()
                .rounded(RADIUS)
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .shadow_sm(),
            cx,
        );

        if !expanded {
            return shell
                .p(INSET)
                .flex()
                .items_center()
                .gap(px(2.))
                .child(add_button)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .min_h(BUTTON)
                        .flex()
                        .items_center()
                        .cursor_text()
                        .text_size(TEXT)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                if !this.composer_focus_handle(cx).is_focused(window) {
                                    this.focus_composer(window, cx);
                                }
                            }),
                        )
                        .child(textarea),
                )
                .when(show_queue_hint, |this| {
                    this.child(
                        div()
                            .mr(layout::SPACE_1)
                            .flex_none()
                            .text_size(TEXT)
                            .text_color(theme.muted_foreground)
                            .child(t("Enter to queue")),
                    )
                })
                .child(action)
                .into_any_element();
        }

        let has_attachments = attachments.is_some();
        shell
            .flex()
            .flex_col()
            .when_some(attachments, |this, attachments| {
                this.child(div().px(px(14.)).pt(px(12.)).pb(px(4.)).child(attachments))
            })
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(6.))
                    .pt(if has_attachments { px(4.) } else { px(10.) })
                    .pb(px(2.))
                    .text_size(TEXT)
                    .child(textarea),
            )
            .child(
                div()
                    .px(INSET)
                    .pb(INSET)
                    .pt(px(6.))
                    .flex()
                    .items_center()
                    .gap(layout::SPACE_2)
                    .child(add_button)
                    .child(div().flex_1())
                    .when(show_queue_hint, |this| {
                        this.child(
                            div()
                                .text_size(TEXT)
                                .text_color(theme.muted_foreground)
                                .child(t("Enter to queue")),
                        )
                    })
                    .child(action),
            )
            .into_any_element()
    }

    /// While the open thread has a background task running, redraw once a
    /// second: its time moves on.
    pub(super) fn ensure_tasks_tick(&mut self, cx: &mut Context<Self>) {
        let running = self.active.is_some_and(|id| self.s().has_running_task(id));
        if !running || self.tasks_tick.is_some() {
            return;
        }
        self.tasks_tick = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
            let go_on = this
                .update(cx, |this, cx| {
                    let go_on = this.active.is_some_and(|id| this.s().has_running_task(id));
                    if go_on {
                        cx.notify();
                    } else {
                        this.tasks_tick = None;
                    }
                    go_on
                })
                .unwrap_or(false);
            if !go_on {
                break;
            }
        }));
    }

    /// What the thread's agent runs in the background, above the composer:
    /// a line saying how many run (or that they ended), which opens to one
    /// row per task. Ended ones stay until the next message.
    pub(super) fn render_background_tasks(&self, id: u64, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tasks: Vec<agl::protocol::BackgroundTask> = self.s().shown_tasks(id).into_iter().cloned().collect();
        if tasks.is_empty() {
            return None;
        }
        let running = tasks.iter().filter(|t| t.running()).count();
        let theme = cx.theme().clone();
        let now = agl::protocol::now_ms();
        let failed = tasks.iter().any(|t| t.status == "failed");
        let summary = if running > 0 {
            tf("{n} background tasks running", &[("n", running.to_string())])
        } else if failed {
            t("A background task failed").to_string()
        } else {
            t("Background tasks finished").to_string()
        };
        let expanded = self.tasks_expanded;
        let status_icon = |task: &agl::protocol::BackgroundTask| -> AnyElement {
            match task.status.as_str() {
                "running" => Spinner::new().with_size(px(12.)).color(theme.primary).into_any_element(),
                "completed" => Icon::new(IconName::CircleCheck).size(ICON).text_color(theme.success).into_any_element(),
                "failed" => Icon::new(IconName::CircleAlert).size(ICON).text_color(theme.danger).into_any_element(),
                _ => Icon::new(IconName::X).size(ICON).text_color(theme.muted_foreground).into_any_element(),
            }
        };
        let header = div()
            .id("background-tasks-header")
            .flex()
            .items_center()
            .gap(layout::SPACE_2)
            .px(layout::SPACE_3)
            .py(layout::SPACE_1)
            .cursor_pointer()
            .text_size(TEXT)
            .child(if running > 0 {
                Spinner::new().with_size(px(12.)).color(theme.primary).into_any_element()
            } else if failed {
                Icon::new(IconName::CircleAlert).size(ICON).text_color(theme.danger).into_any_element()
            } else {
                Icon::new(IconName::CircleCheck).size(ICON).text_color(theme.success).into_any_element()
            })
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(summary))
            .child(
                Icon::new(if expanded { IconName::ChevronDown } else { IconName::ChevronRight })
                    .size(ICON)
                    .text_color(theme.muted_foreground),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.tasks_expanded = !this.tasks_expanded;
                cx.notify();
            }));
        let rows = tasks.iter().enumerate().map(|(ix, task)| {
            let kind = match task.kind.as_str() {
                "bash" => t("Command").to_string(),
                "agent" => t("Subagent").to_string(),
                other => other.to_string(),
            };
            let status = match task.status.as_str() {
                "running" => format_span(now.saturating_sub(task.started_at)),
                "completed" => t("Done").to_string(),
                "failed" => t("Failed").to_string(),
                _ => t("Stopped").to_string(),
            };
            let description = if task.description.is_empty() { task.id.clone() } else { task.description.clone() };
            div()
                .id(("background-task", ix))
                .flex()
                .flex_col()
                .px(layout::SPACE_3)
                .py(layout::SPACE_1)
                .border_t_1()
                .border_color(theme.border)
                .text_size(TEXT)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(layout::SPACE_2)
                        .child(div().flex_none().w(px(14.)).flex().justify_center().child(status_icon(task)))
                        .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(description))
                        .child(div().flex_none().text_color(theme.muted_foreground).child(kind))
                        .child(div().flex_none().min_w(px(48.)).text_right().text_color(theme.muted_foreground).child(status)),
                )
                .when_some(task.summary.clone().filter(|_| !task.running()), |this, summary| {
                    this.child(
                        div()
                            .pl(px(22.))
                            .text_color(theme.muted_foreground)
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(summary),
                    )
                })
        });
        Some(
            div()
                .id("background-tasks")
                .w_full()
                .max_h(px(200.))
                .overflow_x_hidden()
                .overflow_y_scroll()
                .mb(layout::SPACE_2)
                .rounded(layout::RADIUS)
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .child(header)
                .when(expanded, |this| this.children(rows))
                .into_any_element(),
        )
    }

    pub(super) fn render_pending_prompts(&self, id: u64, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shared = self.s();
        let prompts = shared.pending_prompts.get(&id)?;
        let theme = cx.theme().clone();
        let can_steer = self.can_steer(id);
        Some(
            div()
                .id("pending-prompts")
                .w_full()
                .max_h(px(160.))
                .overflow_x_hidden()
                .overflow_y_scroll()
                .mb(layout::SPACE_2)
                .rounded(layout::RADIUS)
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .children(prompts.iter().enumerate().map(|(index, prompt)| {
                    let turn_id = prompt.turn_id.clone();
                    let text = prompt.message.text.lines().next().unwrap_or("");
                    let status = match &prompt.state {
                        PromptState::Waiting | PromptState::Accepted { queued: true } => t("Queued"),
                        PromptState::Sending | PromptState::Accepted { queued: false } => t("Sending…"),
                        PromptState::Failed(_) => t("Send failed"),
                    };
                    let row = div()
                        .id(SharedString::from(turn_id.clone()))
                        .flex()
                        .items_center()
                        .gap(layout::SPACE_2)
                        .px(layout::SPACE_3)
                        .py(layout::SPACE_1)
                        .when(index > 0, |row| row.border_t_1().border_color(theme.border))
                        .text_size(TEXT)
                        .children(prompt.message.images.iter().take(3).map(|path| {
                            if is_image_path(path) {
                                img(path.clone())
                                    .size(px(24.))
                                    .flex_none()
                                    .rounded(layout::RADIUS)
                                    .object_fit(ObjectFit::Cover)
                                    .into_any_element()
                            } else {
                                Icon::new(IconName::FileText).size(ICON).flex_none()
                                    .text_color(theme.muted_foreground).into_any_element()
                            }
                        }))
                        .when(prompt.message.images.len() > 3, |row| {
                            row.child(div().flex_none().child(format!("+{}", prompt.message.images.len() - 3)))
                        })
                        .child(
                            div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap()
                                .child(if text.is_empty() { t("Image attachment").into() } else { text.to_owned() }),
                        )
                        .child(div().flex_none().text_color(theme.muted_foreground).child(status));
                    let row = match &prompt.state {
                        PromptState::Failed(error) => row.child(
                            crate::style::chrome_button("retry-prompt")
                                .app_icon(IconName::RefreshCw)
                                .accessibility_label("Retry queued message")
                                .on_click(cx.listener({
                                    let turn_id = turn_id.clone();
                                    move |this, _, _, cx| this.retry_pending_prompt(id, &turn_id, cx)
                                }))
                                .app_tooltip(tf("Retry send · {error}", &[("error", error.to_string())])),
                        ),
                        PromptState::Waiting if index == 0 && can_steer => row.child(
                            Button::new("steer-prompt")
                                .ghost()
                                .small()
                                .h(layout::CONTROL)
                                .app_label(t("Steer"))
                                .on_click(cx.listener({
                                    let turn_id = turn_id.clone();
                                    move |this, _, _, cx| {
                                        if this.sm().pending_prompt_mut(id, &turn_id).is_some() {
                                            this.dispatch_prompt(id, true, cx);
                                        }
                                    }
                                }))
                                .app_tooltip(t("Send into the current turn")),
                        ),
                        _ => row,
                    };
                    row.when(!prompt.is_submitted(), |row| {
                        row.child(
                            crate::style::chrome_button("remove-prompt")
                                .app_icon(IconName::X)
                                .accessibility_label("Remove queued message")
                                .on_click(cx.listener(move |this, _, _, cx| this.remove_pending_prompt(id, &turn_id, cx)))
                                .app_tooltip(t("Remove queued message")),
                        )
                    })
                }))
                .into_any_element(),
        )
    }
}
