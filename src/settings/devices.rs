//! Device pairing, cloud account relay, QR codes, and remote device management.

use super::*;

// ---- Devices -------------------------------------------------------------
//
// Two parts, like Termany's: this device (name, account, authorization code,
// what it shares) and every other device once, however it is reached:
// through the account, paired with an authorization code, or both (then end
// to end encrypted).

impl Settings {
    /// Keep the device list and sign-in state fresh while Devices is shown.
    pub(super) fn watch_devices(&mut self, cx: &mut Context<Self>) {
        if self.section == Section::Devices {
            self.load_devices(cx);
        }
        self._devices_poll = Some(cx.spawn(async move |this, cx| {
            let mut tick = 0;
            loop {
                let state = device_call::<desktop_devices::State>("devices.state", json!({})).await;
                let Ok(showing) = this.update(cx, |this, cx| {
                    let showing = matches!(this.section, Section::General | Section::Devices);
                    if !showing {
                        this._devices_poll = None;
                        return false;
                    }
                    match state {
                        Ok(state) => {
                            let previous = this.device_state.as_ref().and_then(|s| s.account.as_ref());
                            let signed_in = previous.is_none() && state.account.is_some();
                            if previous.map(|s| &s.device_id) != state.account.as_ref().map(|s| &s.device_id) {
                                this.script_copy = None;
                            }
                            this.device_state = Some(state);
                            if signed_in { this.after_account_change(cx); }
                        }
                        Err(err) => this.device_error = Some(err.to_string()),
                    }
                    if this.section == Section::Devices && tick > 0 && tick % 5 == 0 {
                        this.load_devices(cx);
                    }
                    cx.notify();
                    true
                }) else { break };
                if !showing { break; }
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                tick += 1;
            }
        }));
    }

