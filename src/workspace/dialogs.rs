//! Settings, Usage, and Search Palette modal launchers.

use super::*;

impl Workspace {
    pub(super) fn open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        let machine = self.agent_panel.read(cx).workspace_machine();
        self.settings.update(cx, |settings, cx| settings.reset_device_filters(machine, cx));
        self.open_settings_view(window, cx);
    }

    pub(super) fn open_settings_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            window.close_dialog(cx);
        }
        if self.overview_open {
            self.set_overview_open(false, cx);
        }
        if !self.settings_open {
            self.settings_epoch = self.settings_epoch.wrapping_add(1);
        }
        self.settings_open = true;
        cx.notify();
    }

    pub(super) fn close_settings(&mut self, cx: &mut Context<Self>) {
        if !self.settings_open {
            return;
        }
        self.settings_open = false;
        self.settings.update(cx, |settings, cx| settings.stop_recording(cx));
        cx.notify();
    }

    pub(super) fn open_usage(&mut self, _: &OpenUsage, window: &mut Window, cx: &mut Context<Self>) {
        let usage = self.usage_panel.clone();
        usage.update(cx, |panel, cx| panel.refresh(false, cx));
        window.open_dialog(cx, move |dialog, window, _| {
            let top = ((window.viewport_size().height - px(crate::usage_panel::HEIGHT)) / 2.).max(px(24.));
            dialog
                .w(px(crate::usage_panel::WIDTH))
                .margin_top(top)
                .p_0()
                .bg(gpui_kit::transparent_black())
                .border_0()
                .on_ok(|_, _, _| false)
                .close_button(false)
                .child(usage.clone())
        });
    }

    /// Open the search palette, or close it when it is already open.
    pub(super) fn search(&mut self, _: &Search, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            window.close_dialog(cx);
            return;
        }
        let command = |label: &'static str, icon: IconName, action: Box<dyn Action>| search_palette::Item {
            icon,
            label: t(label).into(),
            agent: None,
            detail: None,
            shortcut: Kbd::binding_for_action(action.as_ref(), Some("Workspace"), window),
            target: Target::Action(action),
            updated_at: 0,
        };
        let quick_action = |label, icon, target| search_palette::Item {
            label,
            icon,
            agent: None,
            detail: None,
            shortcut: None,
            target,
            updated_at: 0,
        };
        let panel = self.agent_panel.read(cx);
        let mut commands = Vec::new();
        if let Some(project) = panel.draft_project() {
            let mut current = command("New Thread", IconName::SquarePen, Box::new(NewThread));
            current.label = tf("New thread in {project}", &[("project", crate::threads::project_label(&project))]);
            commands.push(current);
        }
        commands.extend([
            quick_action(t("New thread in another project…").into(), IconName::SquarePen, Target::ChooseThreadProject),
            quick_action(t("New thread without a project").into(), IconName::MessageSquare, Target::NewThreadInProject(None)),
            quick_action(t("New project").into(), IconName::FolderPlus, Target::NewProject),
            command("Usage…", IconName::ChartArea, Box::new(OpenUsage)),
            command("Settings…", IconName::Settings, Box::new(OpenSettings)),
        ]);
        let quick_count = commands.len();
        let in_terminal = self.is_terminal_mode(cx);
        if in_terminal {
            let term_cmd = |label: &'static str, icon: IconName, action: Box<dyn Action>| search_palette::Item {
                icon,
                label: t(label).into(),
                agent: None,
                detail: None,
                shortcut: Kbd::binding_for_action(action.as_ref(), Some("TerminalWorkspace"), window),
                target: Target::Action(action),
                updated_at: 0,
            };
            commands.extend([
                term_cmd("New Page", IconName::Plus, Box::new(NewTerminalPage)),
                term_cmd("Split Right", IconName::Columns2, Box::new(SplitPaneRight)),
                term_cmd("Split Down", IconName::Rows2, Box::new(SplitPaneDown)),
                term_cmd("Toggle Zoom Pane", IconName::Maximize, Box::new(ToggleZoomPane)),
                term_cmd("Equalize Panes", IconName::LayoutGrid, Box::new(EqualizePanes)),
            ]);
        } else {
            commands.push(quick_action(
                t("Switch to Terminal").into(),
                IconName::SquareTerminal,
                Target::OpenTerminalMode,
            ));
        }
        commands.extend([
            quick_action(t("Change theme").into(), IconName::Palette, Target::ChangeTheme),
            command("Open Folder…", IconName::FolderOpen, Box::new(OpenFolder)),
            command("Open Editor Window", IconName::Code, Box::new(OpenEditor)),
            command("Toggle Sidebar", IconName::PanelLeft, Box::new(ToggleSidebar)),
            command("Toggle Terminal", IconName::SquareTerminal, Box::new(ToggleTerminal)),
            command("Toggle Git Changes", IconName::GitCompare, Box::new(ToggleGitPanel)),
            command("Open a Surface…", IconName::PanelRight, Box::new(OpenSurface)),
            command("Save", IconName::Save, Box::new(Save)),
            command("Close Tab", IconName::X, Box::new(CloseTab)),
            command("Refresh", IconName::RefreshCw, Box::new(RefreshProject)),
        ]);
        let threads = panel.threads();
        let local_device = crate::remote::this_name();
        let others = threads
            .iter()
            // A bot's work in a chat is opened from the chat.
            .filter(|thread| thread.member_of.is_none() && !thread.is_group_chat() && panel.is_visible_thread(thread))
            .map(|thread| {
                let device = match thread.machine.as_deref() {
                    Some(id) => panel.machine_name(id, thread.machine_name.as_deref()),
                    None => local_device.clone(),
                };
                let project = thread.project.as_ref().map(|path| crate::threads::project_label(path));
                let mode = project.as_ref().map(|_| {
                    t(if thread.worktree.is_some() { "Worktree" } else { "Current folder" }).to_string()
                });
                let mut context = vec![device, project.unwrap_or_else(|| t("Chats only").into())];
                context.extend(mode);
                context.extend(panel.thread_branch(thread));
                search_palette::thread_item(thread, context.join(" · "))
            })
            .chain(panel.recent_projects().iter().map(|path| search_palette::project_item(path)))
            .chain(
                self.terminal_workspace
                    .read(cx)
                    .all_pages()
                    .into_iter()
                    .map(|(id, name, cwd)| search_palette::terminal_page_item(id, name, cwd)),
            )
            .collect();
        drop(threads);

        let palette = cx.new(|cx| SearchPalette::new(commands, Some(quick_count), others, window, cx));
        self.show_search_palette(palette, window, cx);
    }

    pub(super) fn show_search_palette(
        &mut self,
        palette: Entity<SearchPalette>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self._palette = Some(cx.subscribe_in(&palette, window, Self::on_palette_event));
        // Where a full-height palette's top would sit when centred.
        let height = window.viewport_size().height;
        let top = (height - (height * 0.7).min(px(search_palette::MAX_HEIGHT))) / 2.;
        let content = palette.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .w(px(search_palette::WIDTH))
                .margin_top(top)
                .p_0()
                .close_button(false)
                .on_ok(|_, _, _| false)
                .child(content.clone())
        });
        // The dialog takes focus as it opens; hand it to the search box after.
        window.defer(cx, move |window, cx| palette.update(cx, |palette, cx| palette.focus(window, cx)));
    }

    pub(super) fn on_palette_event(
        &mut self,
        palette: &Entity<SearchPalette>,
        event: &SearchPaletteEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Close first: an action may open a dialog of its own.
        window.close_dialog(cx);
        self._palette = None;
        let SearchPaletteEvent::Pick(target) = event else {
            if let Some(previous) = palette.read(cx).previous() {
                self.show_search_palette(previous, window, cx);
            }
            return;
        };
        match target.clone() {
            Target::Action(action) => {
                self.focus_handle.focus(window, cx);
                window.dispatch_action(action, cx);
            }
            Target::ChooseThreadProject => {
                let panel = self.agent_panel.read(cx);
                let current = panel.draft_project();
                let options = panel
                    .device_projects()
                    .into_iter()
                    .filter(|path| Some(path) != current.as_ref())
                    .map(|path| {
                        let mut item = search_palette::project_item(&path);
                        item.target = Target::NewThreadInProject(Some(path));
                        item
                    })
                    .collect();
                let new_project = search_palette::Item {
                    icon: IconName::FolderPlus,
                    agent: None,
                    label: t("New project").into(),
                    detail: None,
                    shortcut: None,
                    target: Target::NewProject,
                    updated_at: 0,
                };
                let picker = cx.new(|cx| {
                    SearchPalette::new(vec![new_project], None, options, window, cx)
                        .with_previous(palette.clone())
                });
                self.show_search_palette(picker, window, cx);
            }
            Target::NewThreadInProject(project) => {
                self.close_settings(cx);
                match self.mode {
                    Mode::Agent => self.agent_panel.update(cx, |panel, cx| {
                        panel.new_thread_in_project(project, window, cx);
                    }),
                    Mode::Editor => self.with_main_window(cx, move |main, window, cx| {
                        main.agent_panel.update(cx, |panel, cx| panel.new_thread_in_project(project, window, cx));
                    }),
                }
            }
            Target::NewProject => {
                self.close_settings(cx);
                match self.mode {
                    Mode::Agent => self.agent_panel.update(cx, |panel, cx| panel.open_project_dialog(None, window, cx)),
                    Mode::Editor => self.with_main_window(cx, |main, window, cx| {
                        main.agent_panel.update(cx, |panel, cx| panel.open_project_dialog(None, window, cx));
                    }),
                }
            }
            Target::ChangeTheme => {
                self.settings.update(cx, |settings, cx| settings.show_appearance(cx));
                self.open_settings_view(window, cx);
            }
            Target::Thread(id) => {
                self.close_settings(cx);
                match self.mode {
                    Mode::Agent => self
                        .agent_panel
                        .update(cx, |panel, cx| panel.select_thread(id, window, cx)),
                    Mode::Editor => self.with_main_window(cx, move |main, window, cx| {
                        main.agent_panel
                            .update(cx, |panel, cx| panel.select_thread(id, window, cx));
                    }),
                }
            }
            Target::Project(path) => {
                self.close_settings(cx);
                if self.root.as_ref() != Some(&path) {
                    self.set_root(Some(path), window, cx);
                }
            }
            Target::OpenTerminalMode => {
                self.close_settings(cx);
                self.enter_terminal_mode(window, cx);
            }
            Target::TerminalPage(page_id) => {
                self.close_settings(cx);
                self.enter_terminal_mode(window, cx);
                self.terminal_workspace
                    .update(cx, |tw, cx| tw.select_page(&page_id, window, cx));
            }
        }
        cx.notify();
    }

    /// ⌘T: a new tab (terminal tab in Terminal mode, chat tab in Agent mode,
    /// surfaces launcher in an editor window).
    pub(super) fn new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        self.close_settings(cx);
        if self.is_terminal_mode(cx) {
            self.terminal_workspace.update(cx, |tw, cx| tw.new_tab(window, cx));
            return;
        }
        match self.mode {
            Mode::Agent => self.agent_panel.update(cx, |panel, cx| panel.new_tab(window, cx)),
            Mode::Editor => self.open_surface(&OpenSurface, window, cx),
        }
    }

    /// Run `f` on the agent panel's tabs, in the main window only.
    pub(super) fn with_tabs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut AgentPanel, &mut Window, &mut Context<AgentPanel>),
    ) {
        if self.mode == Mode::Agent {
            self.agent_panel.update(cx, |panel, cx| f(panel, window, cx));
        }
    }

    pub(super) fn new_thread(&mut self, _: &NewThread, window: &mut Window, cx: &mut Context<Self>) {
        self.close_settings(cx);
        if self.is_terminal_mode(cx) {
            self.terminal_workspace
                .update(cx, |tw, cx| tw.create_page(None, None, window, cx));
            cx.notify();
            return;
        }
        match self.mode {
            Mode::Agent => self
                .agent_panel
                .update(cx, |panel, cx| panel.new_thread(window, cx)),
            Mode::Editor => self.with_main_window(cx, |main, window, cx| {
                main.agent_panel
                    .update(cx, |panel, cx| panel.new_thread(window, cx));
            }),
        }
        cx.notify();
    }

    /// An empty stretch of title bar that drags the window.
    pub(super) fn drag_region(id: &'static str) -> impl IntoElement {
        div()
            .id(id)
            .flex_1()
            .h_full()
            // Windows moves the window itself, and maximizes it on a double
            // click, from wherever the window says its caption is; it keeps
            // a strip to hold however many tabs crowd the bar.
            .when(cfg!(target_os = "windows"), |this| {
                this.min_w(px(32.)).window_control_area(WindowControlArea::Drag)
            })
            .on_mouse_down(MouseButton::Left, |event, window, _| {
                if event.click_count == 2 {
                    if cfg!(target_os = "linux") {
                        window.zoom_window();
                    } else {
                        window.titlebar_double_click();
                    }
                } else {
                    window.start_window_move();
                }
            })
    }

}
