//! Sidebar thread list, project filters, workspace switcher, and project dialogs.

use super::*;

impl AgentPanel {
    // ---- Sidebar ------------------------------------------------------------

    pub(super) fn set_settled(&mut self, id: u64, settled: bool, cx: &mut Context<Self>) {
        if let Some(mut thread) = self.thread_mut(id) {
            thread.mark_settled(settled, now_secs());
        }
        if settled {
            for set in &mut self.sm().store.tabs {
                set.retain_threads(|t| t != id);
            }
            if self.active == Some(id) {
                let current = self.tab_set_mut().current();
                self.active = current;
                self.sync_machine(cx);
            }
        }
        self.s().store.save();
        cx.notify();
    }

    /// Context tokens of an idle Claude thread whose prompt cache has expired
    /// and that should offer Compact-before-send, if idle compaction is on.
    pub(super) fn resume_compaction_tokens(&self, thread: &Thread, running: bool) -> Option<u64> {
        if running
            || thread.is_bot_space()
            || self.s().store.idle_compaction == crate::threads::IdleCompaction::Off
            || !thread.supports_compaction()
        {
            return None;
        }
        thread.stale_large_context(now_secs())
    }

    // ---- Settings -------------------------------------------------------------

    pub fn auto_archive_days(&self) -> Option<u16> {
        self.s().store.auto_archive_days
    }

    pub fn set_auto_archive_days(&mut self, days: Option<u16>, cx: &mut Context<Self>) {
        self.sm().store.auto_archive_days = days;
        self.s().store.save();
        cx.notify();
    }

    pub fn idle_compaction(&self) -> crate::threads::IdleCompaction {
        self.s().store.idle_compaction
    }

    pub fn set_idle_compaction(&mut self, mode: crate::threads::IdleCompaction, cx: &mut Context<Self>) {
        self.sm().store.idle_compaction = mode;
        self.s().store.save();
        cx.notify();
    }

    /// The interface language: `None` follows the system.
    pub fn language_preference(&self) -> Option<crate::i18n::Language> {
        crate::i18n::preference_from_setting(self.s().store.language.clone())
    }

    pub fn set_language(&mut self, preference: Option<crate::i18n::Language>, cx: &mut Context<Self>) {
        self.sm().store.language = crate::i18n::preference_to_setting(preference);
        self.s().store.save();
        crate::i18n::apply(preference);
        crate::set_app_menus(cx);
        cx.refresh_windows();
        cx.notify();
    }

    /// The theme this window shows: its workspace's, else the app's.
    pub fn theme_choice(&self) -> String {
        let s = self.s();
        self.workspace
            .as_ref()
            .and_then(|id| s.store.workspace_themes.get(id).cloned())
            .or_else(|| s.store.theme.clone())
            .unwrap_or_else(|| "system".into())
    }

    /// Give this window's workspace `theme`. It is also what workspaces
    /// without one start with from now on; those other windows show keep
    /// what they show.
    pub fn set_theme(&mut self, theme: String, window: &mut Window, cx: &mut Context<Self>) {
        {
            let mut s = self.sm();
            let current = s.store.theme.clone().unwrap_or_else(|| "system".into());
            let shown: Vec<String> = s.views().values().filter_map(|v| v.workspace.clone()).collect();
            for id in shown {
                s.store.workspace_themes.entry(id).or_insert_with(|| current.clone());
            }
            if let Some(id) = self.workspace.clone() {
                s.store.workspace_themes.insert(id, theme.clone());
            }
            s.store.theme = Some(theme.clone());
            s.store.save();
        }
        crate::style::set_choice(theme, window, cx);
        cx.notify();
    }

    pub fn set_typography(&mut self, value: crate::style::Typography, cx: &mut Context<Self>) {
        self.sm().store.typography = value.clone();
        self.s().store.save();
        crate::style::set_typography(value, cx);
    }

    /// Open the dialog that makes a project, or renames `renaming`.
    pub(crate) fn open_project_dialog(&mut self, renaming: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        // A project is made on the workspace's device: another device is
        // another workspace.
        let device = self.machine.clone();
        let creating = renaming.is_none();
        let renaming = renaming.map(|project| {
            let name = project_label(&project);
            let icon = self.project_icon(&project);
            (project, name, icon)
        });
        let dialog = cx.new(|cx| ProjectDialog::new(device, renaming, window, cx));
        let subscription = cx.subscribe_in(&dialog, window, Self::on_project_dialog);
        self.project_dialog = Some((dialog.clone(), subscription));
        let content = dialog.clone();
        window.open_dialog(cx, move |popup, _, _| {
            popup
                .w(px(crate::project_dialog::WIDTH))
                // In the middle of the window, however tall it grows as a
                // folder is picked.
                .centered()
                .title(t(if creating { "Create project" } else { "Edit project" }))
                // Enter belongs to the name being typed, which submits itself.
                .on_ok(|_, _, _| false)
                .child(content.clone())
        });
        // The dialog takes focus as it opens; hand it to the name after.
        window.defer(cx, move |window, cx| dialog.update(cx, |dialog, cx| dialog.focus(window, cx)));
    }

    pub(super) fn on_project_dialog(
        &mut self,
        _: &Entity<ProjectDialog>,
        event: &ProjectDialogEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.close_dialog(cx);
        self.project_dialog = None;
        match event {
            ProjectDialogEvent::Cancel => {}
            ProjectDialogEvent::Rename { project, name, icon } => {
                let workspace = self.workspace.clone();
                if let Some(ws) = self.sm().store.workspaces.iter_mut().find(|ws| Some(&ws.id) == workspace.as_ref()) {
                    if let Some(icon) = icon {
                        ws.project_icons.insert(project.clone(), icon.clone());
                    } else {
                        ws.project_icons.remove(project);
                    }
                }
                self.name_project(workspace, project, name, cx);
                self.s().store.save();
                cx.refresh_windows();
            }
            ProjectDialogEvent::Create { name, device, folder } => {
                self.add_project(device.clone(), folder.clone(), name.clone(), window, cx);
            }
        }
    }