    pub(super) fn load_devices(&mut self, cx: &mut Context<Self>) {
        if self.loading_devices {
            return;
        }
        self.loading_devices = true;
        let need_latest = self.latest_server_version.is_none();
        cx.spawn(async move |this, cx| {
            let devices: Result<Vec<remote::Device>, String> =
                device_call("devices.list", json!({})).await.map_err(|e| remote::describe_error(&e));
            let latest: Option<String> = if need_latest {
                device_call::<Option<String>>("devices.latest_server_version", json!({})).await.ok().flatten()
            } else {
                None
            };
            this.update(cx, |this, cx| {
                this.loading_devices = false;
                if let Some(version) = latest {
                    this.latest_server_version = Some(version);
                }
                if let Ok(list) = &devices {
                    this.remote_updates.retain(|id, state| match state {
                        RemoteUpdateState::Restarting(target) | RemoteUpdateState::Scheduled(target) => {
                            !list.iter().any(|d| &d.id == id && d.version.as_deref() == Some(target.as_str()))
                        }
                        _ => true,
                    });
                }
                this.devices = Some(devices);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn update_remote_device(&mut self, id: String, cx: &mut Context<Self>) {
        if matches!(self.remote_updates.get(&id), Some(RemoteUpdateState::Updating)) {
            return;
        }
        self.remote_updates.insert(id.clone(), RemoteUpdateState::Updating);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = device_call::<crate::server_updater::UpdateOutcome>(
                "devices.update_remote",
                json!({ "id": id }),
            )
            .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(outcome) => match outcome.status.as_str() {
                        "up_to_date" => {
                            this.remote_updates.remove(&id);
                            this.load_devices(cx);
                        }
                        "restarting" => {
                            this.remote_updates.insert(id.clone(), RemoteUpdateState::Restarting(outcome.version));
                        }
                        _ => {
                            this.remote_updates.insert(id.clone(), RemoteUpdateState::Scheduled(outcome.version));
                        }
                    },
                    Err(err) => {
                        this.remote_updates.insert(id.clone(), RemoteUpdateState::Failed(remote::describe_error(&err)));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Run a device action, then refresh what depends on it.
    pub(super) fn device_action(
        &mut self,
        action: impl std::future::Future<Output = anyhow::Result<()>> + 'static,
        cx: &mut Context<Self>,
    ) {
        self.busy = true;
        self.device_error = None;
        self.confirm = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = action.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                if let Err(err) = result {
                    this.device_error = Some(remote::describe_error(&err));
                }
                this.after_account_change(cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn after_account_change(&mut self, cx: &mut Context<Self>) {
        self.load_devices(cx);
        if let Some(panel) = self.agent_panel.upgrade() {
            panel.update(cx, |panel, cx| panel.refresh_hosts(cx));
        }
        cx.notify();
    }

    pub(super) fn sign_in_browser(&mut self, cx: &mut Context<Self>) {
        self.device_error = None;
        cx.spawn(async move |this, cx| {
            let started = device_call::<String>("devices.login", json!({})).await;
            this.update(cx, |this, cx| {
                match started {
                    Ok(url) => cx.open_url(&url),
                    Err(err) => this.device_error = Some(format!("{err:#}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }


    pub(super) fn start_rename(&mut self, id: String, current: String, window: &mut Window, cx: &mut Context<Self>) {
        self.renaming = Some(id);
        if let Some(input) = self.name_input.clone() {
            input.update(cx, |input, cx| {
                input.set_value(current, window, cx);
                input.focus(window, cx);
            });
        }
        cx.notify();
    }

    pub(super) fn save_site_url(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.site_url_input.clone() else { return };
        let raw = input.read(cx).value().trim().to_string();
        self.site_url_error = None;
        self.site_url_saved = false;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = device_call::<String>("devices.set_site_url", json!({ "url": raw })).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(effective) => {
                        this.site_url_saved = true;
                        this.site_url_error = None;
                        if let Some(st) = this.device_state.as_mut() {
                            st.site_url = effective.clone();
                            st.custom_site_url = if raw.is_empty() { None } else { Some(effective) };
                        }
                    }
                    Err(err) => {
                        this.site_url_saved = false;
                        this.site_url_error = Some(err.to_string());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn save_rename(&mut self, cx: &mut Context<Self>) {
        let (Some(input), Some(id)) = (self.name_input.clone(), self.renaming.take()) else { return };
        let name = input.read(cx).value().trim().to_string();
        self.device_action(device_call("devices.rename", json!({ "id": id, "name": name })), cx);
    }

    pub(super) fn refresh_now(&mut self, cx: &mut Context<Self>) {
        self.measuring = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = device_call::<()>("devices.measure", json!({})).await;
            this.update(cx, |this, cx| {
                this.measuring = false;
                if let Err(err) = result {
                    this.device_error = Some(format!("{err:#}"));
                }
                this.load_devices(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Copy a fresh authorization code, good for ten minutes; the row counts
    /// down meanwhile.
    pub(super) fn copy_invite(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let code = device_call::<String>("devices.invite", json!({})).await;
            this.update(cx, |this, cx| match code {
                Ok(code) => this.copied_invite(code, cx),
                Err(err) => {
                    this.device_error = Some(err.to_string());
                    cx.notify();
                }
            }).ok();
        }).detach();
    }

    pub(super) fn copied_invite(&mut self, code: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(code));
        self.copied = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(1500)).await;
            this.update(cx, |this, cx| {
                this.copied = false;
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// A fresh authorization code as a QR code, in a dialog over Settings,
    /// for a phone to scan.
    pub(super) fn show_invite_qr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let code = device_call::<String>("devices.invite", json!({})).await;
            this.update_in(cx, |this, window, cx| match code {
                Ok(code) => this.display_invite_qr(&code, window, cx),
                Err(err) => {
                    this.device_error = Some(err.to_string());
                    cx.notify();
                }
            }).ok();
        }).detach();
    }

    pub(super) fn display_invite_qr(&mut self, code: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(image) = qr_image(code) else {
            self.device_error = Some(t("The authorization code is too long for a QR code.").into());
            cx.notify();
            return;
        };
        cx.notify();
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = cx.theme();
            dialog
                .w(px(360.))
                .title(t("Scan to connect"))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .child(
                            // Always dark on white: scanners need the contrast,
                            // in a dark theme too.
                            div()
                                .p_3()
                                .rounded_lg()
                                .bg(gpui_kit::white())
                                .child(img(image.clone()).size(px(240.)).object_fit(ObjectFit::Contain)),
                        )
                        .child(
                            div()
                                .text_size(TEXT)
                                .text_color(theme.muted_foreground)
                                .text_center()
                                .child(t("Scan it with the device that should connect, then accept its request here. The code works for 10 minutes and replaces the code copied before.")),
                        ),
                )
        });
        // A device that scanned it asks to connect: close the dialog, so its
        // request shows with the button to accept it.
        let asked = self.device_state.as_ref().map_or(0, |s| s.requests.len());
        cx.spawn_in(window, async move |this, cx| {
            let deadline = std::time::Instant::now() + peer::INVITE_TTL;
            while std::time::Instant::now() < deadline {
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                let open = this.update_in(cx, |this, window, cx| {
                    if this.device_state.as_ref().is_some_and(|s| s.requests.len() > asked) {
                        window.close_dialog(cx);
                        false
                    } else {
                        this.section == Section::Devices
                    }
                });
                if !matches!(open, Ok(true)) { break; }
            }
        }).detach();
    }

    // ---- Connecting devices

    pub(super) fn open_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_link(cx);
        self.link = Some(Link::Connect { contacting: false, offer: None, connected: false, error: None });
        if let Some(input) = self.auth_input.clone() {
            input.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            });
        }
        cx.notify();
    }

    /// Close the connect panel; giving up before the other side accepted
    /// stops trusting it.
    pub(super) fn close_link(&mut self, cx: &mut Context<Self>) {
        if let Some(Link::Connect { offer: Some(offer), connected: false, .. }) = &self.link {
            self.device_action(device_call("devices.unpair", json!({ "key": offer.public_key })), cx);
        }
        self.link = None;
        self._link_poll = None;
        self.load_devices(cx);
        cx.notify();
    }

    pub(super) fn submit_connect(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.auth_input.clone() else { return };
        let code = input.read(cx).value().trim().to_string();
        if code.is_empty() {
            if let Some(Link::Connect { error, .. }) = &mut self.link {
                *error = Some(t("Paste the authorization code from the other device.").into());
            }
            cx.notify();
            return;
        }
        self.start_pairing(device_call("devices.pair", json!({ "code": code })), cx);
    }

    /// Turn on end-to-end encryption with one of the account's devices.
    pub(super) fn connect_device(&mut self, nex_id: String, cx: &mut Context<Self>) {
        self.close_link(cx);
        self.start_pairing(device_call("devices.pair_account", json!({ "id": nex_id })), cx);
    }

    pub(super) fn start_pairing(
        &mut self,
        pairing: impl std::future::Future<Output = anyhow::Result<peer::Offer>> + 'static,
        cx: &mut Context<Self>,
    ) {
        self.link = Some(Link::Connect { contacting: true, offer: None, connected: false, error: None });
        cx.notify();
        self._link_poll = Some(cx.spawn(async move |this, cx| {
            let offer = pairing.await;
            let public_key = match offer {
                Ok(offer) => {
                    let key = offer.public_key.clone();
                    let alive = this.update(cx, |this, cx| {
                        this.link = Some(Link::Connect { contacting: false, offer: Some(offer), connected: false, error: None });
                        this.load_devices(cx);
                    });
                    if alive.is_err() {
                        return;
                    }
                    key
                }
                Err(err) => {
                    this.update(cx, |this, cx| {
                        this.link = Some(Link::Connect {
                            contacting: false,
                            offer: None,
                            connected: false,
                            error: Some(format!("{err:#}")),
                        });
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };
            // Wait for someone at the other device to accept.
            loop {
                cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
                let key = public_key.clone();
                let done = device_call("devices.check", json!({ "key": key })).await.unwrap_or(false);
                let Ok(still_open) = this.update(cx, |this, cx| {
                    let Some(Link::Connect { offer: Some(offer), connected, .. }) = &mut this.link else { return false };
                    if offer.public_key != public_key {
                        return false;
                    }
                    if done {
                        *connected = true;
                        this.after_account_change(cx);
                    }
                    !done
                }) else {
                    break;
                };
                if !still_open {
                    break;
                }
            }
        }));
    }

    // ---- Rendering

    pub(super) fn render_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self._devices_poll.is_none() {
            self.watch_devices(cx);
        }
        let tab = self.device_tab;
        let mut page = div().child(Self::heading("Devices", cx)).child(self.render_device_tabs(cx));
        let error = self.device_error.clone().or_else(|| match self.device_state.as_ref().map(|s| &s.login) {
            Some(remote::Login::Failed(err)) => Some(err.clone()),
            _ => None,
        });
        if let Some(error) = error {
            page = page.child(Self::error_banner(error, cx));
        }
        // Devices asking to connect, on every tab: accepting is all it takes.
        for (ix, request) in self.device_state.iter().flat_map(|s| s.requests.iter().cloned()).enumerate() {
            page = page.child(self.render_request(ix, request, cx));
        }
        match tab {
            DeviceTab::Account => page.child(self.render_account_connection(window, cx)),
            DeviceTab::Ssh => page.child(self.render_ssh_servers(window, cx)),
            DeviceTab::Script => page.child(self.render_script_connection(cx)),
        }
        .into_any_element()
    }

    /// A device asking to connect: its name and the security code its
    /// screen shows too, to accept or decline.
    pub(super) fn render_request(&self, ix: usize, request: desktop_devices::PairRequest, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let (decline, accept) = (request.public_key.clone(), request.public_key.clone());
        div()
            .mt_4()
            .p_3()
            .rounded_lg()
            .bg(theme.primary.opacity(0.08))
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .text_size(TEXT)
                    .child(div().font_weight(FontWeight::MEDIUM).child(tf("{name} asks to connect to this device", &[("name", request.name.clone())])))
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .child(tf("Security code: {code} (the same on both screens)", &[("code", request.code.clone())])),
                    ),
            )
            .child(
                Button::new(("decline-request", ix))
                    .ghost()
                    .app_label(t("Decline"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.device_action(device_call("devices.decline", json!({ "key": decline })), cx);
                    })),
            )
            .child(
                Button::new(("accept-request", ix))
                    .primary()
                    .app_label(t("Accept"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.device_action(device_call("devices.accept", json!({ "key": accept })), cx);
                    })),
            )
    }

    /// A tab's first line: what it is for, and its one action.
    pub(super) fn tab_toolbar(text: SharedString, action: impl Into<Option<Button>>, cx: &App) -> Div {
        div()
            .mt_2()
            .py_3()
            // As tall with a button as without, so the tabs line up.
            .min_h(px(56.))
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().text_size(TEXT).text_color(cx.theme().muted_foreground).child(text))
            .children(action.into())
    }

    /// The tab bar under the Devices heading.
    pub(super) fn render_device_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        div()
            .flex()
            .items_end()
            .gap_5()
            .border_b_1()
            .border_color(theme.border)
            .children(DeviceTab::ALL.into_iter().map(|tab| {
                let selected = self.device_tab == tab;
                div()
                    .id(tab.label())
                    .pb_2()
                    // Over the bar's own rule, so the selected tab's line replaces it.
                    .mb(px(-1.))
                    .border_b_2()
                    .border_color(if selected { theme.primary } else { gpui_kit::transparent_black() })
                    .text_size(TEXT)
                    .font_weight(if selected { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if selected { theme.foreground } else { theme.muted_foreground })
                    .cursor_pointer()
                    .when(!selected, |this| this.hover(|this| this.text_color(theme.foreground)))
                    .child(t(tab.label()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.device_tab = tab;
                        if matches!(tab, DeviceTab::Account | DeviceTab::Script) {
                            this.load_devices(cx);
                        }
                        cx.notify();
                    }))
            }))
    }

    pub(super) fn error_banner(error: String, cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .my_2()
            .p_3()
            .rounded_lg()
            .bg(theme.danger.opacity(0.08))
            .text_size(TEXT)
            .text_color(theme.danger)
            .child(error)
    }

    pub(super) fn subheading(title: &'static str, cx: &App) -> Div {
        div()
            .mt_6()
            .mb_1()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .text_size(TEXT)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().foreground)
                    .child(t(title)),
            )
    }

    /// Related rows grouped in a rounded card. Rows draw a rule under
    /// themselves; the card hides the last one against its own border.
    pub(super) fn card(content: impl IntoElement, cx: &App) -> Div {
        let theme = cx.theme();
        div()
            .mt_2()
            .rounded_xl()
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary.opacity(0.35))
            .px(CARD_PADDING)
            .overflow_hidden()
            .child(div().mb(px(-1.)).child(content))
    }

    pub(super) fn status_dot(color: Hsla) -> impl IntoElement {
        div().size(px(8.)).flex_none().rounded_full().bg(color)
    }

    pub(super) fn render_account_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let busy = self.busy;
        let measuring = self.measuring;
        let Some(state) = &self.device_state else {
            return Self::tab_toolbar(t("Loading…").into(), None, cx).into_any_element();
        };
        let status = state.account.clone();
        let pending_login = state.login == remote::Login::Pending;
        let me = self
            .devices
            .as_ref()
            .and_then(|d| d.as_ref().ok())
            .and_then(|d| d.iter().find(|d| d.is_self).cloned());
        let name = me.as_ref().map(|d| d.name.clone()).unwrap_or_else(remote::this_name);
        let self_id = me.as_ref().map(|d| d.id.clone()).unwrap_or_else(|| remote::SELF_ID.to_string());
        let online = status.as_ref().is_some_and(|s| s.host == remote::HostStatus::On);

        let mut card = div();
        let mut notes = div();

        // Name and account, with the one action on the account.
        let name_cell: AnyElement = if self.renaming.as_deref() == Some(self_id.as_str()) {
            self.rename_editor(cx)
        } else {
            let id = self_id.clone();
            let current = name.clone();
            div()
                .id("self-name")
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .child(div().text_size(TEXT).font_weight(FontWeight::MEDIUM).child(name.clone()))
                .child(Icon::new(IconName::Pencil).size(ICON).text_color(theme.muted_foreground))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.start_rename(id.clone(), current.clone(), window, cx)
                }))
                .into_any_element()
        };
        let account_text: Option<String> = match &status {
            Some(status) => Some(tf(
                "Signed in · {account}",
                &[("account", status.account.clone().unwrap_or_else(|| status.server.clone()))],
            )),
            None if !ACCOUNTS => None,
            None if pending_login => Some(t("Waiting for you to approve in the browser…").into()),
            None => Some(t("Not signed in").into()),
        };
        let actions: AnyElement = match (&status, &self.confirm) {
            (Some(_), Some(Confirm::SignOut)) => div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(TEXT)
                        .text_color(theme.muted_foreground)
                        .child(t("Sign out? Devices in the account can no longer reach this one.")),
                )
                .child(
                    Button::new("cancel-sign-out")
                        .ghost()
                        .app_label(t("Cancel"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirm = None;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("confirm-sign-out")
                        .primary()
                        .app_label(t("Sign out"))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.device_action(device_call("devices.sign_out", json!({})), cx)
                        })),
                )
                .into_any_element(),
            (Some(_), _) => Button::new("sign-out")
                .outline()
                .app_label(t("Sign out"))
                .disabled(busy)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.confirm = Some(Confirm::SignOut);
                    cx.notify();
                }))
                .into_any_element(),
            // Without accounts there is nothing to sign in to.
            (None, _) if !ACCOUNTS => div().into_any_element(),
            (None, _) => div()
                .flex()
                .items_center()
                .gap_2()
                .when(pending_login, |this| {
                    this.child(
                        Button::new("cancel-sign-in")
                            .ghost()
                            .app_label(t("Cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.device_action(device_call("devices.cancel_login", json!({})), cx);
                            })),
                    )
                })
                .child(
                    Button::new("sign-in")
                        .primary()
                        .app_label(if pending_login { t("Open the browser again") } else { t("Sign in to Codey Server") })
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.sign_in_browser(cx))),
                )
                .into_any_element(),
        };
        card = card.child(
            div()
                .py_3()
                .flex()
                .items_center()
                .gap_3()
                .border_b_1()
                .border_color(theme.border.opacity(0.6))
                .child(Self::status_dot(if online { theme.success } else { theme.muted_foreground.opacity(0.4) }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(name_cell)
                        .when_some(account_text, |this, text| {
                            this.child(div().text_size(TEXT).text_color(theme.muted_foreground).child(text))
                        }),
                )
                .child(actions),
        );
        if let Some(remote::Status { host: remote::HostStatus::Failed(err), .. }) = &status {
            notes = notes.child(Self::error_banner(tf("Not reachable through the account: {err}", &[("err", err.to_string())]), cx));
        }

        // Self-hosted Codey Server URL row (editable while signed out; shows active relay when signed in).
        let server_hint = if let Some(st) = &status {
            tf("Connected to {url}. Sign out to switch servers.", &[("url", st.server.clone())])
        } else if self.site_url_saved {
            t("Saved. Browser sign-in and remote install scripts will use this server.").into()
        } else {
            t("Enter your self-hosted codey-server URL (e.g. https://codey.example.com).").into()
        };
        let server_control: AnyElement = if let Some(st) = &status {
            div()
                .text_size(TEXT)
                .font_family(theme.mono_font_family.clone())
                .text_color(theme.muted_foreground)
                .child(st.server.clone())
                .into_any_element()
        } else {
            let input = self.site_url_input.clone();
            div()
                .flex()
                .items_center()
                .gap_2()
                .when_some(input, |this, input| {
                    this.child(div().w(px(230.)).child(Input::new(&input).text_size(TEXT)))
                })
                .child(
                    Button::new("save-site-url")
                        .outline()
                        .app_label(if self.site_url_saved { t("Saved") } else { t("Save") })
                        .on_click(cx.listener(|this, _, _, cx| this.save_site_url(cx))),
                )
                .into_any_element()
        };
        card = card.child(Self::row("Relay server URL", Some(server_hint), server_control, cx));
        if let Some(err) = &self.site_url_error {
            notes = notes.child(Self::error_banner(err.clone(), cx));
        }

        let sharing = state.hosting;
        card = card.child(Self::row(
            "Share this machine",
            Some(if sharing {
                t("Your other devices can run agents and see threads here while the Codey background service is running.").into()
            } else {
                t("Your other devices cannot run agents here or see its threads.").into()
            }),
            Switch::new("share-agents")
                .checked(sharing)
                .on_click(cx.listener(|this, on: &bool, _, cx| {
                    this.device_action(device_call("devices.set_hosting", json!({ "enabled": on })), cx);
                }))
                .into_any_element(),
            cx,
        ));

        let verified = state.verified;
        if ACCOUNTS && status.is_some() && verified > 0 {
            card = card.child(Self::row(
                "Only end-to-end encrypted devices",
                Some(t("Devices in the account that are not connected by code can no longer reach this one. Encrypted ones keep working, directly or through the cloud.").into()),
                Switch::new("strict")
                    .checked(state.strict)
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        this.device_action(device_call("devices.set_strict", json!({ "enabled": on })), cx);
                    }))
                    .into_any_element(),
                cx,
            ));
        }

        // The authorization code another device pastes to connect.
        // A fresh code on every copy, good for ten minutes.
        let hint = match state.invite_left {
            Some(left) => tf(
                "Copied. Paste it into “Connect a device” on your other machine within {minutes} min.",
                &[("minutes", left.as_secs().div_ceil(60).max(1).to_string())],
            ),
            None => t("Copy a code and paste it into “Connect a device” on your other machine; it works for 10 minutes.").to_string(),
        };
        card = card.child(Self::row(
            "Authorization code",
            Some(hint),
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Button::new("invite-qr")
                        .outline()
                        .app_icon(crate::icons::qr_code())
                        .app_label(t("QR code"))
                        .on_click(cx.listener(|this, _, window, cx| this.show_invite_qr(window, cx))),
                )
                .child(
                    Button::new("copy-invite")
                        .outline()
                        .app_icon(if self.copied { IconName::Check } else { IconName::Copy })
                        .app_label(if self.copied { t("Copied") } else { t("Copy") })
                        .on_click(cx.listener(|this, _, _, cx| this.copy_invite(cx))),
                )
                .into_any_element(),
            cx,
        ));

        let other_devices: Option<Result<Vec<remote::Device>, String>> = self.devices.as_ref().map(|res| {
            res.as_ref()
                .map(|devices| {
                    let mut list: Vec<remote::Device> = devices
                        .iter()
                        .filter(|d| !d.is_self && !d.ssh)
                        .cloned()
                        .collect();
                    list.sort_by(|a, b| {
                        (!a.online(), a.name.to_lowercase()).cmp(&(!b.online(), b.name.to_lowercase()))
                    });
                    list
                })
                .map_err(Clone::clone)
        });
        let device_count = other_devices.as_ref().and_then(|res| res.as_ref().ok()).map_or(0, Vec::len);
        let devices_title = tf("Connected devices ({n})", &[("n", device_count.to_string())]);
        let devices_header = div()
            .mt_6()
            .mb_1()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_size(TEXT)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(devices_title),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("refresh-devices")
                            .outline()
                            .app_icon(IconName::RefreshCw)
                            .app_label(if measuring { t("Measuring…") } else { t("Refresh") })
                            .disabled(measuring)
                            .on_click(cx.listener(|this, _, _, cx| this.refresh_now(cx))),
                    )
                    .child(
                        Button::new("connect-device")
                            .outline()
                            .app_icon(IconName::Plus)
                            .app_label(t("Connect a device"))
                            .disabled(self.link.is_some())
                            .on_click(cx.listener(|this, _, window, cx| this.open_connect(window, cx))),
                    ),
            );

        let devices_body: AnyElement = match other_devices {
            None => Self::card(
                div().py_3().text_size(TEXT).text_color(theme.muted_foreground).child(t("Loading…")),
                cx,
            )
            .into_any_element(),
            Some(Err(err)) => Self::error_banner(err, cx).into_any_element(),
            Some(Ok(devices)) => {
                if devices.is_empty() {
                    Self::card(
                        div()
                            .py_3()
                            .text_size(TEXT)
                            .text_color(theme.muted_foreground)
                            .child(if ACCOUNTS {
                                t("No connected devices yet. Sign in with the same codeany.ai account on another device, or click Connect a device to pair with an authorization code.")
                            } else {
                                t("No other devices yet. Copy the authorization code on another machine, then use Connect a device here.")
                            }),
                        cx,
                    )
                    .into_any_element()
                } else {
                    Self::card(
                        div()
                            .flex()
                            .flex_col()
                            .children(devices.into_iter().enumerate().map(|(ix, device)| self.render_device(ix, device, cx))),
                        cx,
                    )
                    .into_any_element()
                }
            }
        };

        div()
            .child(Self::tab_toolbar(
                t("Sign in with the same codeany.ai account or pair with an authorization code to use agents across your devices.").into(),
                None,
                cx,
            ))
            .child(Self::card(card, cx))
            .child(notes)
            .child(devices_header)
            .when(self.link.is_some(), |this| this.child(div().mt_2().child(self.render_link(window, cx))))
            .child(devices_body)
            .into_any_element()
    }

    pub(super) fn rename_editor(&self, cx: &mut Context<Self>) -> AnyElement {
        let input = self.name_input.clone();
        div()
            .flex()
            .items_center()
            .gap_2()
            .when_some(input, |this, input| this.child(div().w(px(200.)).child(Input::new(&input).text_size(TEXT))))
            .child(
                Button::new("save-name")
                    .primary()
                    .app_label(t("Save"))
                    .on_click(cx.listener(|this, _, _, cx| this.save_rename(cx))),
            )
            .child(
                Button::new("cancel-name")
                    .ghost()
                    .app_label(t("Cancel"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.renaming = None;
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    pub(super) fn render_link(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let close_label = match &self.link {
            Some(Link::Connect { connected: true, .. }) => t("Done"),
            _ => t("Cancel"),
        };
        let close = Button::new("close-link")
            .ghost()
            .app_label(close_label)
            .on_click(cx.listener(|this, _, _, cx| this.close_link(cx)));
        let mut panel = div()
            .my_2()
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary.opacity(0.4))
            .flex()
            .flex_col()
            .gap_3();
        let muted = |text: String| div().text_size(TEXT).text_color(theme.muted_foreground).child(text);
        match &self.link {
            Some(Link::Connect { contacting, offer, connected, error }) => {
                panel = panel.child(div().text_size(TEXT).font_weight(FontWeight::SEMIBOLD).child(t("Connect a device")));
                match (offer, connected) {
                    (Some(offer), true) => {
                        panel = panel.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_size(TEXT)
                                .child(Icon::new(IconName::CircleCheck).size(ICON).text_color(theme.success))
                                .child(tf("Connected to {name}. Its threads show up in the sidebar when it shares them.", &[("name", offer.name.clone())])),
                        );
                    }
                    (Some(offer), false) => {
                        panel = panel
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_size(TEXT)
                                    .child(Icon::new(IconName::LoaderCircle).size(ICON).text_color(theme.muted_foreground))
                                    .child(tf(
                                        "Asked {name} to connect. Waiting for someone there to accept in Settings → Devices…",
                                        &[("name", offer.name.clone())],
                                    )),
                            )
                            .child(muted(tf("Security code: {code} (the same on both screens)", &[("code", offer.code.clone())])));
                    }
                    (None, _) if *contacting => {
                        panel = panel.child(muted(t("Contacting the other device…").into()));
                    }
                    (None, _) => {
                        let input = self.auth_input.clone();
                        panel = panel
                            .child(muted(
                                t("Paste the other device's authorization code (Settings → Devices on that machine).").into(),
                            ))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .when_some(input, |this, input| {
                                        this.child(div().flex_1().child(Input::new(&input).text_size(TEXT)))
                                    })
                                    .child(
                                        Button::new("submit-connect")
                                            .primary()
                                            .app_label(t("Next"))
                                            .on_click(cx.listener(|this, _, _, cx| this.submit_connect(cx))),
                                    ),
                            );
                    }
                }
                if let Some(error) = error {
                    panel = panel.child(div().text_size(TEXT).text_color(theme.danger).child(error.clone()));
                }
            }
            None => {}
        }
        panel.child(div().flex().justify_end().child(close)).into_any_element()
    }

    pub(super) fn render_device(&self, ix: usize, device: remote::Device, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let busy = self.busy;
        let paired = device.paired();
        let pending = device.pending();

        let name_cell: AnyElement = if self.renaming.as_deref() == Some(device.id.as_str()) {
            self.rename_editor(cx)
        } else {
            let id = device.id.clone();
            let current = device.name.clone();
            div()
                .id(("device-name", ix))
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .child(div().text_size(TEXT).font_weight(FontWeight::MEDIUM).child(device.name.clone()))
                .child(Icon::new(IconName::Pencil).size(ICON).text_color(theme.muted_foreground.opacity(0.6)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.start_rename(id.clone(), current.clone(), window, cx)
                }))
                .into_any_element()
        };

        // How it is doing. The app is named only when it is not Codey (a
        // Termany in the same account); how it is reached shows in the
        // encryption badge and the round trips.
        let mut detail: Vec<String> = Vec::new();
        match device.app.as_deref() {
            None | Some("codey") | Some("codeany") => {}
            Some("termany") => detail.push("Termany".into()),
            Some(other) => detail.push(other.into()),
        }
        if device.shared {
            match &device.owner_name {
                Some(owner) => detail.push(tf("Team shared · {owner}", &[("owner", owner.clone())])),
                None => detail.push(t("Team shared").into()),
            }
        }
        if let Some(os) = &device.os {
            let label = match os.as_str() {
                "macos" | "darwin" => "macOS",
                "windows" => "Windows",
                "ubuntu" => "Ubuntu",
                "debian" => "Debian",
                "arch" => "Arch Linux",
                other => other,
            };
            detail.push(label.into());
        }
        if pending {
            detail.push(t("waiting for it to accept").into());
        } else if device.requires_pairing {
            detail.push(t("only accepts end-to-end encrypted devices").into());
        } else if !device.online() {
            detail.push(match device.last_seen_at {
                Some(_) if device.via_account => t("offline").into(),
                _ if !device.via_account => t("not reachable on this network").into(),
                _ => t("offline").into(),
            });
        } else if device.shares {
            detail.push(t("shares agents and threads").into());
        } else {
            detail.push(t("not sharing").into());
        }
        if let Some(version) = &device.version {
            detail.push(format!("v{version}"));
        } else if device.online()
            && device.shares
            && !device.ssh
            && !device.self_update
            && !crate::desktop_core::client::supports_bots(&device.id)
        {
            detail.push(t("older version — update on server").into());
        }

        // Both ways to it, as round trips: LAN 3 ms · Cloud 180 ms.
        // A device of the account that is not paired shows its direct way
        // only while it answers there: most are on another network.
        let mut routes = Vec::new();
        if !pending && (paired || device.direct_ok()) {
            let direct = device.direct.as_ref();
            let network = direct
                .and_then(|d| d.endpoint.as_ref())
                .map(|e| e.kind.label())
                .unwrap_or(t("Direct"));
            routes.push((
                match direct.and_then(|d| d.rtt_ms) {
                    Some(ms) => format!("{network} {ms} ms"),
                    None => format!("{network} —"),
                },
                device.uses_direct(),
            ));
        }
        if device.via_account && device.account_online {
            let direct_in_use = device.uses_direct();
            routes.push((
                match device.relay_rtt {
                    Some(ms) => tf("Cloud {ms} ms", &[("ms", ms.to_string())]),
                    None => t("Cloud —").into(),
                },
                !direct_in_use,
            ));
        }
        let direct_note = device
            .direct
            .as_ref()
            .filter(|d| paired && d.rtt_ms.is_none())
            .and_then(|d| d.note.clone());

        // End-to-end encryption, as one switch.
        let e2e: Option<AnyElement> = if pending {
            None
        } else if paired {
            let key = device.peer.as_ref().map(|p| p.public_key.clone()).unwrap_or_default();
            Some(
                Button::new(("e2e-on", ix))
                    .ghost()
                    .app_icon(IconName::Lock)
                    .app_label(t("End-to-end encrypted"))
                    .disabled(!device.via_account)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.confirm = Some(Confirm::Unpair(key.clone()));
                        cx.notify();
                    }))
                    .into_any_element(),
            )
        } else if device.via_account && (device.account_online || device.requires_pairing) && matches!(device.app.as_deref(), Some("codey") | Some("codeany")) {
            let id = device.id.clone();
            Some(
                Button::new(("e2e-off", ix))
                    .outline()
                    .app_icon(IconName::LockOpen)
                    .app_label(t("Turn on end-to-end encryption"))
                    .on_click(cx.listener(move |this, _, _, cx| this.connect_device(id.clone(), cx)))
                    .into_any_element(),
            )
        } else {
            None
        };

        let confirm = self.confirm.clone();
        let peer_key = device.peer.as_ref().map(|p| p.public_key.clone());
        let (actions, confirmation) = match (&confirm, &peer_key) {
            (Some(Confirm::Unpair(key)), Some(mine)) if key == mine => {
                let key = key.clone();
                let question = if device.via_account {
                    tf("Turn off end-to-end encryption with {name}? It stays reachable through the account.", &[("name", device.name.clone())])
                } else {
                    tf("Remove {name}? It can no longer reach this device, nor this device it.", &[("name", device.name.clone())])
                };
                let confirmation = self.confirm_row(
                    ix,
                    question,
                    cx.listener(move |this, _, _, cx| {
                        this.device_action(device_call("devices.unpair", json!({ "key": key })), cx);
                    }),
                    cx,
                );
                (None, Some(confirmation))
            }
            (Some(Confirm::Revoke(id)), _) if *id == device.id => {
                let id = id.clone();
                let confirmation = self.confirm_row(
                    ix,
                    tf("Remove {name} from the account? It has to sign in again to come back.", &[("name", device.name.clone())]),
                    cx.listener(move |this, _, _, cx| this.device_action(device_call("devices.revoke", json!({ "id": id })), cx)),
                    cx,
                );
                (None, Some(confirmation))
            }
            _ => {
                let mut row = div().flex().items_center().gap_1();
                if let Some(key) = peer_key.clone().filter(|_| !device.via_account || pending) {
                    row = row.child(
                        Button::new(("remove-peer", ix))
                            .ghost()
                            .app_label(if pending { t("Cancel") } else { t("Remove") })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if pending {
                                    this.device_action(device_call("devices.unpair", json!({ "key": key })), cx);
                                } else {
                                    this.confirm = Some(Confirm::Unpair(key.clone()));
                                    cx.notify();
                                }
                            })),
                    );
                }
                if device.via_account {
                    let id = device.id.clone();
                    row = row.child(
                        Button::new(("revoke-device", ix))
                            .ghost()
                            .app_icon(IconName::Trash)
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.confirm = Some(Confirm::Revoke(id.clone()));
                                cx.notify();
                            })),
                    );
                }
                (Some(row), None)
            }
        };

        let update_state = self.remote_updates.get(&device.id).cloned();
        let target_version = self.latest_server_version.as_deref().unwrap_or(env!("CARGO_PKG_VERSION"));
        let update_available = device.online()
            && device.shares
            && !device.ssh
            && device.self_update
            && device
                .version
                .as_deref()
                .is_some_and(|v| crate::server_updater::newer(target_version, v));
        let mut update_error: Option<String> = None;
        let remote_update: Option<AnyElement> = match update_state {
            Some(RemoteUpdateState::Updating) => Some(
                Button::new(("update-device", ix))
                    .outline()
                    .disabled(true)
                    .app_label(t("Updating…"))
                    .into_any_element(),
            ),
            Some(RemoteUpdateState::Restarting(version)) => Some(
                div()
                    .text_size(TEXT)
                    .text_color(theme.muted_foreground)
                    .child(tf("Restarting to v{version}…", &[("version", version)]))
                    .into_any_element(),
            ),
            Some(RemoteUpdateState::Scheduled(version)) => Some(
                div()
                    .text_size(TEXT)
                    .text_color(theme.muted_foreground)
                    .child(tf("Will update to v{version} when idle", &[("version", version)]))
                    .into_any_element(),
            ),
            Some(RemoteUpdateState::Failed(err)) => {
                update_error = Some(err);
                let id = device.id.clone();
                Some(
                    Button::new(("update-device", ix))
                        .outline()
                        .app_icon(IconName::RefreshCw)
                        .app_label(t("Retry update"))
                        .on_click(cx.listener(move |this, _, _, cx| this.update_remote_device(id.clone(), cx)))
                        .into_any_element(),
                )
            }
            None if update_available => {
                let id = device.id.clone();
                Some(
                    Button::new(("update-device", ix))
                        .outline()
                        .app_icon(IconName::RefreshCw)
                        .app_label(tf("Update to v{version}", &[("version", target_version.to_string())]))
                        .on_click(cx.listener(move |this, _, _, cx| this.update_remote_device(id.clone(), cx)))
                        .into_any_element(),
                )
            }
            None => None,
        };

        let dot = if device.online() {
            theme.success
        } else if pending {
            theme.warning
        } else {
            theme.muted_foreground.opacity(0.4)
        };
        div()
            .py_3()
            .flex()
            .flex_col()
            .gap_1()
            .border_b_1()
            .border_color(theme.border.opacity(0.6))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(Self::status_dot(dot))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(name_cell)
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .text_size(TEXT)
                                    .text_color(theme.muted_foreground)
                                    .child(detail.join(" · "))
                                    .children(routes.into_iter().map(|(label, used)| {
                                        div()
                                            .px_1p5()
                                            .rounded_md()
                                            .when(used, |this| this.bg(theme.secondary).text_color(theme.foreground))
                                            .child(label)
                                    })),
                            )
                            .when_some(direct_note, |this, note| {
                                this.child(
                                    div()
                                        .text_size(TEXT)
                                        .text_color(theme.muted_foreground.opacity(0.8))
                                        .child(direct_hint(&note)),
                                )
                            })
                            .when_some(update_error, |this, err| {
                                this.child(
                                    div()
                                        .text_size(TEXT)
                                        .text_color(theme.danger)
                                        .child(tf("The update failed: {error}", &[("error", err)])),
                                )
                            }),
                    )
                    .when_some(remote_update, |this, btn| this.child(btn))
                    .when_some(e2e, |this, e2e| this.child(e2e))
                    .when_some(actions, |this, actions| this.child(actions)),
            )
            .when_some(confirmation, |this, confirmation| this.child(confirmation))
            .into_any_element()
    }

    pub(super) fn confirm_row(
        &self,
        ix: usize,
        question: String,
        on_confirm: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .pt_2()
            .child(div().text_size(TEXT).text_color(cx.theme().muted_foreground).child(question))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new(("confirm-cancel", ix))
                            .ghost()
                            .app_label(t("Cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirm = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("confirm-ok", ix))
                            .primary()
                            .app_label(t("Confirm"))
                            .on_click(on_confirm),
                    ),
            )
    }
}
