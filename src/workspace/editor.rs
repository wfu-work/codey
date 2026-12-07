//! Editor tabs, file loading/saving, editor window lifecycle, and status bar.

use super::*;

impl Workspace {
    /// Open a file of `machine` (`None`: this one) in a tab.
    pub(super) fn open_file(&mut self, machine: Option<String>, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|tab| tab.path == path && tab.machine == machine) {
            self.activate_tab(ix, window, cx);
            return;
        }

        let (content, subscription) = match &machine {
            None => match load_text(&path) {
                Ok(text) => Self::editor_content(&path, text, window, cx),
                Err(message) => (TabContent::Message(message), None),
            },
            // It arrives from its device below.
            Some(_) => (TabContent::Message(t("Loading…").into()), None),
        };

        let ix = self.active_tab.map(|ix| ix + 1).unwrap_or(self.tabs.len());
        self.tabs.insert(
            ix,
            EditorTab {
                modified_at: if machine.is_none() { modified_at(&path) } else { None },
                machine: machine.clone(),
                path: path.clone(),
                content,
                dirty: false,
                _subscription: subscription,
            },
        );
        self.activate_tab(ix, window, cx);

        let Some(machine) = machine else { return };
        cx.spawn_in(window, async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn({
                    let (machine, path) = (machine.clone(), path.clone());
                    async move { load_remote_text(&machine, &path) }
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                // Closed meanwhile.
                let Some(ix) = this.tabs.iter().position(|tab| tab.path == path && tab.machine.as_ref() == Some(&machine)) else {
                    return;
                };
                let (content, subscription) = match loaded {
                    Ok(text) => Self::editor_content(&path, text, window, cx),
                    Err(message) => (TabContent::Message(message), None),
                };
                this.tabs[ix].content = content;
                this.tabs[ix]._subscription = subscription;
                if this.active_tab == Some(ix) {
                    this.activate_tab(ix, window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn activate_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else {
            return;
        };
        self.active_tab = Some(ix);
        let path = tab.path.clone();
        if let TabContent::Editor(editor) = &tab.content {
            editor.read(cx).focus_handle(cx).focus(window, cx);
        }
        self.file_tree
            .update(cx, |tree, cx| tree.select_path(&path, cx));
        cx.notify();
    }

    pub(super) fn close_tab_at(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        self.tabs.remove(ix);
        self.active_tab = match self.active_tab {
            _ if self.tabs.is_empty() => None,
            Some(active) if active > ix => Some(active - 1),
            Some(active) if active == ix => Some(ix.min(self.tabs.len() - 1)),
            other => other,
        };
        if let Some(active) = self.active_tab {
            self.activate_tab(active, window, cx);
        } else {
            self.focus_handle.focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn open_folder(&mut self, _: &OpenFolder, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(t("Open").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| this.set_root(Some(path), window, cx))
                .ok();
        })
        .detach();
    }

    pub(super) fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == Mode::Agent {
            self.surfaces.update(cx, |surfaces, cx| {
                surfaces.save_active(window, cx);
            });
            return;
        }
        let Some(tab) = self.active_tab.and_then(|ix| self.tabs.get_mut(ix)) else {
            return;
        };
        let TabContent::Editor(editor) = &tab.content else {
            return;
        };
        let text = editor.read(cx).value();
        let (machine, path) = (tab.machine.clone(), tab.path.clone());
        let Some(machine) = machine else {
            let saved = std::fs::write(&path, text.as_bytes()).map_err(|err| err.to_string());
            self.saved(None, path, saved, window, cx);
            return;
        };
        // Its device writes it; the tab stays dirty until that is done.
        cx.spawn_in(window, async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn({
                    let (machine, path) = (machine.clone(), path.clone());
                    async move { save_remote_text(&machine, &path, &text) }
                })
                .await;
            this.update_in(cx, |this, window, cx| this.saved(Some(machine), path, saved, window, cx)).ok();
        })
        .detach();
    }

    /// A save ended: the tab is clean, or the window says why not.
    pub(super) fn saved(&mut self, machine: Option<String>, path: PathBuf, result: Result<(), String>, window: &mut Window, cx: &mut Context<Self>) {
        match result {
            Ok(()) => {
                if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.path == path && tab.machine == machine) {
                    tab.dirty = false;
                    if machine.is_none() {
                        tab.modified_at = modified_at(&path);
                    }
                }
                self.surfaces.update(cx, |surfaces, cx| surfaces.refresh(window, cx));
            }
            Err(err) => {
                let message = tf("Failed to save {path}: {err}", &[("path", path.display().to_string()), ("err", err)]);
                let message: SharedString = message.into();
                window.push_notification(
                    Notification::new()
                        .with_type(NotificationType::Error)
                        .content(move |_, _, _| div().text_size(TEXT).child(message.clone()).into_any_element()),
                    cx,
                );
            }
        }
        cx.notify();
    }

    pub(super) fn is_terminal_mode(&self, cx: &App) -> bool {
        self.mode == Mode::Agent && self.agent_panel.read(cx).sidebar_tab() == SidebarTab::Terminal
    }

    pub(super) fn sync_terminal_workspace_context(&self, cx: &mut Context<Self>) {
        let (ws_id, machine) = {
            let panel = self.agent_panel.read(cx);
            (panel.active_workspace_id(), panel.workspace_machine())
        };
        let default_cwd = self.root.clone();
        self.terminal_workspace.update(cx, |tw, cx| {
            tw.sync_workspace_context(ws_id, machine, default_cwd, cx);
        });
    }

    pub(super) fn enter_terminal_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_terminal_workspace_context(cx);
        self.agent_panel
            .update(cx, |panel, cx| panel.set_sidebar_tab(SidebarTab::Terminal, cx));
        self.terminal_workspace
            .update(cx, |tw, cx| tw.activate(window, cx));
        self.sync_surfaces(window, cx);
        cx.notify();
    }

