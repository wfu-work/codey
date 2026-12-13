//! Local/remote agent management, agent editor, and connection testing.

use super::*;

impl Settings {
    pub(super) fn open_agent_editor(&mut self, agent: &str, name: &str, detected: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let device = self.agent_device.clone();
        let placeholder = "/path/to/agent".to_string();
        let (command, custom_command, env, args_vec, editable, builtin, loading) = if device.is_none() {
            // The executable in use: the one chosen here, else the one found.
            let custom = crate::agl_bridge::agent_command(agent);
            let custom_command = custom.is_some();
            let command = custom.or_else(|| detected.clone()).unwrap_or_default();
            let env = crate::agl_bridge::agent_env(agent);
            let args_vec = self
                .agent_panel
                .upgrade()
                .map(|panel| panel.read(cx).agent_args(agent))
                .unwrap_or_default();
            let editable = crate::agl_bridge::agent_command_editable(agent);
            let builtin = crate::agl_bridge::builtin_agent_ids().contains(agent);
            (command, custom_command, env, args_vec, editable, builtin, false)
        } else {
            let command = detected.clone().unwrap_or_default();
            let editable = crate::agl_bridge::agent_command_editable(agent);
            let builtin = crate::agl_bridge::builtin_agent_ids().contains(agent);
            (command, false, Vec::new(), Vec::new(), editable, builtin, true)
        };
        let env_text_str = env_text(&env);
        let args_text = args_vec.join("\n");
        let path = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(placeholder);
            input.set_value(command.clone(), window, cx);
            input
        });
        let args_input = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx).auto_grow(3, 8).placeholder("--flag\nvalue");
            input.set_value(args_text, window, cx);
            input
        });
        let env_input = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx).auto_grow(3, 8).placeholder("ANTHROPIC_BASE_URL=https://…\nMY_API_KEY");
            input.set_value(env_text_str, window, cx);
            input
        });
        let name_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_value(name.to_string(), window, cx);
            input
        });
        self.agent_editor = Some(AgentEditor {
            device: device.clone(),
            id: agent.to_string(),
            source: None,
            new_protocol: None,
            name: name_input,
            original_name: name.to_string(),
            path,
            args: args_input,
            env: env_input,
            original_command: command,
            custom_command,
            original_env: env,
            original_args: args_vec,
            editable,
            builtin,
            loading,
            icon: IconChoice::Keep,
            error: None,
            saving: false,
            confirm_delete: false,
        });
        if loading {
            let agent_id = agent.to_string();
            let fetch_device = device.clone();
            let detected_fallback = detected;
            let load = crate::agl_bridge::agent_config_on(fetch_device.clone(), agent_id.clone());
            cx.spawn_in(window, async move |this, cx| {
                let result = load.await;
                this.update_in(cx, |this, window, cx| {
                    let Some(editor) = &mut this.agent_editor else { return };
                    if editor.id != agent_id || editor.device != fetch_device || editor.is_draft() {
                        return;
                    }
                    editor.loading = false;
                    match result {
                        Ok(cfg) => {
                            let cmd = cfg.command.or(detected_fallback).unwrap_or_default();
                            editor.custom_command = cfg.custom_command;
                            editor.original_command = cmd.clone();
                            editor.original_env = cfg.env.clone();
                            editor.original_args = cfg.args.clone();
                            editor.editable = cfg.editable;
                            editor.builtin = cfg.builtin;
                            let args_str = cfg.args.join("\n");
                            let env_str = env_text(&cfg.env);
                            editor.path.update(cx, |input, cx| input.set_value(cmd, window, cx));
                            editor.args.update(cx, |input, cx| input.set_value(args_str, window, cx));
                            editor.env.update(cx, |input, cx| input.set_value(env_str, window, cx));
                        }
                        Err(err) => {
                            let msg = format!("{err:#}");
                            editor.error = Some(if msg.contains("unknown method") || msg.contains("unknown service") {
                                t("Update Codey on that device to edit its agents.").to_string()
                            } else {
                                msg
                            });
                        }
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }

    pub(super) fn add_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = crate::ids::new(crate::ids::AGENT);
        let device = self.agent_device.clone();
        let path = cx.new(|cx| InputState::new(window, cx).placeholder("/path/to/agent".to_string()));
        let args = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 8).placeholder("--flag\nvalue"));
        let env = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 8).placeholder("ANTHROPIC_BASE_URL=https://…\nMY_API_KEY"));
        let name = cx.new(|cx| InputState::new(window, cx));
        name.update(cx, |input, cx| input.focus(window, cx));
        self.agent_editor = Some(AgentEditor {
            device,
            id,
            source: None,
            new_protocol: Some(agl::agents::Protocol::Acp),
            name,
            original_name: String::new(),
            path,
            args,
            env,
            original_command: String::new(),
            custom_command: false,
            original_env: Vec::new(),
            original_args: Vec::new(),
            editable: true,
            builtin: false,
            loading: false,
            icon: IconChoice::Keep,
            error: None,
            saving: false,
            confirm_delete: false,
        });
        cx.notify();
    }

    pub(super) fn duplicate_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.agent_editor else { return };
        if editor.saving || editor.source.is_some() {
            return;
        }
        let source = editor.id.clone();
        // What it copies is noted when it is saved, not in its id.
        editor.id = crate::ids::new(crate::ids::AGENT);
        editor.source = Some(source.clone());
        let title = tf("{name} (copy)", &[("name", editor.name.read(cx).value().trim().to_string())]);
        editor.name.update(cx, |input, cx| {
            input.set_value(title, window, cx);
            input.focus(window, cx);
        });
        // Keep the variable names visible without activating any source credentials.
        let template = editor.env.read(cx).value().lines().filter_map(|line| {
            let line = line.trim().strip_prefix("export ").unwrap_or(line.trim());
            let key = line.split('=').next()?.trim();
            (!key.is_empty() && !key.starts_with('#')).then(|| format!("# {key}="))
        }).collect::<Vec<_>>().join("\n");
        editor.env.update(cx, |input, cx| input.set_value(template, window, cx));
        if matches!(editor.icon, IconChoice::Keep)
            && let Some(path) = crate::agent_icons::custom_icon(&source) {
                editor.icon = IconChoice::Picked(path);
            }
        editor.error = None;
        cx.notify();
    }

    pub(super) fn pick_agent_icon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t("Choose picture").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().find(|p| crate::threads::is_image_path(p)) else { return };
            this.update(cx, |this, cx| {
                if let Some(editor) = &mut this.agent_editor {
                    editor.icon = IconChoice::Picked(path);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Save the open agent's icon, arguments and executable; agents are
    /// then detected again, so the list shows the executable in use.
    pub(super) fn save_agent(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.agent_editor else { return };
        if editor.loading || editor.saving {
            return;
        }
        let device = editor.device.clone();
        let id = editor.id.clone();
        let source = editor.source.clone();
        let new_protocol = editor.new_protocol;
        let name = editor.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            editor.error = Some(t("Enter an agent name.").into());
            cx.notify();
            return;
        }
        let command = editor.path.read(cx).value().trim().to_string();
        if new_protocol.is_some() && command.is_empty() {
            editor.error = Some(t("Enter an executable path or command.").into());
            cx.notify();
            return;
        }
        let args: Vec<String> = editor
            .args
            .read(cx)
            .value()
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        let env = match parse_env(&editor.env.read(cx).value()) {
            Ok(env) => env,
            Err(err) => {
                editor.error = Some(err);
                cx.notify();
                return;
            }
        };
        let icon = std::mem::replace(&mut editor.icon, IconChoice::Keep);
        let icon_result = match &icon {
            IconChoice::Keep => Ok(()),
            IconChoice::Picked(path) => crate::agent_icons::set_custom_icon(&id, Some(path)),
            IconChoice::Reset => crate::agent_icons::set_custom_icon(&id, None),
        };
        if let Err(err) = icon_result {
            editor.error = Some(tf("Cannot use this picture: {err}", &[("err", err.to_string())]));
            cx.notify();
            return;
        }
        let created = source.is_some() || new_protocol.is_some();
        let command_changed = command != editor.original_command;
        let env_changed = env != editor.original_env;
        let args_changed = args != editor.original_args;
        let launch_changed = created || command_changed || env_changed || name != editor.original_name;
        if device.is_none() && !launch_changed {
            if let Some(panel) = self.agent_panel.upgrade() {
                panel.update(cx, |panel, cx| panel.set_agent_args(&id, args, cx));
            }
            self.agent_editor = None;
            self.agent_tests.remove(&id);
            cx.refresh_windows();
            cx.notify();
            return;
        }
        if device.is_some() && !launch_changed && !args_changed {
            self.agent_editor = None;
            self.agent_tests.remove(&id);
            cx.refresh_windows();
            cx.notify();
            return;
        }
        editor.saving = true;
        editor.error = None;
        // An executable found on the PATH and left alone stays looked up.
        let command = (created || command_changed || editor.custom_command).then_some(command);
        let save = crate::agl_bridge::set_agent_launch_on(
            device.clone(),
            id.clone(),
            source,
            new_protocol,
            name,
            command,
            env,
            args.clone(),
            launch_changed,
        );
        cx.spawn(async move |this, cx| {
            let result = save.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.agent_editor = None;
                        this.agent_tests.remove(&id);
                        if let Some(panel) = this.agent_panel.upgrade() {
                            panel.update(cx, |panel, cx| {
                                if device.is_none() {
                                    panel.set_agent_args(&id, args, cx);
                                }
                                if created {
                                    panel.set_agent_enabled_on(device.as_deref(), &id, true, cx);
                                }
                                match device.clone() {
                                    None => panel.redetect_local_agents(cx),
                                    Some(machine) => panel.load_device_agents(machine, true, cx),
                                }
                            });
                        }
                    }
                    Err(err) => {
                        if let Some(editor) = &mut this.agent_editor {
                            editor.saving = false;
                            let msg = format!("{err:#}");
                            editor.error = Some(if msg.contains("unknown method") || msg.contains("unknown service") {
                                t("Update Codey on that device to edit its agents.").to_string()
                            } else {
                                msg
                            });
                        }
                    }
                }
                cx.refresh_windows();
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub(super) fn delete_agent(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.agent_editor else { return };
        if editor.loading || editor.saving || !editor.confirm_delete || editor.is_draft() {
            return;
        }
        let device = editor.device.clone();
        let id = editor.id.clone();
        editor.saving = true;
        editor.error = None;
        let delete = crate::agl_bridge::delete_agent_on(device.clone(), id.clone());
        cx.spawn(async move |this, cx| {
            let result = delete.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.agent_editor = None;
                        this.agent_tests.remove(&id);
                        if let Some(panel) = this.agent_panel.upgrade() {
                            panel.update(cx, |panel, cx| {
                                if device.is_none() {
                                    panel.set_agent_args(&id, Vec::new(), cx);
                                }
                                panel.set_agent_enabled_on(device.as_deref(), &id, false, cx);
                                match device.clone() {
                                    None => panel.redetect_local_agents(cx),
                                    Some(machine) => panel.load_device_agents(machine, true, cx),
                                }
                            });
                        }
                    }
                    Err(err) => {
                        if let Some(editor) = &mut this.agent_editor {
                            editor.saving = false;
                            editor.error = Some(format!("{err:#}"));
                        }
                    }
                }
                cx.notify();
            }).ok();
        }).detach();
        cx.notify();
    }

    /// Send the agent one short prompt, the way a thread would, and time it.
    pub(super) fn test_agent(&mut self, agent: String, cx: &mut Context<Self>) {
        let device = self.agent_device.clone();
        // The arguments being edited, saved or not; the executable must be
        // saved first (agl reads it from its own configuration).
        let args = match &self.agent_editor {
            Some(editor) if editor.id == agent => editor
                .args
                .read(cx)
                .value()
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect(),
            _ if device.is_none() => self.agent_panel.upgrade().map(|p| p.read(cx).agent_args(&agent)).unwrap_or_default(),
            _ => Vec::new(),
        };
        self.agent_tests.insert(agent.clone(), AgentTest::Running);
        let test = crate::agl_bridge::test_agent_on(device.clone(), agent.clone(), args);
        cx.spawn(async move |this, cx| {
            let result = test.await;
            this.update(cx, |this, cx| {
                if this.agent_device != device {
                    return;
                }
                this.agent_tests.insert(
                    agent,
                    match result {
                        Ok(took) => AgentTest::Passed(took),
                        Err(err) => AgentTest::Failed(format!("{err:#}")),
                    },
                );
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Run agl's command for `agent` in a terminal under its row, then look
    /// at the target machine's agents again.
    pub(super) fn run_agent_operation(&mut self, agent: String, kind: AgentOperationKind, command: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent_operation.as_ref().is_some_and(|operation| !operation.finished) {
            return;
        }
        let device = self.agent_device.clone();
        let terminal = crate::terminal::TerminalView::installer_on(device.clone(), command.clone(), cx)
            .map_err(|err| format!("{err:#}"));
        let open_url = terminal.as_ref().ok().map(|terminal| {
            cx.subscribe(terminal, |_, _, event: &crate::terminal::TerminalOpenUrl, cx| {
                let url = event.url.clone();
                let Some(machine) = event.machine.clone() else {
                    cx.open_url(&url);
                    return;
                };
                if !crate::browser_host::is_loopback_url(&url) {
                    cx.open_url(&url);
                    return;
                }
                let (tx, rx) = futures::channel::oneshot::channel();
                crate::agl_bridge::runtime().spawn(async move {
                    let resolved = crate::browser_host::resolve_local_browser_url(&machine, &url).await;
                    let _ = tx.send(resolved);
                });
                cx.spawn(async move |_, cx| {
                    if let Ok(Ok(local_url)) = rx.await {
                        let _ = cx.update(|cx| cx.open_url(&local_url));
                    }
                })
                .detach();
            })
        });
        let exit = terminal.as_ref().ok().map(|terminal| {
            terminal.read(cx).focus_handle(cx).focus(window, cx);
            let agent = agent.clone();
            let op_device = device.clone();
            cx.subscribe(terminal, move |this, _, exited: &crate::terminal::TerminalExited, cx| {
                let succeeded = exited.success == Some(true);
                if let Some(operation) = &mut this.agent_operation {
                    operation.finished = true;
                    operation.failed = !succeeded;
                }
                // A new install is offered right away, as an added agent is.
                if succeeded && kind == AgentOperationKind::Install
                    && let Some(panel) = this.agent_panel.upgrade() {
                        panel.update(cx, |panel, cx| panel.set_agent_enabled_on(op_device.as_deref(), &agent, true, cx));
                    }
                cx.notify();
                let agent = agent.clone();
                let reload_device = op_device.clone();
                cx.spawn(async move |this, cx| {
                    crate::agl_bridge::reload_environment_on(reload_device.clone()).await;
                    this.update(cx, |this, cx| {
                        this.agent_panel
                            .update(cx, |panel, cx| match reload_device.clone() {
                                None => panel.redetect_local_agents(cx),
                                Some(machine) => panel.load_device_agents(machine, true, cx),
                            })
                            .ok();
                        if this.agent_device == reload_device {
                            this.check_agent_updates(cx);
                        }
                    })
                    .ok();
                    if !succeeded {
                        return;
                    }
                    // It worked: the output has nothing more to say. A
                    // failure stays open to read.
                    cx.background_executor().timer(std::time::Duration::from_millis(1500)).await;
                    this.update(cx, |this, cx| {
                        let same = this.agent_operation.as_ref().is_some_and(|operation| {
                            operation.device == reload_device
                                && operation.agent == agent
                                && operation.kind == kind
                                && operation.finished
                                && !operation.failed
                        });
                        if same {
                            this.agent_operation = None;
                            cx.notify();
                        }
                    })
                    .ok();
                })
                .detach();
            })
        });
        let finished = terminal.is_err();
        self.agent_uninstall = None;
        if kind == AgentOperationKind::Uninstall && self.agent_editor.as_ref().is_some_and(|editor| editor.id == agent) {
            self.agent_editor = None;
        }
        self.agent_operation = Some(AgentOperation {
            device,
            agent,
            kind,
            command,
            terminal,
            tab: None,
            finished,
            failed: finished,
            _exit: exit,
            _open_url: open_url,
        });
        cx.notify();
    }

    /// Ask for the agents' newest published versions (one request per
    /// agent): when the page opens, on Detect again and after an operation.
    pub(super) fn check_agent_updates(&mut self, cx: &mut Context<Self>) {
        if matches!(self.agent_updates, AgentUpdates::Checking) {
            return;
        }
        let device = self.agent_device.clone();
        let previous = std::mem::replace(&mut self.agent_updates, AgentUpdates::Checking);
        let check = crate::agl_bridge::backend(device.as_deref()).check_updates();
        cx.spawn(async move |this, cx| {
            let result = check.await;
            this.update(cx, |this, cx| {
                if this.agent_device != device {
                    return;
                }
                this.agent_updates = match (result, previous) {
                    (Ok(updates), _) => AgentUpdates::Checked(updates),
                    // Offline: what the last check found still stands.
                    (Err(_), AgentUpdates::Checked(updates)) => AgentUpdates::Checked(updates),
                    (Err(_), _) => AgentUpdates::Checked(HashMap::new()),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// What the Agents section manages: the agents of the device picked above.
    pub(super) fn agents_description(&self, cx: &Context<Self>) -> Div {
        let device = self.agent_device.clone();
        self.device_description(device, "Manage the local agents on this device.", "Manage the local agents on {device}.", cx)
    }

    /// A section's description, naming the device picked above it.
    pub(super) fn device_description(
        &self,
        device: Option<String>,
        here: &'static str,
        there: &'static str,
        cx: &Context<Self>,
    ) -> Div {
        let text = match device {
            None => t(here).to_owned(),
            Some(id) => {
                let name = self.agent_panel.upgrade()
                    .map_or_else(|| id.clone(), |panel| panel.read(cx).machine_name(&id, None));
                tf(there, &[("device", name)])
            }
        };
        div().text_size(TEXT).text_color(cx.theme().muted_foreground).child(text)
    }

    fn agents_for_device(&self, device: Option<&str>, cx: &App) -> Option<Vec<agl::protocol::AgentInfo>> {
        let panel = self.agent_panel.upgrade()?;
        match device {
            None => panel.read(cx).local_agents(),
            Some(machine) => match panel.read(cx).device_agents_result(machine) {
                Some(Ok(agents)) => Some(agents),
                _ => None,
            },
        }
    }

    pub(super) fn render_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let device = self.agent_device.clone();
        let result = self.agent_panel.upgrade().and_then(|panel| match device.as_deref() {
            None => panel.read(cx).local_agents_result(),
            Some(machine) => panel.read(cx).device_agents_result(machine),
        });
        if result.is_none() {
            // Nothing has looked on this machine yet; asking twice looks once.
            let panel = self.agent_panel.clone();
            let detect_device = device.clone();
            cx.defer(move |cx| {
                panel
                    .update(cx, |panel, cx| match detect_device {
                        None => panel.redetect_local_agents(cx),
                        Some(machine) => panel.load_device_agents(machine, false, cx),
                    })
                    .ok();
            });
        }
        if matches!(self.agent_updates, AgentUpdates::Unchecked) && matches!(result, Some(Ok(_))) {
            cx.defer_in(window, |this, _, cx| this.check_agent_updates(cx));
        }
        let checking_updates = matches!(self.agent_updates, AgentUpdates::Checking);
        let (status, status_color) = match &result {
            Some(Ok(_)) if checking_updates => (t("Checking for updates…").to_string(), theme.muted_foreground),
            Some(Ok(agents)) => {
                let count = agents
                    .iter()
                    .filter(|agent| agent.available && !crate::agl_bridge::is_hidden_builtin_agent(&agent.id))
                    .count()
                    .to_string();
                (tf("Detected {n} agents", &[("n", count)]), theme.muted_foreground)
            }
            Some(Err(err)) => {
                let msg = if device.is_some() {
                    crate::agent_panel::display_error(err).to_string()
                } else {
                    t("Agents unavailable").to_string()
                };
                (msg, theme.danger)
            }
            None => (t("Detecting agents…").to_string(), theme.muted_foreground),
        };
        let retry_device = device.clone();
        let toolbar = div()
            .py_3()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().text_size(TEXT).text_color(status_color).child(status))
            .child({
                use crate::motion::MotionIconExt as _;
                Button::new("agents-retry")
                    .outline()
                    .child(
                        Icon::new(IconName::RefreshCw)
                            .size(ICON)
                            .bounded_spin("agents-detect-spin", self.agent_detect_epoch),
                    )
                    .app_label(t("Detect again"))
                    .disabled(result.is_none())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.agent_detect_epoch = this.agent_detect_epoch.wrapping_add(1);
                        let target = retry_device.clone();
                        this.agent_panel
                            .update(cx, |panel, cx| match target {
                                None => panel.retry_local_agents(cx),
                                Some(machine) => panel.load_device_agents(machine, true, cx),
                            })
                            .ok();
                        this.check_agent_updates(cx);
                        cx.notify();
                    }))
            })
            .child(
                Button::new("agent-add")
                    .outline()
                    .app_icon(IconName::Plus)
                    .app_label(t("Add agent"))
                    .disabled(
                        result.is_none()
                            || matches!(result, Some(Err(_)))
                            || self.agent_editor.as_ref().is_some_and(|editor| editor.saving || editor.is_draft()),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.add_agent(window, cx))),
            );
        let draft = self.agent_editor.as_ref()
            .filter(|editor| editor.is_draft())
            .map(|editor| {
                use crate::motion::MotionExt as _;
                div()
                    .child(self.render_agent_editor(&editor.id, cx))
                    .enter_panel(SharedString::from(format!("agent-draft-editor-{}", editor.id)))
            });
        let section = div()
            .child(self.device_heading("Agents", DeviceFilter::Agents, cx))
            .child(self.agents_description(cx))
            .child(toolbar)
            .children(draft);
        let mut agents = match result {
            Some(Ok(mut agents)) => {
                crate::agl_bridge::filter_visible_agents(&mut agents);
                agents
            }
            Some(Err(err)) => {
                if device.is_some() {
                    return section.into_any_element();
                }
                return section
                    .child(
                        div()
                            .text_size(TEXT)
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(crate::agent_panel::display_error(&err))),
                    )
                    .into_any_element();
            }
            None => return section.into_any_element(),
        };
        agents.sort_by_key(|agent| {
            let builtin = crate::agl_bridge::builtin_agent_ids().contains(&agent.id);
            (builtin, builtin && !agent.available)
        });
        let mut rows = div();
        for (ix, agent) in agents.into_iter().enumerate() {
            let id = agent.id.clone();
            let editing = self.agent_editor.as_ref().is_some_and(|e| !e.is_draft() && e.id == id);
            let enabled = agent.available
                && self
                    .agent_panel
                    .upgrade()
                    .is_some_and(|p| p.read(cx).agent_enabled_on(device.as_deref(), &id));
            // The version says it runs; the executable is under Edit.
            let detail = agent_status_detail(&agent);
            let operation = self
                .agent_operation
                .as_ref()
                .filter(|operation| operation.device == device && operation.agent == id);
            let busy = self.agent_operation.as_ref().is_some_and(|operation| !operation.finished);
            // agl describes only its built-in agents, for the target platform.
            let install = agent.install.clone().unwrap_or_default();
            let update = match &self.agent_updates {
                AgentUpdates::Checked(updates) if agent.available => updates.get(&id).filter(|update| update.available).cloned(),
                _ => None,
            };
            let action = if !agent.available {
                install.install_command.clone().map(|command| (AgentOperationKind::Install, agent_install_label(&agent), command))
            } else {
                update.as_ref().and_then(|update| {
                    let label = match &update.latest {
                        Some(version) => tf("Update to {version}", &[("version", version.clone())]),
                        None => t("Update").to_string(),
                    };
                    install.update_command.clone().map(|command| (AgentOperationKind::Update, label, command))
                })
            };
            // Nothing to run here: say what is new, or where to get it.
            let note = match (&action, &update) {
                (None, Some(update)) => update.latest.clone().map(|version| tf("{version} available", &[("version", version)])),
                _ => None,
            };
            let guide = (!agent.available && action.is_none()).then(|| install.guide.clone()).flatten();
            let detected = agent.path.clone();
            let switch_device = device.clone();
            let mut row = div()
                .py_3()
                .flex()
                .flex_col()
                .gap_2()
                .border_b_1()
                .border_color(theme.border.opacity(0.6))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(div().when(!agent.available, |this| this.opacity(0.55)).child(agent_icon(&id, px(32.), cx)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(div().text_size(TEXT).font_weight(FontWeight::MEDIUM).child(agent.name.clone()))
                                .child(
                                    div().flex().items_center().gap_2()
                                        .child(
                                            div().text_size(TEXT).text_color(theme.muted_foreground)
                                                .overflow_hidden().text_ellipsis().whitespace_nowrap().child(detail),
                                        )
                                        .when_some(note, |this, note| {
                                            this.child(div().text_size(TEXT).text_color(theme.muted_foreground).child(note))
                                        })
                                        .when_some(action, |this, (kind, label, command)| {
                                            let id = id.clone();
                                            this.child(
                                                Button::new(("agent-operation", ix))
                                                    .small()
                                                    .outline()
                                                    .app_label(label)
                                                    .disabled(busy)
                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                        this.run_agent_operation(id.clone(), kind, command.clone(), window, cx);
                                                    })),
                                            )
                                        })
                                        .when_some(guide, |this, guide| {
                                            this.child(
                                                Button::new(("agent-guide", ix))
                                                    .small()
                                                    .ghost()
                                                    .app_icon(IconName::ExternalLink)
                                                    .app_label(t("Install guide"))
                                                    .on_click(move |_, _, cx| cx.open_url(&guide)),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            // Only enabled agents are offered when starting or
                            // switching a thread.
                            Switch::new(SharedString::from(format!(
                                "enable-agent-{}-{id}",
                                device.as_deref().unwrap_or("local")
                            )))
                                .checked(enabled)
                                .disabled(!agent.available)
                                .on_click(cx.listener({
                                    let id = id.clone();
                                    move |this, on: &bool, _, cx| {
                                        if let Some(panel) = this.agent_panel.upgrade() {
                                            panel.update(cx, |panel, cx| {
                                                panel.set_agent_enabled_on(switch_device.as_deref(), &id, *on, cx);
                                            });
                                        }
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            Button::new(("edit-agent", ix))
                                .outline()
                                .app_label(t("Edit"))
                                .disabled(editing || self.agent_editor.as_ref().is_some_and(|editor| editor.saving))
                                .on_click(cx.listener({
                                    let id = id.clone();
                                    let name = agent.name.clone();
                                    move |this, _, window, cx| this.open_agent_editor(&id, &name, detected.clone(), window, cx)
                                })),
                        ),
                );
            if editing {
                use crate::motion::MotionExt as _;
                row = row.child(
                    div()
                        .child(self.render_agent_editor(&id, cx))
                        .enter_panel(SharedString::from(format!("agent-inline-editor-{id}"))),
                );
            }
            if let Some(operation) = operation.filter(|operation| operation.tab.as_ref().and_then(WeakEntity::upgrade).is_none()) {
                let terminal = operation.terminal.as_ref().ok().cloned();
                let op_title = match operation.device.as_deref() {
                    Some(m) => format!("{} · {}", remote::name_of(m), agent.name),
                    None => agent.name.clone(),
                };
                let output = match &operation.terminal {
                    Ok(terminal) => div().h(px(216.)).child(terminal.clone()).into_any_element(),
                    Err(error) => div().text_size(TEXT).text_color(theme.danger).child(error.clone()).into_any_element(),
                };
                let title = match (operation.kind, operation.finished) {
                    (_, true) if operation.failed => t("Failed"),
                    (_, true) => t("Finished"),
                    (AgentOperationKind::Install, _) => t("Installing…"),
                    (AgentOperationKind::Update, _) => t("Updating…"),
                    (AgentOperationKind::Uninstall, _) => t("Uninstalling…"),
                };
                row = row.child(
                    div().ml(px(44.)).flex().flex_col().gap_2()
                        .child(
                            div().flex().items_center().gap_2()
                                .child(
                                    div().flex_none().text_size(TEXT)
                                        .text_color(if operation.failed && operation.finished { theme.danger } else { theme.muted_foreground })
                                        .child(title),
                                )
                                .child(
                                    div().flex_1().min_w_0().text_size(TEXT)
                                        .overflow_hidden().text_ellipsis().whitespace_nowrap()
                                        .child(operation.command.clone()),
                                )
                                .when_some(terminal, |this, terminal| {
                                    this.child(
                                        Button::new("open-agent-operation-terminal")
                                            .small()
                                            .ghost()
                                            .app_label(t("Open in terminal"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let Some(panel) = this.agent_panel.upgrade() else { return };
                                                let Some(operation) = this.agent_operation.as_mut() else { return };
                                                if operation.tab.as_ref().and_then(WeakEntity::upgrade).is_some() {
                                                    return;
                                                }
                                                let tab = cx.new(|_| crate::surfaces::TerminalSurface::from_session(terminal.clone()));
                                                operation.tab = Some(tab.downgrade());
                                                panel.update(cx, |_, cx| {
                                                    cx.emit(crate::agent_panel::AgentPanelEvent::ShowAgentOperation(op_title.clone().into(), tab));
                                                });
                                                cx.notify();
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("close-agent-operation")
                                        .small()
                                        .ghost()
                                        .app_label(t("Close"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.agent_operation = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(output),
                );
            }
            rows = rows.child(row);
        }
        section.child(Self::card(rows, cx)).into_any_element()
    }

    pub(super) fn render_agent_editor(&self, agent: &str, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let Some(editor) = &self.agent_editor else { return div().into_any_element() };
        let device = editor.device.clone();
        let editable = editor.editable;
        let device_agents = self.agents_for_device(device.as_deref(), cx);
        let installed = device_agents
            .as_ref()
            .is_some_and(|agents| agents.iter().any(|a| a.id == agent && a.available));
        // agl knows how this installation is removed.
        let uninstall_command = device_agents
            .as_ref()
            .and_then(|agents| agents.iter().find(|a| a.id == agent && a.available))
            .and_then(|a| a.install.as_ref().and_then(|install| install.uninstall_command.clone()));
        let busy = self.agent_operation.as_ref().is_some_and(|operation| !operation.finished);
        let confirm_uninstall = self.agent_uninstall.as_deref() == Some(agent);
        // Where the agent's CLI is, to open it in a terminal (e.g. to sign in).
        let cli = device_agents
            .as_ref()
            .and_then(|agents| agents.iter().find(|a| a.id == agent && a.available))
            .and_then(|a| a.path.clone());
        let test = self.agent_tests.get(agent).cloned();
        let testing = matches!(test, Some(AgentTest::Running));
        let test_error = match &test {
            Some(AgentTest::Failed(err)) => Some(err.clone()),
            _ => None,
        };
        let env_changed = parse_env(&editor.env.read(cx).value()).ok().as_ref() != Some(&editor.original_env);
        // The test runs what agl has saved.
        let path_changed = editor.loading
            || editor.new_protocol.is_some()
            || editor.source.is_some()
            || editor.path.read(cx).value().trim() != editor.original_command.trim()
            || env_changed;
        let test_action_state = if path_changed {
            crate::motion::ActionState::Idle
        } else {
            match &test {
                Some(AgentTest::Running) => crate::motion::ActionState::Pending,
                Some(AgentTest::Passed(took)) => crate::motion::ActionState::Success(
                    tf("Connected · {s}s", &[("s", format!("{:.1}", took.as_secs_f32()))]).into(),
                ),
                Some(AgentTest::Failed(_)) => {
                    crate::motion::ActionState::Error(t("Connection failed").into())
                }
                None => crate::motion::ActionState::Idle,
            }
        };
        let test_line: AnyElement = match test {
            _ if editor.loading => div()
                .text_size(TEXT)
                .text_color(theme.muted_foreground)
                .child(t("Loading…"))
                .into_any_element(),
            _ if editor.new_protocol.is_some() => div().into_any_element(),
            _ if editor.source.is_some() => div()
                .text_size(TEXT)
                .text_color(theme.muted_foreground)
                .child(t("Save the copy before testing."))
                .into_any_element(),
            _ if path_changed => div()
                .text_size(TEXT)
                .text_color(theme.muted_foreground)
                .child(t(if env_changed { "Save to test with the new environment." } else { "Save to test the new executable." }))
                .into_any_element(),
            // Passed and Failed states now morph directly inside the MorphActionButton.
            _ => div().into_any_element(),
        };
        let label = |text: &'static str| div().w(px(120.)).flex_none().pt(px(6.)).text_size(TEXT).child(t(text));
        let preview: AnyElement = match &editor.icon {
            IconChoice::Picked(path) => div()
                .size(px(40.))
                .rounded(px(9.))
                .overflow_hidden()
                .child(img(path.clone()).size_full().object_fit(ObjectFit::Cover))
                .into_any_element(),
            IconChoice::Reset => div().child(crate::agent_icons::builtin_icon(agent, px(40.), cx)).into_any_element(),
            IconChoice::Keep => agent_icon(agent, px(40.), cx),
        };
        let has_custom = match &editor.icon {
            IconChoice::Picked(_) => true,
            IconChoice::Reset => false,
            IconChoice::Keep => crate::agent_icons::custom_icon(agent).is_some(),
        };
        div()
            .when(!editor.is_draft(), |this| this.ml(px(44.)))
            .when(editor.is_draft(), |this| this.mb_3())
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .flex()
            .flex_col()
            .gap_3()
            .when_some(editor.new_protocol, |this, selected| {
                use agl::agents::Protocol;
                let protocols = [
                    ("ACP", Protocol::Acp),
                    ("Claude Code", Protocol::Claude),
                    ("Codex", Protocol::Codex),
                    ("Pi", Protocol::Pi),
                ];
                let name = protocols.iter().find(|(_, protocol)| *protocol == selected)
                    .map(|(name, _)| *name).unwrap_or("ACP");
                let settings = cx.entity().downgrade();
                this.child(
                    div().flex().items_start().gap_2()
                        .child(label("Connection method"))
                        .child(
                            Button::new("agent-protocol")
                                .outline()
                                .app_label(name)
                                .dropdown_caret(true)
                                .disabled(editor.saving)
                                .dropdown_menu(move |mut menu, _, _| {
                                    for (name, protocol) in protocols {
                                        let settings = settings.clone();
                                        menu = menu.item(style::menu_item(name).checked(protocol == selected)
                                            .on_click(move |_, _, cx| {
                                                settings.update(cx, |this, cx| {
                                                    if let Some(editor) = &mut this.agent_editor {
                                                        editor.new_protocol = Some(protocol);
                                                    }
                                                    cx.notify();
                                                }).ok();
                                            }));
                                    }
                                    menu
                                }),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .items_start()
                    .child(label("Icon"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(preview)
                            .child(
                                Button::new("agent-icon-pick")
                                    .outline()
                                    .app_label(t("Choose picture"))
                                    .on_click(cx.listener(|this, _, window, cx| this.pick_agent_icon(window, cx))),
                            )
                            .when(has_custom, |this| {
                                this.child(
                                    Button::new("agent-icon-reset")
                                        .ghost()
                                        .app_label(t("Use its own"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(editor) = &mut this.agent_editor {
                                                editor.icon = IconChoice::Reset;
                                            }
                                            cx.notify();
                                        })),
                                )
                            }),
                    ),
            )
            .child(
                div().flex().items_start()
                    .child(label("Name"))
                    .child(div().flex_1().min_w_0().child(Input::new(&editor.name).text_size(TEXT))),
            )
            .child(
                div()
                    .flex()
                    .items_start()
                    .child(label("Executable"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(Input::new(&editor.path).text_size(TEXT).disabled(!editable))
                            .child(div().text_size(TEXT).text_color(theme.muted_foreground).child(if editable {
                                t("Leave empty to find it on the PATH.")
                            } else {
                                t("This agent's executable cannot be changed here.")
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_start()
                    .child(label("Arguments"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(theme.input)
                                    .child(Textarea::new(&editor.args).text_size(TEXT).appearance(false).bordered(false)),
                            )
                            .child(
                                div()
                                    .text_size(TEXT)
                                    .text_color(theme.muted_foreground)
                                    .child(t("One per line, added after the agent's own arguments. New threads use them.")),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_start()
                    .child(label("Environment"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(theme.input)
                                    .when(!editable, |this| this.opacity(0.5))
                                    .child(
                                        Textarea::new(&editor.env)
                                            .text_size(TEXT)
                                            .appearance(false)
                                            .bordered(false)
                                            .disabled(!editable),
                                    ),
                            )
                            .child(div().text_size(TEXT).text_color(theme.muted_foreground).child(if editable {
                                t("One per line: NAME=value sets a value, stored in plain text on this machine; NAME alone passes that variable from your shell, read each time the agent starts. New threads use them.")
                            } else {
                                t("This agent's environment cannot be changed here.")
                            })),
                    ),
            )
            .when_some(editor.error.clone(), |this, err| this.child(Self::error_banner(err, cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        // Tests what is saved: morphs smoothly between Idle / Pending / Connected / Failed.
                        crate::motion::MorphActionButton::new(
                            "agent-test",
                            if testing { t("Testing…") } else { t("Test connection") },
                        )
                        .state(test_action_state)
                        .disabled(!installed || path_changed)
                        .on_click(cx.listener({
                            let id = agent.to_string();
                            move |this, _, _, cx| this.test_agent(id.clone(), cx)
                        })),
                    )
                    .when_some(cli.filter(|_| !path_changed), |this, path| {
                        // The CLI with the saved environment, in the terminal on
                        // the target device: to sign in, or see what it says.
                        let env: Vec<(String, String)> = editor
                            .original_env
                            .iter()
                            .filter(|(_, value)| !value.is_empty())
                            .map(|(name, value)| {
                                let v = if device.is_none() {
                                    agl::shellenv::expand(value)
                                } else {
                                    value.clone()
                                };
                                (name.clone(), v)
                            })
                            .collect();
                        let command = crate::terminal::shell_command_for(device.as_deref(), &path, &[], &env);
                        let term_device = device.clone();
                        this.child(
                            Button::new("agent-open-terminal")
                                .outline()
                                .app_icon(IconName::SquareTerminal)
                                .app_label(t("Open in terminal"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.close(cx);
                                    let command = command.clone();
                                    let machine = term_device.clone();
                                    this.agent_panel
                                        .update(cx, |_, cx| {
                                            cx.emit(crate::agent_panel::AgentPanelEvent::RunInTerminal {
                                                machine,
                                                command: Some(command),
                                            })
                                        })
                                        .ok();
                                })),
                        )
                    })
                    .when(editor.new_protocol.is_none() && editor.source.is_none() && editable, |this| {
                        this.child(
                            Button::new("agent-duplicate")
                                .outline()
                                .app_label(t("Duplicate agent"))
                                .disabled(editor.loading || editor.saving)
                                .on_click(cx.listener(|this, _, window, cx| this.duplicate_agent(window, cx))),
                        )
                    })
                    .when(!editor.is_draft() && !editor.builtin, |this| {
                        this.child(
                            Button::new("agent-delete")
                                .danger()
                                .outline()
                                .app_label(t("Delete"))
                                .disabled(editor.loading || editor.saving || editor.confirm_delete)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(editor) = &mut this.agent_editor {
                                        editor.confirm_delete = true;
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .when(!editor.is_draft() && uninstall_command.is_some(), |this| {
                        this.child(
                            Button::new("agent-uninstall")
                                .danger()
                                .outline()
                                .app_label(t("Uninstall"))
                                .disabled(editor.loading || editor.saving || busy || confirm_uninstall)
                                .on_click(cx.listener({
                                    let id = agent.to_string();
                                    move |this, _, _, cx| {
                                        this.agent_uninstall = Some(id.clone());
                                        cx.notify();
                                    }
                                })),
                        )
                    })
                    .child(div().flex_1().min_w_0().child(test_line))
                    .child(
                        Button::new("agent-cancel")
                            .ghost()
                            .app_label(t("Cancel"))
                            .disabled(editor.saving)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.agent_editor = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("agent-save")
                            .primary()
                            .app_label(if editor.saving {
                                t("Saving…")
                            } else if editor.loading {
                                t("Loading…")
                            } else {
                                t("Save")
                            })
                            .disabled(editor.loading || editor.saving)
                            .on_click(cx.listener(|this, _, _, cx| this.save_agent(cx))),
                    ),
            )
            .when_some(uninstall_command.filter(|_| confirm_uninstall), |this, command| {
                this.child(
                    div().flex().items_center().gap_2()
                        .child(
                            div().flex_1().min_w_0().flex().flex_col().gap(px(2.))
                                .child(div().text_size(TEXT).child(t("Uninstall this agent from this computer? Its settings and sign-in are kept.")))
                                .child(div().text_size(TEXT).text_color(theme.muted_foreground).child(command.clone())),
                        )
                        .child(
                            Button::new("agent-uninstall-cancel")
                                .ghost()
                                .app_label(t("Cancel"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.agent_uninstall = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("agent-uninstall-confirm")
                                .danger()
                                .app_label(t("Uninstall"))
                                .disabled(busy)
                                .on_click(cx.listener({
                                    let id = agent.to_string();
                                    move |this, _, window, cx| {
                                        this.run_agent_operation(id.clone(), AgentOperationKind::Uninstall, command.clone(), window, cx);
                                    }
                                })),
                        ),
                )
            })
            .when_some(test_error, |this, error| {
                use crate::motion::MotionExt as _;
                // Agents can print a lot: kept short and scrollable, in the
                // terminal's font, and selectable to copy.
                this.child(
                    div()
                        .id("agent-test-output")
                        .max_h(px(180.))
                        .overflow_y_scroll()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.danger.opacity(0.3))
                        .bg(theme.danger.opacity(0.06))
                        .font_family(theme.mono_font_family.clone())
                        .text_size(TEXT)
                        .text_color(theme.foreground.opacity(0.85))
                        .child(gpui_kit::base::SelectableText::new("agent-test-error", error))
                        .enter_panel("agent-test-error-enter"),
                )
            })
            .when(editor.confirm_delete, |this| {
                this.child(
                    div().flex().items_center().gap_2()
                        .child(div().flex_1().text_size(TEXT).child(t("Delete this agent configuration? Conversation history is kept.")))
                        .child(
                            Button::new("agent-delete-cancel")
                                .ghost()
                                .app_label(t("Cancel"))
                                .disabled(editor.saving)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(editor) = &mut this.agent_editor {
                                        editor.confirm_delete = false;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("agent-delete-confirm")
                                .danger()
                                .app_label(t("Delete"))
                                .disabled(editor.saving)
                                .on_click(cx.listener(|this, _, _, cx| this.delete_agent(cx))),
                        ),
                )
            })
            .into_any_element()
    }

    /// Take the next keystroke, anywhere in the app, as the shortcut's
    /// new keys; Esc cancels. Nothing else sees keystrokes meanwhile.
    pub(super) fn start_recording(&mut self, id: &'static str, cx: &mut Context<Self>) {
        if self.recording == Some(id) {
            self.stop_recording(cx);
            return;
        }
        self.recording = Some(id);
        let weak = cx.entity().downgrade();
        self._recorder = Some(cx.intercept_keystrokes(move |event, _, cx| {
            let Some(this) = weak.upgrade() else { return };
            let Some(id) = this.read(cx).recording else { return };
            cx.stop_propagation();
            let keystroke = &event.keystroke;
            let cancel = keystroke.key == "escape" && !keystroke.modifiers.modified();
            let keys = keymap::from_keystroke(keystroke);
            if !cancel && keys.is_none() {
                return; // Modifiers only, or a plain key: keep waiting.
            }
            // Not dropped here: this is that subscription's own callback.
            this.update(cx, |this, cx| {
                this.recording = None;
                cx.notify();
            });
            let weak = weak.clone();
            cx.defer(move |cx| {
                weak.update(cx, |this, _| this._recorder = None).ok();
            });
            if let Some(keys) = keys {
                keymap::set(id, Some(keys), cx);
            }
        }));
        cx.notify();
    }

    pub(crate) fn stop_recording(&mut self, cx: &mut Context<Self>) {
        if self.recording.take().is_some() {
            self._recorder = None;
            cx.notify();
        }
    }

    /// A shortcut's keys as a chip, like a key cap.
    pub(super) fn key_chip(text: String, cx: &App) -> Div {
        let theme = cx.theme();
        div()
            .h(px(26.))
            .px_2()
            .flex()
            .items_center()
            .rounded_md()
            .border_1()
            .border_color(theme.border.opacity(0.0))
            .bg(theme.secondary)
            .text_size(TEXT)
            .text_color(theme.muted_foreground)
            .whitespace_nowrap()
            .child(text)
    }

}

fn agent_status_detail(agent: &agl::protocol::AgentInfo) -> String {
    if agent.available {
        return agent.version.clone().unwrap_or_else(|| t("Version unknown").to_string());
    }
    if crate::agl_bridge::agent_is_desktop_only(agent) {
        t("Desktop app installed · CLI not installed").to_string()
    } else {
        t("Not installed").to_string()
    }
}

fn agent_install_label(agent: &agl::protocol::AgentInfo) -> String {
    if crate::agl_bridge::agent_is_desktop_only(agent) {
        t("Install CLI").to_string()
    } else {
        t("Install").to_string()
    }
}

#[cfg(test)]
mod tests {
    use agl::protocol::AgentInfo;

    use super::{agent_install_label, agent_status_detail};

    fn sample_agent(available: bool, status: &str, desktop_app: Option<&str>, version: Option<&str>) -> AgentInfo {
        AgentInfo {
            id: "antigravity".into(),
            name: "Antigravity".into(),
            icon: None,
            protocol: "acp".into(),
            available,
            path: None,
            version: version.map(Into::into),
            features: Vec::new(),
            status: status.into(),
            desktop_app: desktop_app.map(Into::into),
            install: None,
            latest_version: None,
            update: None,
            capabilities: Vec::new(),
        }
    }

    #[test]
    fn desktop_only_agent_shows_cli_status_and_install_cli_label() {
        let desktop_only = sample_agent(false, "desktop-only", Some("/Applications/Antigravity.app"), None);
        assert_eq!(agent_status_detail(&desktop_only), crate::i18n::t("Desktop app installed · CLI not installed"));
        assert_eq!(agent_install_label(&desktop_only), crate::i18n::t("Install CLI"));

        let missing = sample_agent(false, "not-found", None, None);
        assert_eq!(agent_status_detail(&missing), crate::i18n::t("Not installed"));
        assert_eq!(agent_install_label(&missing), crate::i18n::t("Install"));

        let ready = sample_agent(true, "ready", Some("/Applications/Antigravity.app"), Some("1.5.0"));
        assert_eq!(agent_status_detail(&ready), "1.5.0");
    }
}
