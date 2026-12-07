//! Shortcuts, About, updates, and sibling products settings sections.

use super::*;

impl Settings {
    pub(super) fn render_shortcuts(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let conflicts = keymap::conflicts(cx);
        let mut page = div().child(
            div()
                .flex()
                .items_start()
                .justify_between()
                .child(Self::heading("Shortcuts", cx))
                .when(keymap::any_custom(cx), |this| {
                    this.child(
                        Button::new("reset-shortcuts")
                            .ghost()
                            .small()
                            .app_label(t("Reset all"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.stop_recording(cx);
                                keymap::reset_all(cx);
                                cx.notify();
                            })),
                    )
                }),
        );
        page = page.child(
            div()
                .text_size(TEXT)
                .text_color(theme.muted_foreground)
                .child(t("Click a shortcut, then press the new keys. Esc cancels.")),
        );
        for group in keymap::Group::ALL {
            let mut rows = div();
            for shortcut in keymap::SHORTCUTS.iter().filter(|s| s.group == group) {
                let id = shortcut.id;
                let recording = self.recording == Some(id);
                let conflict = conflicts.get(id).copied();
                let keys = keymap::keys(id, cx).iter().map(|k| keymap::display(k)).collect::<Vec<_>>().join(" / ");
                let chip = Self::key_chip(if recording { t("Press keys…").to_string() } else { keys }, cx)
                    .id(id)
                    .cursor_pointer()
                    .hover(|this| this.bg(theme.list_hover))
                    .when(recording, |this| this.border_color(theme.primary).text_color(theme.primary))
                    .when(conflict.is_some() && !recording, |this| this.text_color(theme.danger))
                    .on_click(cx.listener(move |this, _, _, cx| this.start_recording(id, cx)));
                let control = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(keymap::is_custom(id, cx) && !recording, |this| {
                        this.child(
                            Button::new(("reset-shortcut", keymap::SHORTCUTS.iter().position(|s| s.id == id).unwrap_or(0)))
                                .ghost()
                                .small()
                                .app_label(t("Reset"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.stop_recording(cx);
                                    keymap::set(id, None, cx);
                                    cx.notify();
                                })),
                        )
                    })
                    .child(chip)
                    .into_any_element();
                let hint = conflict.map(|other| tf("Also used by “{name}”", &[("name", t(other).to_string())]));
                rows = rows.child(Self::row(shortcut.label, hint, control, cx));
            }
            page = page.child(Self::subheading(group.label(), cx)).child(Self::card(rows, cx));
        }
        let mut fixed = div();
        for (keys, label) in FIXED_SHORTCUTS {
            fixed = fixed.child(Self::row(label, None, Self::key_chip(t(keys).to_string(), cx).into_any_element(), cx));
        }
        page.child(Self::subheading("Composer and model menu", cx))
            .child(Self::card(fixed, cx))
            .into_any_element()
    }

    pub(super) fn render_about(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        // The updater runs in the released app only (Sparkle in the bundle,
        // or a release build on Windows and Linux).
        let update = cx
            .try_global::<crate::updater::AvailableUpdate>()
            .map(|update| update.0.clone());
        if update.is_some() && self._update_watch.is_none() {
            self._update_watch = Some(cx.observe_global::<crate::updater::AvailableUpdate>(|_, cx| cx.notify()));
        }
        let update_row: AnyElement = match update {
            Some(Some(version)) => Button::new("install-update")
                .primary()
                .small()
                .app_label(tf("Update to v{version}", &[("version", version)]))
                .on_click(|_, _, cx| crate::updater::check(cx))
                .into_any_element(),
            Some(None) => Button::new("check-updates")
                .outline()
                .small()
                .app_label(t("Check for Updates"))
                .on_click(|_, _, cx| crate::updater::check(cx))
                .into_any_element(),
            None => div()
                .text_size(TEXT)
                .text_color(theme.muted_foreground)
                .child(t("Automatic updates are available in the released app."))
                .into_any_element(),
        };
        // Windows and Linux install updates themselves: say how it goes.
        #[cfg(not(target_os = "macos"))]
        let update_row: AnyElement = {
            use crate::updater::{Activity, UpdateActivity};
            let activity = cx.try_global::<UpdateActivity>().map(|a| a.0.clone()).unwrap_or(Activity::Idle);
            if cx.has_global::<UpdateActivity>() && self._update_activity_watch.is_none() {
                self._update_activity_watch = Some(cx.observe_global::<UpdateActivity>(|_, cx| cx.notify()));
            }
            let (note, color): (Option<String>, Hsla) = match &activity {
                Activity::Checking => (Some(t("Checking for updates…").into()), theme.muted_foreground),
                Activity::UpToDate => (Some(t("Codey is up to date.").into()), theme.muted_foreground),
                Activity::Downloading => (Some(t("Downloading the update…").into()), theme.muted_foreground),
                Activity::Installing => (Some(t("Installing the update…").into()), theme.muted_foreground),
                Activity::Failed(error) => (Some(tf("The update failed: {error}", &[("error", error.clone())])), theme.danger),
                Activity::Idle => (None, theme.muted_foreground),
            };
            let working = matches!(activity, Activity::Checking | Activity::Downloading | Activity::Installing);
            div()
                .flex()
                .items_center()
                .gap_3()
                .when(!working, |this| this.child(update_row))
                .when_some(note, |this, note| this.child(div().text_size(TEXT).text_color(color).child(note)))
                .into_any_element()
        };
        let links = ABOUT_LINKS.iter().enumerate().map(|(ix, (label, url))| {
            let url = *url;
            div()
                .id(("about-link", ix))
                .px(px(14.))
                .py(px(11.))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_size(TEXT)
                .cursor_pointer()
                .when(ix + 1 < ABOUT_LINKS.len(), |this| this.border_b_1().border_color(theme.border))
                .hover(|this| this.bg(theme.list_hover))
                .child(t(label))
                .child(Icon::new(IconName::ExternalLink).size(ICON).text_color(theme.muted_foreground))
                .on_click(move |_, _, cx| cx.open_url(url))
        });
        let pending_upgrade = cx
            .try_global::<crate::desktop_core::ServiceUpgradeStatus>()
            .and_then(|status| status.0.clone());
        if cx.has_global::<crate::desktop_core::ServiceUpgradeStatus>()
            && self._service_upgrade_watch.is_none()
        {
            self._service_upgrade_watch = Some(
                cx.observe_global::<crate::desktop_core::ServiceUpgradeStatus>(|_, cx| cx.notify()),
            );
        }
        let pending_upgrade_row: Option<AnyElement> = pending_upgrade.map(|pending| {
            let note = if pending.switching {
                tf(
                    "Switching background service to v{version}…",
                    &[("version", pending.target_version.clone())],
                )
            } else {
                tf(
                    "Updated to v{version}. The background service will switch automatically after active tasks finish.",
                    &[("version", pending.target_version.clone())],
                )
            };
            div()
                .mb(px(14.))
                .px(px(12.))
                .py(px(10.))
                .border_1()
                .border_color(theme.border)
                .rounded_lg()
                .bg(theme.secondary.opacity(0.4))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(TEXT)
                        .text_color(theme.muted_foreground)
                        .child(note),
                )
                .when(!pending.switching, |this| {
                    this.child(
                        Button::new("about-restart-service-now")
                            .outline()
                            .small()
                            .app_label(t("Restart Now"))
                            .on_click(|_, _, cx| crate::hub_view::restart_service_now(cx)),
                    )
                })
                .into_any_element()
        });
        div()
            .child(Self::heading("About", cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .child(img(logo()).size(px(52.)).rounded(px(12.)).flex_none())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_size(px(18.)).font_weight(FontWeight::BOLD).child("Codey"))
                            .child(
                                div()
                                    .text_size(TEXT)
                                    .text_color(theme.muted_foreground)
                                    .child(tf("Version {version}", &[("version", env!("CARGO_PKG_VERSION").to_string())])),
                            ),
                    ),
            )
            // A row, so the button keeps its own width.
            .child(div().mt(px(10.)).mb(px(14.)).flex().child(update_row))
            .when_some(pending_upgrade_row, |this, row| this.child(row))
            .child(
                div()
                    .mb(px(18.))
                    .text_size(TEXT)
                    .text_color(theme.muted_foreground)
                    .child(t("A local-first coding agent.")),
            )
            .child(
                // The same card as the other pages.
                div()
                    .overflow_hidden()
                    .border_1()
                    .border_color(theme.border)
                    .rounded_xl()
                    .bg(theme.secondary.opacity(0.35))
                    .children(links),
            )
            .into_any_element()
    }

    pub(super) fn render_products(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let total = self.products.len();
        let rows = self.products.iter().enumerate().map(|(ix, product)| {
            let url = crate::products::product_link(product, "codey-desktop");
            let icon: AnyElement = if let Some(path) = self.product_icons.get(&product.id) {
                img(path.clone())
                    .size(px(40.))
                    .rounded(px(10.))
                    .object_fit(ObjectFit::Cover)
                    .flex_none()
                    .into_any_element()
            } else {
                let initial = product
                    .name
                    .chars()
                    .next()
                    .unwrap_or('?')
                    .to_ascii_uppercase()
                    .to_string();
                div()
                    .size(px(40.))
                    .rounded(px(10.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(theme.primary.opacity(0.14))
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.primary)
                    .child(initial)
                    .into_any_element()
            };
            div()
                .id(("product-link", ix))
                .px(px(16.))
                .py(px(14.))
                .flex()
                .items_center()
                .gap(px(14.))
                .cursor_pointer()
                .when(ix + 1 < total, |this| {
                    this.border_b_1().border_color(theme.border.opacity(0.6))
                })
                .hover(|this| this.bg(theme.list_hover))
                .child(icon)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(TEXT)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(product.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(TEXT)
                                .text_color(theme.muted_foreground)
                                .child(product.localized_summary().to_string()),
                        ),
                )
                .child(
                    Icon::new(IconName::SquareArrowOutUpRight)
                        .size(ICON)
                        .text_color(theme.muted_foreground)
                        .flex_none(),
                )
                .on_click(move |_, _, cx| cx.open_url(&url))
        });

        div()
            .child(Self::heading("More from Us", cx))
            .child(
                div()
                    .mb_3()
                    .text_size(TEXT)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.foreground)
                    .child(t("Our Other Apps")),
            )
            .child(
                div()
                    .overflow_hidden()
                    .border_1()
                    .border_color(theme.border)
                    .rounded_xl()
                    .bg(theme.secondary.opacity(0.35))
                    .children(rows),
            )
            .into_any_element()
    }
}