    pub(super) fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_terminal_mode(cx) {
            self.terminal_workspace
                .update(cx, |tw, cx| tw.close_focused_pane_or_tab(window, cx));
            return;
        }
        if self.mode == Mode::Agent {
            self.agent_panel.update(cx, |panel, cx| panel.close_tab(None, window, cx));
            return;
        }
        if let Some(ix) = self.active_tab {
            self.close_tab_at(ix, window, cx);
        }
    }

    pub(super) fn toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.show_sidebar = !self.show_sidebar;
        self.sync_chrome(cx);
        cx.notify();
    }

    /// Hand the header's left controls to the panel, which shows them when
    /// expanded over the conversation.
    pub(super) fn sync_chrome(&self, cx: &mut Context<Self>) {
        let navigation = (self.mode == Mode::Agent).then(|| {
            let panel = self.agent_panel.read(cx);
            (panel.can_navigate(false), panel.can_navigate(true))
        });
        let chrome = crate::surface_host::Chrome { sidebar_hidden: !self.show_sidebar, navigation };
        self.surfaces.update(cx, |surfaces, cx| surfaces.set_chrome(chrome, cx));
    }

    pub(super) fn toggle_git_panel(&mut self, _: &ToggleGitPanel, window: &mut Window, cx: &mut Context<Self>) {
        self.surfaces.update(cx, |surfaces, cx| surfaces.toggle("diff", window, cx));
    }

    pub(super) fn sync_agent_surface_location(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != Mode::Agent {
            return;
        }
        if self.is_terminal_mode(cx) {
            self.sync_surfaces(window, cx);
            return;
        }
        let (work_dir, remote, active_bot, active_remote_chat_thread, bot_chat) = {
            let panel = self.agent_panel.read(cx);
            (
                panel.work_dir(),
                panel.remote_location(),
                panel.active_bot().map(|b| b.id),
                panel.active_remote_chat_thread_id(),
                panel.active_chat_has_bots(),
            )
        };
        let mut sync = false;
        if remote != self.remote {
            self.remote = remote;
            sync = true;
        }
        if active_bot != self.active_bot || bot_chat != self.active_bot_chat {
            self.active_bot = active_bot;
            self.active_bot_chat = bot_chat;
            self.overview_model_picker = false;
            self.overview_access_picker = false;
            sync = true;
        }
        if active_remote_chat_thread != self.active_remote_chat_thread {
            self.active_remote_chat_thread = active_remote_chat_thread;
            sync = true;
        }
        if work_dir != self.work_dir {
            self.set_work_dir(work_dir, window, cx);
        } else if sync {
            self.sync_surfaces(window, cx);
        }
    }

    pub(super) fn toggle_terminal(&mut self, _: &ToggleTerminal, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_agent_surface_location(window, cx);
        self.surfaces.update(cx, |surfaces, cx| surfaces.toggle("terminal", window, cx));
    }

    pub(super) fn open_surface(&mut self, _: &OpenSurface, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_agent_surface_location(window, cx);
        self.surfaces.update(cx, |surfaces, cx| surfaces.show_launcher(window, cx));
    }

    pub(super) fn refresh_project(&mut self, _: &RefreshProject, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(root) = &self.root {
            cx.remove_asset::<crate::project_avatar::ProjectLogo>(root);
        }
        self.file_tree.update(cx, |tree, cx| tree.refresh(cx));
        self.surfaces.update(cx, |surfaces, cx| surfaces.refresh(window, cx));
        cx.notify();
    }

    pub(super) fn relative_path(&self, path: &Path) -> String {
        self.root
            .as_ref()
            .and_then(|root| path.strip_prefix(root).ok())
            .unwrap_or(path)
            .display()
            .to_string()
    }

    pub(super) fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        div()
            .id("tab-bar")
            .h(px(34.))
            .flex_none()
            .flex()
            .overflow_x_scroll()
            .bg(theme.tab_bar)
            .border_b_1()
            .border_color(theme.border)
            .children(self.tabs.iter().enumerate().map(|(ix, tab)| {
                let active = self.active_tab == Some(ix);
                let name: SharedString = tab
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
                    .into();
                let status = self.git.statuses.get(&tab.path).copied().filter(|_| tab.machine.is_none());
                div()
                    .id(ix)
                    .group("tab")
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .h_full()
                    .pl_3()
                    .pr_1()
                    .text_size(TEXT)
                    .border_r_1()
                    .border_color(theme.border)
                    .cursor_pointer()
                    .when(active, |this| {
                        this.bg(theme.background).text_color(theme.foreground)
                    })
                    .when(!active, |this| this.text_color(theme.muted_foreground))
                    .child(
                        div()
                            .when_some(status, |this, status| {
                                this.text_color(match status {
                                    git::FileStatus::Untracked | git::FileStatus::Added => {
                                        theme.success
                                    }
                                    git::FileStatus::Deleted | git::FileStatus::Conflicted => {
                                        theme.danger
                                    }
                                    _ => theme.warning,
                                })
                            })
                            .child(name),
                    )
                    .child(
                        div()
                            .size(rems(1.5))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_sm()
                            .hover(|this| this.bg(theme.list_hover))
                            .map(|this| {
                                if tab.dirty {
                                    this.child(div().size(px(8.)).rounded_full().bg(theme.foreground.opacity(0.7)))
                                } else {
                                    this.child(
                                        Icon::new(IconName::X)
                                            .size(ICON)
                                            .text_color(theme.muted_foreground),
                                    )
                                    .invisible()
                                    .when(active, |this| this.visible())
                                    .group_hover("tab", |this| this.visible())
                                }
                            })
                            .id(("close-tab", ix))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_tab_at(ix, window, cx);
                            })),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.activate_tab(ix, window, cx)
                    }))
            }))
    }

    pub(super) fn render_editor_area(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let Some(tab) = self.active_tab.and_then(|ix| self.tabs.get(ix)) else {
            return self.render_welcome(cx).into_any_element();
        };

        let body = match &tab.content {
            TabContent::Editor(editor) => div()
                .flex_1()
                .min_h_0()
                .child(
                    Editor::new(editor)
                        .bordered(false)
                        .appearance(false)
                        .h_full(),
                )
                .into_any_element(),
            TabContent::Message(message) => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.muted_foreground)
                .child(message.clone())
                .into_any_element(),
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .child(self.render_tab_bar(cx))
            .child(
                div()
                    .h(px(24.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .px_3()
                    .text_size(TEXT)
                    .text_color(theme.muted_foreground)
                    .child(self.relative_path(&tab.path).replace('/', " › ")),
            )
            .child(body)
            .into_any_element()
    }

    pub(super) fn render_welcome(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let shortcut = |keys: &'static str, label: &'static str| {
            div()
                .flex()
                .justify_between()
                .w(px(280.))
                .text_size(TEXT)
                .child(div().text_color(theme.muted_foreground).child(t(label)))
                .child(div().text_color(theme.foreground).child(keys))
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .bg(theme.background)
            .child(
                div()
                    .text_size(TEXT)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child("Codey"),
            )
            .when(self.root.is_none(), |this| {
                this.child(
                    Button::new("open-folder")
                        .primary()
                        .app_label(t("Open Folder…"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_folder(&OpenFolder, window, cx)
                        })),
                )
            })
            .child(
                div()
                    .mt_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(shortcut("⌘O", "Open Folder"))
                    .child(shortcut("⌘S", "Save"))
                    .child(shortcut("⌘B", "Toggle Sidebar"))
                    .child(shortcut("⌘⇧G", "Toggle Git Changes"))
                    .child(shortcut("⌘J / ⌃`", "Toggle Terminal")),
            )
    }

    pub(super) fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let active = self.active_tab.and_then(|ix| self.tabs.get(ix));
        let cursor = active.and_then(|tab| match &tab.content {
            TabContent::Editor(editor) => {
                let position = editor.read(cx).cursor_position();
                Some(tf("Ln {line}, Col {col}", &[("line", (position.line + 1).to_string()), ("col", (position.character + 1).to_string())]))
            }
            TabContent::Message(_) => None,
        });
        let language = active.map(|tab| language_for(&tab.path));

        div()
            .h(px(26.))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px_2()
            .text_size(TEXT)
            .bg(theme.title_bar)
            .border_t_1()
            .border_color(theme.border)
            .text_color(theme.muted_foreground)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .when_some(self.git.branch.clone(), |this, branch| {
                        this.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(Icon::new(IconName::GitBranch).size(ICON))
                                .child(branch),
                        )
                    })
                    .when(!self.git.statuses.is_empty(), |this| {
                        this.child(tf("{n} changed", &[("n", self.git.statuses.len().to_string())]))
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .when_some(cursor, |this, cursor| this.child(cursor))
                    .when_some(language, |this, language| this.child(language)),
            )
    }

}