    /// Ask before taking `project` off the list.
    pub(super) fn confirm_remove_project(&mut self, project: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        let message = tf("Remove “{name}”?", &[("name", project_label(&project))]);
        let answer = window.prompt(
            PromptLevel::Warning,
            &message,
            Some(t("The folder and its conversations are kept. Add the folder again to restore it to the project list.")),
            &[PromptButton::cancel(t("Cancel")), PromptButton::ok(t("Remove"))],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(1) {
                this.update(cx, |this, cx| this.remove_project(workspace, &project, cx)).ok();
            }
        })
        .detach();
    }

    /// Take `project` off the list of the workspace shown. Nothing of it is
    /// deleted.
    pub(super) fn remove_project(&mut self, workspace: Option<String>, project: &PathBuf, cx: &mut Context<Self>) {
        let Some(ws) = self.sm().store.workspaces.iter_mut().find(|w| Some(&w.id) == workspace.as_ref()).map(|ws| {
            ws.remove_project(project);
            ws.clone()
        }) else {
            return;
        };
        if self.workspace == workspace {
            self.expanded_projects.remove(project);
            if self.shown_project == ProjectSelection::Project(project.clone()) {
                self.shown_project = ProjectSelection::All;
            }
        }
        match ws.device.clone() {
            None => {
                self.sm().store.projects.retain(|p| p != project);
                // The next new thread works in no project, not in this one.
                if self.workspace == workspace && self.project.as_ref() == Some(project) {
                    cx.emit(AgentPanelEvent::SwitchProject(None));
                }
            }
            // One on another device is that device's record.
            Some(machine) => {
                if self.s().store.remote_dirs.get(&machine) == Some(project) {
                    self.sm().store.remote_dirs.remove(&machine);
                }
                let put = crate::sync::put_workspace(machine, ws);
                cx.background_executor()
                    .spawn(async move {
                        if let Err(err) = put.await {
                            eprintln!("codey: removing the project on its device failed: {err:#}");
                        }
                    })
                    .detach();
            }
        }
        self.s().store.save();
        cx.refresh_windows();
        cx.notify();
    }

    /// Call `project` `name` in workspace `id`; its folder's own name is no
    /// name to keep. A workspace on another device is told.
    pub(super) fn name_project(&mut self, id: Option<String>, project: &PathBuf, name: &str, cx: &mut Context<Self>) {
        let Some(ws) = self.sm().store.workspaces.iter_mut().find(|w| Some(&w.id) == id.as_ref()).map(|ws| {
            ws.add_project(project);
            if name == crate::threads::folder_label(project) {
                ws.project_names.remove(project);
            } else {
                ws.project_names.insert(project.clone(), name.to_string());
            }
            ws.clone()
        }) else {
            return;
        };
        // One on another device is that device's record.
        if let Some(machine) = ws.device.clone() {
            let put = crate::sync::put_workspace(machine, ws);
            cx.background_executor()
                .spawn(async move {
                    if let Err(err) = put.await {
                        eprintln!("codey: naming the project on its device failed: {err:#}");
                    }
                })
                .detach();
        }
    }

    /// A project called `name` in `dir` on `device` (`None`: this one): it
    /// joins the workspace shown, whose device it is on, and a new thread
    /// starts in it.
    pub(super) fn add_project(&mut self, device: Option<String>, dir: PathBuf, name: String, window: &mut Window, cx: &mut Context<Self>) {
        // The dialog offers the workspace's device only; one that switched
        // workspace while it was up has no business with the folder.
        if device != self.machine {
            return;
        }
        let id = self.workspace.clone();
        self.name_project(id, &dir, &name, cx);
        self.s().store.save();
        self.set_sidebar_tab(SidebarTab::Projects, cx);
        self.expanded_projects.insert(dir.clone());
        self.new_thread_in_project(Some(dir), window, cx);
        cx.refresh_windows();
        cx.notify();
    }

    pub(crate) fn new_thread_in_project(&mut self, project: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        // Another device's project is a folder there: the new thread works
        // in it on that device; this window's project stays as it is.
        if let Some(machine) = self.machine.clone() {
            if let Some(dir) = &project {
                let active = self.workspace.clone();
                if let Some(ws) = self.sm().store.workspaces.iter_mut().find(|w| Some(&w.id) == active.as_ref()) {
                    ws.add_project(dir);
                }
            }
            match project {
                Some(dir) => self.sm().store.remote_dirs.insert(machine, dir),
                None => self.sm().store.remote_dirs.remove(&machine),
            };
            self.s().store.save();
            self.new_thread(window, cx);
            return;
        }
        if project != self.project {
            cx.emit(AgentPanelEvent::SwitchProject(project.clone()));
            self.project = project;
        }
        self.new_thread(window, cx);
    }

    /// A conversation with its current agent and trailing activity.
    /// Where a thread stands, for its dot in the sidebar.
    pub(super) fn thread_status(&self, thread: &Thread) -> ThreadStatus {
        let running = self.s().running.contains(&thread.id);
        // Only what happened since the last turn ended counts.
        let last_turn = thread
            .items
            .iter()
            .rposition(|item| matches!(item, ChatItem::TurnEnd { .. }) )
            .map_or(0, |ix| ix + 1);
        let recent = &thread.items[last_turn.min(thread.items.len())..];
        if running
            && recent.iter().any(|item| {
                matches!(
                    item,
                    ChatItem::Approval { decision: None, .. } | ChatItem::Question { resolved_by: None, .. }
                )
            })
        {
            return ThreadStatus::NeedsYou;
        }
        if running {
            return ThreadStatus::Working;
        }
        // The last thing said was an error, with no turn ended cleanly since.
        let send_failed = self.s().pending_prompts.get(&thread.id)
            .and_then(VecDeque::front)
            .is_some_and(|prompt| matches!(prompt.state, PromptState::Failed(_)));
        let turn_failed = thread
            .items
            .iter()
            .rev()
            .find(|item| !matches!(item, ChatItem::Plan(_) | ChatItem::TurnEnd { .. }))
            .is_some_and(|item| matches!(item, ChatItem::Error(_)));
        if send_failed || turn_failed {
            ThreadStatus::Failed
        } else if self.s().unread.contains(&thread.id) {
            ThreadStatus::Done
        } else {
            ThreadStatus::Idle
        }
    }

    pub(super) fn render_thread_row(&self, thread: &Thread, indent: bool, flat: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let id = thread.id;
        let active = self.active == Some(id) && self.sidebar_tab() != SidebarTab::Terminal;
        let menu_background = theme.sidebar.opacity(1.).blend(if active { theme.list_active } else { theme.list_hover });
        let running = self.s().running.contains(&id);
        let background = !running && self.s().has_running_task(id);
        let settled = thread.settled;
        let open = self.is_open_in_tab(thread);
        let project = thread.project.as_ref().filter(|_| flat);
        let icon_size = crate::style::size::icon_pixels(cx);
        let avatar_width = avatar_size(cx);
        let agent_icon_offset = px(-4.);
        let first_line = div()
            .h(if flat { avatar_width.max(layout::SIDEBAR_ROW - px(6.)) } else { layout::SIDEBAR_ROW })
            .flex()
            .items_center()
            .gap(layout::SPACE_2)
            // The status dot sits under the project's avatar, so the
            // thread itself reads as indented beneath the project.
            .child(
                div()
                    .w(avatar_width)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(render_status_dot(self.thread_status(thread), id, cx)),
            )
            .child(
                div()
                    .flex_none()
                    // Closer to the dot than the row's gap, so the two read as a pair.
                    .ml(agent_icon_offset)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(agent_icon(&thread.agent, icon_size, cx)),
            )
            .child(
                div().flex_1().min_w_0().truncate()
                    .text_color(if active || open { theme.foreground } else { theme.foreground.opacity(0.8) })
                    .when(open, |this| this.font_weight(FontWeight::MEDIUM))
                    .child(display_title(&thread.title)),
            )
            // A scheduled task started it, not someone typing.
            .when(thread.task.is_some(), |this| {
                this.child(Icon::new(IconName::CalendarClock).size(ICON).flex_none().text_color(theme.muted_foreground))
            })
            // The sidebar shows one device at a time; only a thread from
            // another one (in a tab, say) names its device.
            .when_some(thread.machine.as_deref().filter(|m| self.machine.as_deref() != Some(*m)), |this, machine| {
                let name = self.machine_name(machine, thread.machine_name.as_deref());
                this.child(
                    div().flex_none().max_w(px(90.)).overflow_hidden().text_ellipsis().whitespace_nowrap()
                        .flex().items_center().gap(px(3.))
                        .text_size(TEXT).text_color(theme.muted_foreground)
                        .child(Icon::new(IconName::Monitor).size(ICON))
                        .child(name),
                )
            })
            // On hover the menu takes the place of the time or activity indicator.
            .child(
                div()
                    .flex_none()
                    .relative()
                    .group_hover("thread", |this| this.min_w(layout::CONTROL))
                    .h_full()
                    .flex()
                    .items_center()
                    .when(flat && !running && !background, |this| {
                        this.child(div().group_hover("thread", |this| this.invisible())
                            .text_size(rems(0.875)).text_color(theme.muted_foreground)
                            .child(crate::threads::relative_time(thread.updated_at)))
                    })
                    .when(running, |this| {
                        this.child(div().group_hover("thread", |this| this.invisible()).child(render_working(cx)))
                    })
                    .when(background, |this| {
                        this.child(div().group_hover("thread", |this| this.invisible()).child(render_background(cx)))
                    })
                    .child({
                        let panel = cx.entity().downgrade();
                        div()
                            .id(("thread-actions", id))
                            .absolute()
                            // Under the section's icons: indented rows pad
                            // their end more than the header does.
                            .right(if indent { layout::SIDEBAR_ROW_INSET - layout::SPACE_3 } else { px(0.) })
                            .top_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .invisible()
                            .group_hover("thread", |this| this.visible())
                            .child(
                                crate::style::chrome_button("thread-menu")
                                    .custom(
                                        gpui_kit::component::button::ButtonCustomVariant::new(cx)
                                            .color(menu_background)
                                            .hover(menu_background)
                                            .active(menu_background)
                                            .foreground(theme.muted_foreground)
                                            .shadow(false),
                                    )
                                    .child(Icon::new(IconName::Ellipsis).size(ICON))
                                    .text_color(theme.muted_foreground)
                                    .on_click(|_, _, cx| cx.stop_propagation())
                                    .dropdown_menu(thread_menu(panel, id, settled)),
                            )
                    }),
            );

        div()
            .id((if indent { "project-thread" } else { "thread" }, id))
            .group("thread")
            .flex_none()
            .px(layout::SIDEBAR_ROW_INSET)
            .flex()
            .flex_col()
            .rounded(px(10.))
            .cursor_pointer()
            .text_size(TEXT)
            .when(active, |this| this.bg(theme.list_active))
            .when(!active, |this| this.hover(|this| this.bg(theme.list_hover)))
            .when(indent, |this| this.pr(layout::SPACE_3))
            .when(flat, |this| this.py(px(3.)))
            .child(first_line)
            .when_some(project, |this, path| {
                let name = SharedString::from(project_label(path));
                let action_size = px(20.);
                this.child(
                    div()
                        .id(("flat-thread-project", id))
                        .group("project")
                        .min_h(action_size)
                        .flex()
                        .items_center()
                        .gap(layout::SPACE_2)
                        .pl(avatar_width + icon_size + layout::SPACE_2 * 2. + agent_icon_offset)
                        .child(div().flex_1().min_w_0().truncate().text_size(rems(0.875))
                            .text_color(theme.muted_foreground).child(name))
                        .child(
                            div().id("flat-project-actions")
                                .w_0()
                                .h(action_size)
                                .flex_none()
                                .overflow_hidden()
                                .group_hover("project", |this| this.w(action_size))
                                .child(Self::project_actions(path, action_size, false, cx)),
                        ),
                )
            })
            // A click shows the thread in the active tab; ⌘-click or a
            // middle-click opens it in a new one, as links do in a browser.
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if event.modifiers().platform {
                    this.open_in_new_tab(id, window, cx);
                } else {
                    this.select_thread(id, window, cx);
                }
            }))
            .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, window, cx| {
                this.open_in_new_tab(id, window, cx);
            }))
            .context_menu(thread_menu(cx.entity().downgrade(), id, settled))
            .into_any_element()
    }

    pub(super) fn project_actions(project: &std::path::Path, size: Pixels, show_menu: bool, cx: &mut Context<Self>) -> AnyElement {
        let color = cx.theme().muted_foreground;
        let button = |id, icon| {
            crate::style::chrome_button(id)
                .size(size)
                .w(size)
                .h(size)
                .child(Icon::new(icon).size(ICON).text_color(color))
        };
        let new_thread_path = project.to_path_buf();
        div().flex().items_center()
            .when(show_menu, |this| this.child(
                button("project-menu", IconName::Ellipsis)
                    .accessibility_label(t("Project options"))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .dropdown_menu(project_menu(cx.entity().downgrade(), project.to_path_buf())),
            ))
            .child(
                button("new-project-thread", IconName::SquarePen)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.new_thread_in_project(Some(new_thread_path.clone()), window, cx);
                    }))
                    .app_tooltip(t("New Thread")),
            )
            .into_any_element()
    }

    pub(super) fn project_icon(&self, project: &std::path::Path) -> Option<crate::threads::ProjectIcon> {
        self.s().store.workspaces.iter().find(|ws| Some(&ws.id) == self.workspace.as_ref())?
            .project_icons.get(project).cloned()
    }

    pub(super) fn render_project_filter(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let filtering = self.shown_project != ProjectSelection::All;
        let filter = self.project_filter.clone();
        Popover::new("project-filter")
            .anchor(Anchor::TopRight)
            .open(self.project_filter_open)
            .on_open_change(cx.listener(|this, open: &bool, window, cx| {
                this.project_filter_open = *open;
                if *open {
                    let projects = this.device_projects();
                    let icons = this.s().store.workspaces.iter().find(|ws| Some(&ws.id) == this.workspace.as_ref())
                        .map(|ws| ws.project_icons.clone()).unwrap_or_default();
                    let (shown, sort) = (this.shown_project.clone(), this.s().store.project_sort);
                    let flat = this.s().store.flat_project_threads;
                    this.project_filter.update(cx, |filter, cx| {
                        filter.open(
                            crate::project_filter::ProjectFilterOptions {
                                projects,
                                icons,
                                selected: shown,
                                sort,
                                flat,
                            },
                            window,
                            cx,
                        );
                    });
                }
                cx.notify();
            }))
            .p_0()
            .trigger(
                crate::style::chrome_button("project-filter-button")
                    .child(Icon::new(IconName::ListFilter).size(ICON))
                    // Showing one project: say so.
                    .text_color(if filtering { theme.primary } else { theme.muted_foreground })
                    .accessibility_label(t("Filter projects")),
            )
            .content(move |_, _, _| filter.clone())
    }

    /// The projects of the device the sidebar shows, most recently active
    /// first: this one's opened folders, another's last picked folder, and
    /// the folders their threads work in.
    pub(crate) fn device_projects(&self) -> Vec<PathBuf> {
        let mut projects: Vec<PathBuf> = self.s().store.workspaces.iter().find(|w| Some(&w.id) == self.workspace.as_ref()).map(|w| w.projects.clone()).unwrap_or_default();
        let mut latest: HashMap<PathBuf, u64> = HashMap::new();
        let shared = self.shared.clone();
        let shared = shared.borrow();
        for thread in shared
            .store
            .threads
            .iter()
            .filter(|t| !t.settled && !t.is_bot_space() && shared.is_visible_thread(t) && self.in_active_workspace(t))
        {
            if let Some(project) = &thread.project {
                let at = latest.entry(project.clone()).or_default();
                *at = (*at).max(thread.updated_at);
                if !projects.contains(project) {
                    projects.push(project.clone());
                }
            }
        }
        // Not the ones removed from the list, whatever threads worked there.
        if let Some(ws) = shared.store.workspaces.iter().find(|w| Some(&w.id) == self.workspace.as_ref()) {
            projects.retain(|p| !ws.removed(p));
        }
        projects.sort_by_key(|p| std::cmp::Reverse(latest.get(p).copied().unwrap_or(0)));
        projects
    }

    /// Whether `thread` is in the workspace the window shows.
    pub(super) fn in_active_workspace(&self, thread: &Thread) -> bool {
        let active = self.workspace.as_ref();
        active.is_some() && self.s().store.workspace_of(thread).map(|w| &w.id) == active
    }

    /// The other devices a workspace can live on, for the workspace menu.
    pub(super) fn menu_devices(&self) -> Vec<MenuDevice> {
        let shared = self.s();
        let hosts = shared.hosts().to_vec();
        let mut devices: Vec<MenuDevice> = hosts
            .iter()
            .map(|h| MenuDevice { id: h.id.clone(), name: h.name.clone(), online: self.machine_online(&h.id) })
            .collect();
        for w in &self.s().store.workspaces {
            if let Some(id) = &w.device
                && !devices.iter().any(|d| &d.id == id) {
                    let name = self.machine_name(id, w.device_name.as_deref());
                    devices.push(MenuDevice { id: id.clone(), name, online: self.machine_online(id) });
                }
        }
        devices
    }

    /// This window's workspace was deleted: show one no window shows, or
    /// close the window when every other is shown already.
    pub(super) fn leave_gone_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gone = self.workspace.as_ref().is_some_and(|id| !self.s().store.workspaces.iter().any(|w| &w.id == id));
        if !gone {
            return;
        }
        let next = self.s().free_workspace();
        match next {
            Some(id) => self.activate_workspace(id, window, cx),
            None => window.remove_window(),
        }
    }

    pub(super) fn activate_workspace(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        // A workspace shows in one window at a time: go to the one showing it.
        if self.workspace.as_deref() != Some(id.as_str()) && self.hand_off(&id, |_, _, _| {}, cx) {
            return;
        }
        let Some(ws) = self.s().store.workspaces.iter().find(|w| w.id == id).cloned() else { return };
        self.workspace = Some(id);
        self.shown_project = ProjectSelection::All;
        self.set_machine(ws.device.clone(), cx);
        self.remember_workspace();
        self.report();
        // Each workspace keeps its own tabs, of its own threads only (a
        // thread's workspace can change as devices sync): show the one last
        // active there.
        self.tab_set_mut();
        self.sm().store.drop_foreign_tabs();
        let current = self.tab_set_mut().current();
        self.active = current;
        if let Some(id) = current
            && self.s().thread(id).is_some_and(|t| t.machine.is_some())
        {
            self.request_remote_thread(id, true);
        }
        if self.active_thread().is_some_and(|t| !self.in_active_workspace(&t)) {
            self.new_thread(window, cx);
        }
        self.sync_machine(cx);
        self.pin_to_bottom(cx);
        self.s().store.save();
        cx.notify();
    }

    pub(super) fn on_workspace_menu(
        &mut self,
        _: &Entity<WorkspaceMenu>,
        event: &WorkspaceMenuEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            WorkspaceMenuEvent::Activate(id) => {
                self.workspace_menu_open = false;
                self.activate_workspace(id.clone(), window, cx);
            }
            WorkspaceMenuEvent::OpenInNewWindow(id) => {
                self.workspace_menu_open = false;
                if !self.hand_off(id, |_, _, _| {}, cx) {
                    let id = id.clone();
                    cx.defer(move |cx| crate::workspace::open_main_window(None, Some(id), cx));
                }
                cx.notify();
            }
            WorkspaceMenuEvent::Create { title, icon, device } => {
                let id = self.create_workspace(title.clone(), icon.clone(), device.clone(), cx);
                self.workspace_menu_open = false;
                self.activate_workspace(id, window, cx);
            }
            WorkspaceMenuEvent::ManageWorkspaces => {
                self.workspace_menu_open = false;
                cx.emit(AgentPanelEvent::OpenWorkspaceSettings);
                cx.notify();
            }
        }
    }

    /// Every workspace this machine knows, its own and the ones mounted
    /// from other devices (Settings → Workspaces).
    pub(crate) fn workspaces(&self) -> Vec<crate::threads::Workspace> {
        self.s().store.workspaces.clone()
    }

    /// The workspace this window shows.
    pub(crate) fn workspace_id(&self) -> Option<String> {
        self.workspace.clone()
    }

    pub(crate) fn active_workspace(&self) -> Option<Ref<'_, crate::threads::Workspace>> {
        let id = self.workspace.as_deref()?;
        Ref::filter_map(self.s(), |s| s.store.workspaces.iter().find(|ws| ws.id == id)).ok()
    }

    /// How many conversations are in workspace `id`.
    pub(crate) fn workspace_thread_count(&self, id: &str) -> usize {
        let s = self.s();
        s.store
            .threads
            .iter()
            .filter(|t| s.is_visible_thread(t) && s.store.workspace_of(t).is_some_and(|w| w.id == id))
            .count()
    }

    /// Make a workspace, here or on another device (`device`: its id and
    /// name), which keeps the record of it; its id.
    pub(crate) fn create_workspace(
        &mut self,
        title: String,
        icon: Option<String>,
        device: Option<(String, String)>,
        cx: &mut Context<Self>,
    ) -> String {
        let (device, device_name) = device.map_or((None, None), |(id, name)| (Some(id), Some(name)));
        let ws = crate::threads::Workspace::new(title, icon, device.clone(), device_name);
        // One on another device is that device's record.
        if let Some(machine) = device {
            let put = crate::sync::put_workspace(machine, ws.clone());
            cx.background_executor()
                .spawn(async move {
                    if let Err(err) = put.await {
                        eprintln!("codey: creating the workspace on its device failed: {err:#}");
                    }
                })
                .detach();
        }
        let id = ws.id.clone();
        self.sm().store.workspaces.push(ws);
        self.s().store.save();
        cx.notify();
        id
    }

    /// Rename workspace `id` or change its icon, on its device too.
    pub(crate) fn edit_workspace(&mut self, id: &str, title: String, icon: Option<String>, cx: &mut Context<Self>) {
        if let Some(ws) = self.sm().store.workspaces.iter_mut().find(|w| w.id == id) {
            ws.title = title;
            ws.icon = icon;
            if let Some(machine) = ws.device.clone() {
                let put = crate::sync::put_workspace(machine, ws.clone());
                cx.background_executor().spawn(async move { put.await.ok() }).detach();
            }
        }
        self.s().store.save();
        cx.notify();
    }


    /// Delete workspace `id`, on the device it lives on too; the windows
    /// showing it move on. Why not, when that device would not.
    pub(crate) fn delete_workspace(&mut self, id: &str, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        let Some(ws) = self.s().store.workspaces.iter().find(|w| w.id == id).cloned() else { return Task::ready(Ok(())) };
        if !crate::threads::Workspace::deletable(&self.s().store.workspaces, id) {
            return Task::ready(Ok(()));
        }
        // Another device keeps the record: it is deleted there first, or the
        // next list of its workspaces would bring it right back.
        let Some(machine) = ws.device.clone().filter(|_| !ws.on_ssh_server()) else {
            self.hub.update(cx, |hub, cx| hub.delete_workspace(id, cx));
            cx.notify();
            return Task::ready(Ok(()));
        };
        let device = self.machine_name(&machine, ws.device_name.as_deref());
        let delete = crate::sync::delete_workspace(machine, ws.id.clone());
        let id = ws.id.clone();
        cx.spawn(async move |this, cx| {
            if let Err(err) = delete.await {
                let err = format!("{err:#}");
                return Err(if err.contains("unknown method") {
                    tf("Codey on {device} is too old to delete its workspaces from here: update it there first.", &[("device", device)])
                } else {
                    tf("Could not delete the workspace on {device}: {err}", &[("device", device), ("err", err)])
                });
            }
            this.update(cx, |this, cx| {
                this.hub.update(cx, |hub, cx| hub.delete_workspace(&id, cx));
                cx.notify();
            })
            .map_err(|_| "the app is closing".to_string())
        })
    }

    /// The workspace menu's button: the workspace shown, its device when it
    /// is another one.
    pub fn render_workspace_switcher(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let ws = self.active_workspace();
        let title = ws.as_ref().map(|w| w.title.clone()).unwrap_or_else(remote::this_name);
        let icon = ws.as_ref().and_then(|w| w.icon.clone());
        let menu = self.workspace_menu.clone();
        Popover::new("workspace-menu")
            .anchor(Anchor::TopLeft)
            .open(self.workspace_menu_open)
            .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                this.workspace_menu_open = *open;
                if *open {
                    crate::hub_view::prune(&mut this.sm(), cx);
                    let (workspaces, active, devices) = (this.s().store.workspaces.clone(), this.workspace.clone(), this.menu_devices());
                    let elsewhere: Vec<String> = this
                        .s()
                        .views()
                        .iter()
                        .filter(|(panel, _)| **panel != this.entity_id.as_u64())
                        .filter_map(|(_, v)| v.workspace.clone())
                        .collect();
                    this.workspace_menu.update(cx, |menu, cx| menu.open(workspaces, active, elsewhere, devices, cx));
                }
                cx.notify();
            }))
            .p_0()
            .trigger(
                Button::new("workspace-switcher")
                    .ghost()
                    .w_full()
                    .h(layout::CONTROL)
                    .px(layout::SPACE_2)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(layout::SPACE_2)
                            .text_size(TEXT)
                            .child(crate::workspace_switcher::avatar(icon.as_deref(), &title, px(18.), cx))
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(div().flex_1())
                            .child(Icon::new(IconName::ChevronDown).size(ICON).text_color(theme.muted_foreground)),
                    ),
            )
            .content(move |_, _, _| menu.clone())
            .into_any_element()
    }

    pub(crate) fn active_workspace_id(&self) -> Option<String> {
        self.workspace.clone()
    }

    pub(crate) fn sidebar_tabs(&self) -> crate::threads::SidebarTabs {
        self.s().store.sidebar_tabs.normalized()
    }

    pub(crate) fn sidebar_layout(&self) -> crate::threads::SidebarLayout {
        self.s().store.sidebar_layout
    }

    pub(crate) fn set_sidebar_layout(
        &mut self,
        layout: crate::threads::SidebarLayout,
        cx: &mut Context<Self>,
    ) {
        if self.s().store.sidebar_layout == layout {
            return;
        }
        self.sm().store.sidebar_layout = layout;
        self.s().store.save();
        cx.refresh_windows();
        cx.notify();
    }

    pub(super) fn leave_terminal_tab(&mut self, preferred: Option<SidebarTab>) {
        if self.sidebar_tab != SidebarTab::Terminal {
            return;
        }
        let target = preferred
            .filter(|&t| t != SidebarTab::Terminal && self.is_sidebar_tab_visible(t))
            .or_else(|| {
                [SidebarTab::Projects, SidebarTab::Chats, SidebarTab::Bots]
                    .into_iter()
                    .find(|&t| self.is_sidebar_tab_visible(t))
            })
            .unwrap_or(SidebarTab::Projects);
        self.sidebar_tab = target;
        self.project_filter_open = false;
        self.sm().store.tab = Some(target.as_setting().into());
        self.s().store.save();
    }

    pub(crate) fn is_sidebar_tab_visible(&self, tab: SidebarTab) -> bool {
        let tabs = self.sidebar_tabs();
        match tab {
            SidebarTab::Projects => tabs.projects,
            SidebarTab::Chats => tabs.chats,
            SidebarTab::Bots => self.workspace_has_bots(),
            SidebarTab::Terminal => tabs.terminal,
        }
    }

    pub(super) fn fallback_sidebar_tab(&self) -> SidebarTab {
        [SidebarTab::Projects, SidebarTab::Chats, SidebarTab::Bots, SidebarTab::Terminal]
            .into_iter()
            .find(|&tab| self.is_sidebar_tab_visible(tab))
            .unwrap_or(SidebarTab::Projects)
    }

    pub(crate) fn sidebar_tab(&self) -> SidebarTab {
        if self.is_sidebar_tab_visible(self.sidebar_tab) {
            self.sidebar_tab
        } else {
            self.fallback_sidebar_tab()
        }
    }

    pub(crate) fn set_sidebar_tab(&mut self, tab: SidebarTab, cx: &mut Context<Self>) {
        let tab = if self.is_sidebar_tab_visible(tab) {
            tab
        } else {
            self.fallback_sidebar_tab()
        };
        if self.sidebar_tab != tab {
            self.sidebar_tab = tab;
            self.project_filter_open = false;
            self.sm().store.tab = Some(tab.as_setting().into());
            self.s().store.save();
            cx.notify();
        }
    }

    pub(crate) fn set_sidebar_tab_enabled(
        &mut self,
        tab: SidebarTab,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let mut next = self.sidebar_tabs();
        match tab {
            SidebarTab::Projects => next.projects = enabled,
            SidebarTab::Chats => next.chats = enabled,
            SidebarTab::Bots => next.bots = enabled,
            SidebarTab::Terminal => next.terminal = enabled,
        }
        if next.enabled_count() == 0 {
            return;
        }
        self.sm().store.sidebar_tabs = next;
        let resolved = self.sidebar_tab();
        if self.sidebar_tab != resolved {
            self.sidebar_tab = resolved;
            self.project_filter_open = false;
            self.sm().store.tab = Some(resolved.as_setting().into());
        }
        self.s().store.save();
        cx.notify();
    }

    /// `(running, unread)` state for a sidebar tab in the active workspace.
    pub(crate) fn sidebar_tab_badge(&self, tab: SidebarTab) -> (bool, bool) {
        if self.device_reach().is_some_and(|(_, r)| r != crate::live::Reach::Connected) {
            return (false, false);
        }
        match tab {
            SidebarTab::Bots => self.bots_tab_badge(),
            SidebarTab::Terminal => (false, false),
            SidebarTab::Projects | SidebarTab::Chats => {
                let want_project = tab == SidebarTab::Projects;
                let s = self.s();
                let mut running = false;
                let mut unread = false;
                for t in s.store.threads.iter().filter(|t| {
                    !t.settled
                        && !t.is_bot_space()
                        && t.project.is_some() == want_project
                        && s.is_visible_thread(t)
                        && self.in_active_workspace(t)
                }) {
                    running |= s.running.contains(&t.id);
                    unread |= s.unread.contains(&t.id);
                }
                (running, unread)
            }
        }
    }

    pub fn render_sidebar(
        &mut self,
        terminal_workspace: Option<&Entity<crate::terminal_workspace::TerminalWorkspace>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.report();
        self.follow_workspace_device();
        self.ensure_tasks_tick(cx);
        if let Some(notice) = self.render_device_notice(true, cx) {
            return notice;
        }
        let theme = cx.theme().clone();
        let tab = self.sidebar_tab();
        let unified = self.sidebar_layout() == crate::threads::SidebarLayout::List;
        let show_projects = if unified {
            self.is_sidebar_tab_visible(SidebarTab::Projects)
        } else {
            tab == SidebarTab::Projects
        };
        let show_chats = if unified {
            self.is_sidebar_tab_visible(SidebarTab::Chats)
        } else {
            tab == SidebarTab::Chats
        };
        let show_bots = if unified {
            self.is_sidebar_tab_visible(SidebarTab::Bots)
        } else {
            tab == SidebarTab::Bots
        };
        let show_terminal = unified && self.is_sidebar_tab_visible(SidebarTab::Terminal) && terminal_workspace.is_some();

        // Threads, as one list per project.
        enum Entry<'a> {
            Thread(&'a Thread),
        }
        impl Entry<'_> {
            fn updated(&self) -> u64 {
                match self {
                    Entry::Thread(t) => t.updated_at,
                }
            }
        }
        // One workspace at a time, picked at the top: its projects, chats, or bots.
        let shared = self.shared.clone();
        let shared = shared.borrow();
        let active_threads = || {
            shared
                .store
                .threads
                .iter()
                .filter(|t| !t.settled && !t.is_bot_space() && shared.is_visible_thread(t) && self.in_active_workspace(t))
        };
        let icon_button = |id: &'static str, icon: IconName| {
            crate::style::chrome_button(id)
                .child(Icon::new(icon).size(ICON))
                .text_color(theme.muted_foreground)
        };

        // One project picked in the filter menu: only it, opened.
        let selection = &self.shown_project;
        let mut list = div()
            .id(if unified {
                "unified-sidebar-list"
            } else {
                match tab {
                    SidebarTab::Projects => "project-list",
                    SidebarTab::Chats => "chat-list",
                    SidebarTab::Bots => "bot-list",
                    SidebarTab::Terminal => "terminal-list",
                }
            })
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(layout::SIDEBAR_INSET)
            .pt(layout::SPACE_2)
            .pb(layout::SPACE_2)
            .flex()
            .flex_col()
            ;

        // The entries of one group, capped unless asked for all.
        let push_entries = |this: &Self,
                                list: Stateful<Div>,
                                key: Option<PathBuf>,
                                entries: &[Entry],
                                indent: bool,
                                flat: bool,
                                cx: &mut Context<Self>|
         -> Stateful<Div> {
            let all = if flat { this.all_flat_threads } else { this.long_projects.contains(&key) };
            let limit = if flat { 30 } else if indent { 3 } else { THREADS_PER_PROJECT };
            let shown = if all { entries.len() } else { entries.len().min(limit) };
            let mut list = list.child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(if flat { px(4.) } else { px(1.) })
                    .children(entries[..shown].iter().map(|entry| match entry {
                        Entry::Thread(t) => this.render_thread_row(t, indent, flat, cx),
                    })),
            );
            let more = entries.len() - shown;
            if more > 0 {
                list = list.child(
                    div()
                        .id(SharedString::from(if flat { "more-flat-threads".into() } else { format!("more-{key:?}") }))
                        .h(layout::CONTROL)
                        .pl(layout::SIDEBAR_ROW_INSET + avatar_size(cx) + layout::SPACE_2)
                        .flex()
                        .items_center()
                        .text_size(TEXT)
                        .text_color(theme.muted_foreground)
                        .cursor_pointer()
                        .hover(|this| this.text_color(theme.foreground))
                        .child(tf("More ({n})", &[("n", more.to_string())]))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if flat {
                                this.all_flat_threads = true;
                            } else {
                                this.long_projects.insert(key.clone());
                            }
                            cx.notify();
                        })),
                );
            }
            list
        };

        let section_header = |this: &Self,
                              id: &'static str,
                              label: &'static str,
                              section_tab: SidebarTab,
                              top_gap: bool,
                              cx: &mut Context<Self>| {
            let collapsed = unified && this.collapsed_sections.contains(&section_tab);
            div()
                .flex_none()
                .when(top_gap, |d| d.mt(layout::SPACE_3))
                .h(layout::SIDEBAR_NAV_ROW)
                .flex()
                .items_center()
                .px(layout::SIDEBAR_ROW_INSET)
                .child(
                    div()
                        .id(id)
                        .flex_1()
                        .h_full()
                        .flex()
                        .items_center()
                        .gap(layout::SPACE_1)
                        .text_size(TEXT)
                        .text_color(theme.muted_foreground)
                        .when(unified, |d| {
                            d.cursor_pointer()
                                .hover(|d| d.text_color(theme.foreground))
                                .child(
                                    Icon::new(if collapsed {
                                        IconName::ChevronRight
                                    } else {
                                        IconName::ChevronDown
                                    })
                                    .size(px(12.)),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.collapsed_sections.insert(section_tab) {
                                        this.collapsed_sections.remove(&section_tab);
                                    }
                                    cx.notify();
                                }))
                        })
                        .child(t(label)),
                )
        };

        let mut section_count = 0usize;

        if show_projects {
        let projects_collapsed = unified && self.collapsed_sections.contains(&SidebarTab::Projects);
        list = list.child(
            section_header(self, "projects-section", "Projects", SidebarTab::Projects, section_count > 0, cx)
                .child(self.render_project_filter(cx))
                .child(
                    icon_button("add-project", IconName::FolderPlus)
                        .on_click(cx.listener(|this, _, window, cx| this.open_project_dialog(None, window, cx)))
                        .app_tooltip(t("Open Folder (⌘O)")),
                ),
        );
        section_count += 1;

        if !projects_collapsed {
        if shared.store.flat_project_threads {
            let workspace = shared.store.workspaces.iter().find(|w| Some(&w.id) == self.workspace.as_ref());
            let mut entries: Vec<_> = active_threads()
                .filter(|thread| thread.project.as_ref().is_some_and(|path| {
                    selection.includes(Some(path)) && workspace.is_none_or(|workspace| !workspace.removed(path))
                }))
                .collect();
            entries.sort_by_key(|thread| (std::cmp::Reverse(thread.updated_at), thread.id));
            let entries: Vec<_> = entries.into_iter().map(Entry::Thread).collect();
            if entries.is_empty() {
                let label = if self.device_projects().is_empty() { "Open a folder to start a project" } else { "No threads yet" };
                list = list.child(div().px(layout::SIDEBAR_ROW_INSET).py_1().text_size(TEXT)
                    .text_color(theme.muted_foreground).child(t(label)));
            }
            list = push_entries(self, list, None, &entries, false, true, cx);
        } else {
            // Ordered, so equal timestamps never reshuffle from one frame to the next.
            let mut groups: std::collections::BTreeMap<Option<PathBuf>, Vec<Entry>> = Default::default();
            for thread in active_threads() {
                groups.entry(thread.project.clone()).or_default().push(Entry::Thread(thread));
            }
            for entries in groups.values_mut() {
                entries.sort_by(|a, b| {
                    let key = |e: &Entry| match e {
                        Entry::Thread(t) => t.id.to_string(),
                    };
                    b.updated().cmp(&a.updated()).then_with(|| key(a).cmp(&key(b)))
                });
            }

            // The workspace's own as they were added, then the folders its
            // threads work in.
            let mut projects: Vec<PathBuf> = self.s().store.workspaces.iter().find(|w| Some(&w.id) == self.workspace.as_ref()).map(|w| w.projects.clone()).unwrap_or_default();
            for project in groups.keys().flatten() {
                if !projects.contains(project) {
                    projects.push(project.clone());
                }
            }
            // Not the ones removed from the list, whatever threads worked there.
            if let Some(ws) = self.s().store.workspaces.iter().find(|w| Some(&w.id) == self.workspace.as_ref()) {
                projects.retain(|p| !ws.removed(p));
            }
            let activity = |p: &PathBuf| {
                groups
                    .get(&Some(p.clone()))
                    .and_then(|entries| entries.first())
                    .map(Entry::updated)
                    .unwrap_or(0)
            };
            // Left as added unless asked otherwise, so a project stays put
            // while its threads run. The path breaks ties: without it the
            // list reorders on every hover.
            match shared.store.project_sort {
                crate::threads::ProjectSort::Added => {}
                crate::threads::ProjectSort::Name => projects.sort_by(|a, b| {
                    project_label(a).to_lowercase().cmp(&project_label(b).to_lowercase()).then_with(|| a.cmp(b))
                }),
                crate::threads::ProjectSort::Recent => projects.sort_by(|a, b| {
                    let rank = |p: &PathBuf| std::cmp::Reverse(activity(p).max(u64::from(shared.store.projects.contains(p))));
                    rank(a).cmp(&rank(b)).then_with(|| a.cmp(b))
                }),
            }
            if let ProjectSelection::Project(shown) = selection {
                projects.retain(|p| p == shown);
                if projects.is_empty() {
                    projects.push(shown.clone());
                }
            }
            let hidden_projects = if self.all_projects || *selection != ProjectSelection::All {
                0
            } else {
                projects.len().saturating_sub(5)
            };
            projects.truncate(projects.len() - hidden_projects);

            if projects.is_empty() {
                list = list.child(
                    div()
                        .px(layout::SIDEBAR_ROW_INSET)
                        .py_1()
                        .text_size(TEXT)
                        .text_color(theme.muted_foreground)
                        .child(t("Open a folder to start a project")),
                );
            }
            for project in &projects {
                let key = Some(project.clone());
                let entries: &[Entry] = groups.get(&key).map(Vec::as_slice).unwrap_or(&[]);
                let name: SharedString = project_label(project).into();
                let expanded = *selection != ProjectSelection::All || self.expanded_projects.contains(project);
                let current = self.project.as_ref() == Some(project) && tab != SidebarTab::Terminal;
                let live = entries.iter().any(|e| match e {
                    Entry::Thread(t) => self.s().running.contains(&t.id),
                });
                let count = entries.len();
                let path = project.clone();
                list = list.child(
                    div()
                        .id(SharedString::from(format!("project-{}", project.display())))
                        .group("project")
                        .mt(layout::SPACE_1)
                        .h(layout::SIDEBAR_NAV_ROW)
                        .flex_none()
                        .pl(layout::SIDEBAR_ROW_INSET)
                        .pr(layout::SPACE_2)
                        .flex()
                        .items_center()
                        .gap(layout::SPACE_2)
                        .rounded(layout::RADIUS)
                        .cursor_pointer()
                        .text_size(TEXT)
                        .when(current && self.active.is_none(), |this| this.bg(theme.list_active))
                        .hover(|this| this.bg(theme.list_hover))
                        .child(ProjectAvatar {
                            project: project.clone(),
                            name: name.clone(),
                            icon: self.project_icon(project),
                            size: None,
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_color(theme.foreground)
                                .font_weight(FontWeight::MEDIUM)
                                .child(name),
                        )
                        .when(live, |this| {
                            this.child(div().flex_none().size(px(6.)).rounded_full().bg(theme.success))
                        })
                        .child(
                            // The count, and over it on hover: the project's
                            // menu and a new thread in it.
                            div()
                                .relative()
                                .w(layout::CONTROL * 2.)
                                .h(layout::CONTROL)
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_end()
                                .when(count > 0 && !expanded, |this| {
                                    this.child(
                                        div().id("project-thread-count")
                                            .w(layout::CONTROL)
                                            .text_center()
                                            .text_color(theme.muted_foreground)
                                            .group_hover("project", |this| this.invisible())
                                            .child(count.to_string()),
                                    )
                                })
                                .child(
                                    div().id("project-actions")
                                        .absolute().inset_0()
                                        .flex()
                                        .items_center()
                                        .justify_end()
                                        .invisible()
                                        .group_hover("project", |this| this.visible())
                                        .child(Self::project_actions(project, layout::CONTROL, true, cx)),
                                ),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.expanded_projects.insert(path.clone()) {
                                this.expanded_projects.remove(&path);
                            }
                            cx.notify();
                        }))
                        .context_menu(project_menu(cx.entity().downgrade(), project.clone())),
                );
                if expanded {
                    list = push_entries(self, list, key, entries, true, false, cx);
                }
            }
            if hidden_projects > 0 {
                list = list.child(
                    div()
                        .id("show-more-projects")
                        .h(layout::SIDEBAR_ROW)
                        .flex_none()
                        .px(layout::SIDEBAR_ROW_INSET)
                        .flex()
                        .items_center()
                        .text_size(TEXT)
                        .text_color(theme.muted_foreground)
                        .cursor_pointer()
                        .hover(|this| this.text_color(theme.foreground))
                        .child(tf("More projects ({n})", &[("n", hidden_projects.to_string())]))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.all_projects = true;
                            cx.notify();
                        })),
                );
            }
        }
        }
        }

        if show_chats {
            let chats_collapsed = unified && self.collapsed_sections.contains(&SidebarTab::Chats);
            list = list.child(
                section_header(self, "chats-section", "Chats", SidebarTab::Chats, section_count > 0, cx)
                    .id("chats-section-row")
                    .child(
                        icon_button("new-unprojected-thread", IconName::SquarePen)
                            .accessibility_label(t("New Thread"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.new_thread_in_project(None, window, cx);
                            }))
                            .app_tooltip(t("New Thread")),
                    ),
            );
            section_count += 1;
            if !chats_collapsed {
                let mut chats: Vec<_> = active_threads().filter(|thread| thread.project.is_none()).collect();
                chats.sort_by_key(|thread| (std::cmp::Reverse(thread.updated_at), thread.id));
                let chats: Vec<_> = chats.into_iter().map(Entry::Thread).collect();
                if chats.is_empty() {
                    list = list.child(div().px(layout::SIDEBAR_ROW_INSET).py_1().text_size(TEXT)
                        .text_color(theme.muted_foreground).child(t("No chats yet")));
                } else {
                    list = push_entries(self, list, None, &chats, false, false, cx);
                }
            }
        }

        if show_bots {
            // ---- Bots: their private chats and group chats.
            let bots_collapsed = unified && self.collapsed_sections.contains(&SidebarTab::Bots);
            list = self.render_bots_section(list, unified, bots_collapsed, section_count > 0, cx);
            section_count += 1;
        }

        if show_terminal
            && let Some(tw) = terminal_workspace {
                let terminal_collapsed = self.collapsed_sections.contains(&SidebarTab::Terminal);
                let tw_add = tw.clone();
                list = list.child(
                    section_header(self, "terminal-section", "Terminal", SidebarTab::Terminal, section_count > 0, cx)
                        .id("terminal-section-row")
                        .child(
                            icon_button("new-terminal-page", IconName::SquarePen)
                                .accessibility_label(t("New Page"))
                                .on_click(move |_, window, cx| {
                                    tw_add.update(cx, |tw, cx| tw.create_page(None, None, window, cx));
                                })
                                .app_tooltip(t("New Page")),
                        ),
                );
                if !terminal_collapsed {
                    let pages_el = tw.update(cx, |tw, cx| tw.render_embedded_pages(tab == SidebarTab::Terminal, cx));
                    list = list.child(pages_el);
                }
            }

        // ---- Archived threads: out of the lists above, kept until deleted.
        let mut archived: Vec<Entry> = shared
            .store
            .threads
            .iter()
            .filter(|t| {
                if !t.settled
                    || t.member_of.is_some()
                    || t.group.is_some()
                    || t.is_bot_space()
                    || !shared.is_visible_thread(t)
                    || !self.in_active_workspace(t)
                {
                    return false;
                }
                if t.project.is_some() {
                    show_projects && selection.includes(t.project.as_deref())
                } else {
                    show_chats
                }
            })
            .map(Entry::Thread)
            .collect();
        if !archived.is_empty() {
            archived.sort_by_key(|a| std::cmp::Reverse(a.updated()));
            list = list.child(
                div()
                    .id("archived")
                    .mt(layout::SPACE_4)
                    .mb(layout::SPACE_2)
                    .h(layout::SIDEBAR_ROW)
                    .flex_none()
                    .px(layout::SIDEBAR_ROW_INSET)
                    .flex()
                    .items_center()
                    .gap(layout::SPACE_1)
                    .text_size(TEXT)
                    .text_color(theme.muted_foreground)
                    .cursor_pointer()
                    .child(t("Archived"))
                    .when(!self.archived_expanded, |this| {
                        this.child(Icon::new(IconName::ChevronRight).size(ICON))
                    })
                    .child(div().flex_1())
                    .child(archived.len().to_string())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.archived_expanded = !this.archived_expanded;
                        cx.notify();
                    })),
            );
            if self.archived_expanded {
                list = push_entries(self, list, Some(PathBuf::from("archived:")), &archived, false, false, cx);
            }
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(list)
            .into_any_element()
    }

}