impl Workspace {
    /// Open a file in the editor: here in an editor window, or in the main
    /// window's editor window.
    pub(super) fn show_file(&mut self, machine: Option<String>, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        match self.mode {
            Mode::Editor => self.open_file(machine, path, window, cx),
            Mode::Agent => {
                if let Some((handle, editor)) = self.ensure_editor_window(window, cx) {
                    let _ = handle.update(cx, |_, window, cx| {
                        editor.update(cx, |editor, cx| editor.open_file(machine, path, window, cx))
                    });
                }
            }
        }
    }

    /// Bring up this project's editor window, opening it when there is none.
    pub(super) fn ensure_editor_window(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<(AnyWindowHandle, Entity<Workspace>)> {
        self.show_editor_window(None, self.root.clone(), false, window, cx)
    }

    pub(super) fn show_editor_window(
        &mut self,
        machine: Option<String>,
        root: Option<PathBuf>,
        exact_project: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<(AnyWindowHandle, Entity<Workspace>)> {
        if let Some((handle, editor)) = &self.editor_window
            && let Some(editor) = editor.upgrade()
        {
            let handle = *handle;
            let editor_state = editor.read(cx);
            let same_location = editor_state.conversation_location() == (machine.clone(), root.clone());
            let dirty = editor_state.tabs.iter().any(|tab| tab.dirty);
            if same_location || !dirty || !exact_project {
                let shown = handle.update(cx, |_, window, cx| {
                    window.activate_window();
                    if !same_location && !dirty {
                        editor.update(cx, |editor, cx| {
                            editor.set_location(machine.clone(), root.clone(), window, cx);
                        });
                    }
                });
                if shown.is_ok() {
                    return Some((handle, editor));
                }
            }
        }

        self.open_editor_window(machine, root, window, cx)
    }

    pub(super) fn open_editor_window(
        &mut self,
        machine: Option<String>,
        root: Option<PathBuf>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<(AnyWindowHandle, Entity<Workspace>)> {
        let main = (window.window_handle(), cx.entity().downgrade());
        let agent_panel = self.agent_panel.clone();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(size(px(1280.), px(820.)), cx)),
            window_min_size: Some(minimum_window_size()),
            titlebar: Some(TitlebarOptions {
                title: Some(t("Codey Editor").into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(14.), px(13.))),
            }),
            window_decorations: window_decorations(),
            ..Default::default()
        };
        let (handle, editor) = gpui_kit::open_window(options, cx, move |window, cx| {
            crate::style::apply(window, cx);
            cx.new(|cx| Workspace::new_editor(machine, root, main, agent_panel, window, cx))
        })
        .ok()?;
        self.editor_window = Some((handle, editor.downgrade()));
        Some((handle, editor))
    }

    /// ⌘E: from the main window, its editor window; from an editor window, back to the main one.
    pub(super) fn open_editor(&mut self, _: &OpenEditor, window: &mut Window, cx: &mut Context<Self>) {
        match self.mode {
            Mode::Agent => {
                self.ensure_editor_window(window, cx);
            }
            Mode::Editor => self.with_main_window(cx, |_, _, _| {}),
        }
    }

    /// Activate the main window and run `f` on it, from an editor window.
    pub(super) fn with_main_window(
        &self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        let Some((handle, main)) = self.main_window.clone() else { return };
        let Some(main) = main.upgrade() else { return };
        let _ = handle.update(cx, |_, window, cx| {
            window.activate_window();
            main.update(cx, |main, cx| f(main, window, cx));
        });
    }

}
