//! Preview surface toolbar and content renderers (Markdown, CSV, image, binary summary).

use super::*;

impl PreviewSurface {
    pub(super) fn render_toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let is_local = self.machine.is_none();
        let supports_toggle = self.kind.supports_toggle() && matches!(self.content, ContentState::Text { .. });
        let is_text = matches!(self.content, ContentState::Text { .. });
        let can_browser = !matches!(self.content, ContentState::Loading | ContentState::Error(_))
            && (is_local || !matches!(self.content, ContentState::Binary { .. }));
        let can_editor = self.kind.can_open_in_editor();
        let copied = self.feedback == Some(ActionFeedback::Copied);
        let saved = self.feedback == Some(ActionFeedback::Saved);
        let preview_entity = cx.entity().downgrade();
        let more_entity = preview_entity.clone();
        let file_name = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.path.display().to_string());
        let ext_badge = self
            .path
            .extension()
            .and_then(|e| e.to_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_uppercase());
        let size_label = self.size_label();

        div()
            .h(px(40.))
            .flex_none()
            .px_2()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .pl_1()
                            .truncate()
                            .text_size(TEXT)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(file_name),
                    )
                    .when_some(ext_badge, |el, badge| {
                        el.child(
                            div()
                                .flex_none()
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .bg(theme.secondary)
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.muted_foreground)
                                .child(badge),
                        )
                    })
                    .when_some(size_label, |this, label| {
                        this.child(
                            div()
                                .flex_none()
                                .text_size(px(12.))
                                .text_color(theme.muted_foreground)
                                .child(label),
                        )
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .when(copied || saved, |this| {
                        this.child(
                            div()
                                .mr_1()
                                .flex()
                                .items_center()
                                .gap(px(3.))
                                .text_size(px(12.))
                                .text_color(theme.success)
                                .child(Icon::new(IconName::Check).size(px(12.)))
                                .child(if saved { t("Saved") } else { t("Copied") }),
                        )
                    })
                    .when(self.dirty && is_text, |this| {
                        this.child(
                            Button::new("preview-save")
                                .primary()
                                .xsmall()
                                .disabled(self.saving)
                                .app_icon(IconName::Save)
                                .app_label(t("Save"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_edits(window, cx);
                                })),
                        )
                    })
                    .when(supports_toggle, |this| {
                        let preview_active = self.mode == ViewMode::Preview;
                        let source_active = self.mode == ViewMode::Source;
                        this.child(
                            div()
                                .mr_1()
                                .flex_none()
                                .p(px(2.))
                                .rounded_md()
                                .bg(theme.secondary)
                                .flex()
                                .items_center()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .id("preview-mode-preview")
                                        .h(px(20.))
                                        .w(px(24.))
                                        .rounded(px(4.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .when(preview_active, |el| {
                                            el.bg(theme.background)
                                                .text_color(theme.foreground)
                                                .shadow_xs()
                                        })
                                        .when(!preview_active, |el| {
                                            el.text_color(theme.muted_foreground)
                                                .hover(|h| h.text_color(theme.foreground))
                                        })
                                        .child(Icon::new(IconName::Eye).size(px(13.)))
                                        .tooltip(|window, cx| {
                                            gpui_kit::component::tooltip::Tooltip::new(t("Preview")).build(window, cx)
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.set_mode(ViewMode::Preview, window, cx);
                                        })),
                                )
                                .child(
                                    div()
                                        .id("preview-mode-source")
                                        .h(px(20.))
                                        .w(px(24.))
                                        .rounded(px(4.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .when(source_active, |el| {
                                            el.bg(theme.background)
                                                .text_color(theme.foreground)
                                                .shadow_xs()
                                        })
                                        .when(!source_active, |el| {
                                            el.text_color(theme.muted_foreground)
                                                .hover(|h| h.text_color(theme.foreground))
                                        })
                                        .child(Icon::new(IconName::Code).size(px(13.)))
                                        .tooltip(|window, cx| {
                                            gpui_kit::component::tooltip::Tooltip::new(t("Source")).build(window, cx)
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.set_mode(ViewMode::Source, window, cx);
                                        })),
                                ),
                        )
                    })
                    .child(
                        Button::new("preview-download")
                            .ghost()
                            .xsmall()
                            .disabled(self.saving)
                            .text_color(if saved { theme.success } else { theme.muted_foreground })
                            .app_icon(if saved { IconName::Check } else { IconName::Download })
                            .on_click(cx.listener(|this, _, window, cx| this.save_as(window, cx)))
                            .app_tooltip(t("Download File")),
                    )
                    .child(
                        Button::new("preview-more")
                            .ghost()
                            .xsmall()
                            .text_color(theme.muted_foreground)
                            .app_icon(IconName::Ellipsis)
                            .dropdown_menu(move |menu, _, _| {
                                let mut menu = menu;
                                if is_text {
                                    let p = more_entity.clone();
                                    menu = menu.item(
                                        crate::style::menu_item_with_icon(t("Copy Content"), IconName::Copy).on_click(
                                            move |_, _, cx| {
                                                let _ = p.update(cx, |this, cx| this.copy_content(cx));
                                            },
                                        ),
                                    );
                                }
                                {
                                    let p = more_entity.clone();
                                    menu = menu.item(
                                        crate::style::menu_item_with_icon(t("Copy Path"), IconName::Copy).on_click(
                                            move |_, _, cx| {
                                                let _ = p.update(cx, |this, cx| this.copy_path(cx));
                                            },
                                        ),
                                    );
                                }
                                {
                                    let p = more_entity.clone();
                                    menu = menu.item(
                                        crate::style::menu_item_with_icon(t("Download File"), IconName::Download)
                                            .on_click(move |_, window, cx| {
                                                let _ = p.update(cx, |this, cx| this.save_as(window, cx));
                                            }),
                                    );
                                }
                                if is_local || can_browser || can_editor {
                                    menu = menu.separator();
                                }
                                if is_local {
                                    let p = more_entity.clone();
                                    menu = menu.item(
                                        crate::style::menu_item_with_icon(reveal_label(), IconName::FolderOpen)
                                            .on_click(move |_, _, cx| {
                                                let _ = p.update(cx, |this, cx| this.reveal_in_finder(cx));
                                            }),
                                    );
                                }
                                if can_browser {
                                    let p = more_entity.clone();
                                    menu = menu.item(
                                        crate::style::menu_item_with_icon(t("Open in Browser"), IconName::Globe)
                                            .on_click(move |_, _, cx| {
                                                let _ = p.update(cx, |this, cx| this.open_in_browser(cx));
                                            }),
                                    );
                                }
                                if can_editor {
                                    let p = more_entity.clone();
                                    menu = menu.item(
                                        crate::style::menu_item_with_icon(t("Open in Editor"), IconName::SquareCode)
                                            .on_click(move |_, window, cx| {
                                                let _ = p.update(cx, |this, cx| this.open_in_editor(window, cx));
                                            }),
                                    );
                                }
                                if is_local {
                                    let p = more_entity.clone();
                                    menu = menu.item(
                                        crate::style::menu_item_with_icon(
                                            t("Open with Default App"),
                                            IconName::ExternalLink,
                                        )
                                        .on_click(move |_, _, cx| {
                                            let _ = p.update(cx, |this, cx| cx.open_with_system(&this.path));
                                        }),
                                    );
                                }
                                let p_reload = more_entity.clone();
                                menu.separator().item(
                                    crate::style::menu_item_with_icon(t("Reload"), IconName::RefreshCw).on_click(
                                        move |_, window, cx| {
                                            let _ = p_reload.update(cx, |this, cx| this.load(false, window, cx));
                                        },
                                    ),
                                )
                            })
                            .on_open_change(move |open, window, cx| {
                                let _ = preview_entity.update(cx, |this, cx| {
                                    this.menu_open = *open;
                                    this.update_webview_visibility(window, cx);
                                });
                            }),
                    ),
            )
    }

    pub(super) fn update_webview_visibility(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(webview) = &self.webview {
            let show = self.active
                && !self.occluded
                && !self.menu_open
                && !window.has_active_dialog(cx)
                && self.kind.uses_webview()
                && self.mode == ViewMode::Preview;
            webview.update(cx, |w, _| {
                if show != w.visible() {
                    if show { w.show() } else { w.hide() }
                }
            });
        }
    }

    fn open_linked_file(&self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.host.clone();
        window.defer(cx, move |window, cx| {
            host.request(Request::File(path), window, cx);
        });
    }

    fn open_linked_url(&self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.host.clone();
        window.defer(cx, move |window, cx| {
            host.request(Request::Url(url), window, cx);
        });
    }

    pub(super) fn render_markdown_preview(&self, text: &str, cx: &mut Context<Self>) -> AnyElement {
        let preview = cx.entity().downgrade();
        let base_dir = self.path.parent().map(Path::to_path_buf);
        let remote = self.machine.is_some();
        let md = crate::style::markdown(
            ("preview-md", self.render_generation),
            text.to_string(),
            cx,
        )
        .selectable(true)
        .on_link_click(move |url, _, window, cx| {
            if let Some(resolved) = crate::style::resolve_file_link(url, base_dir.as_deref(), remote) {
                let path = resolved.path;
                let _ = preview.update(cx, |this, cx| this.open_linked_file(path, window, cx));
            } else if !remote && let Some(path) = crate::style::local_path(url, base_dir.as_deref()) {
                cx.reveal_path(&path);
            } else if remote && (url.starts_with("http://") || url.starts_with("https://")) {
                let target = url.to_string();
                let _ = preview.update(cx, |this, cx| this.open_linked_url(target, window, cx));
            } else {
                cx.open_url(url);
            }
        });
        div()
            .id("preview-markdown-scroll")
            .size_full()
            .overflow_y_scroll()
            .px_6()
            .py_5()
            .child(
                div()
                    .w_full()
                    .max_w(px(760.))
                    .mx_auto()
                    .text_size(TEXT)
                    .line_height(relative(1.65))
                    .child(md),
            )
            .into_any_element()
    }

    pub(super) fn render_csv_preview(&self, rows: &[Vec<String>], cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        if rows.is_empty() {
            return empty_state(t("File is empty"), cx).into_any_element();
        }
        let col_count = rows.iter().map(Vec::len).max().unwrap_or(0);
        let (header, body) = rows.split_first().unwrap();

        div()
            .id("preview-csv-scroll")
            .size_full()
            .overflow_scroll()
            .p_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_full()
                    .rounded(layout::RADIUS)
                    .border_1()
                    .border_color(theme.border)
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .bg(theme.secondary)
                            .border_b_1()
                            .border_color(theme.border)
                            .children((0..col_count).map(|c| {
                                let cell = header.get(c).map(String::as_str).unwrap_or("");
                                div()
                                    .min_w(px(120.))
                                    .max_w(px(320.))
                                    .px_3()
                                    .py_2()
                                    .border_r_1()
                                    .border_color(theme.border.opacity(0.6))
                                    .text_size(TEXT)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(cell.to_string())
                            })),
                    )
                    .children(body.iter().enumerate().map(|(row_ix, row)| {
                        div()
                            .flex()
                            .when(row_ix % 2 == 1, |this| this.bg(theme.secondary.opacity(0.35)))
                            .border_b_1()
                            .border_color(theme.border.opacity(0.4))
                            .children((0..col_count).map(|c| {
                                let cell = row.get(c).map(String::as_str).unwrap_or("");
                                div()
                                    .min_w(px(120.))
                                    .max_w(px(320.))
                                    .px_3()
                                    .py(px(6.))
                                    .border_r_1()
                                    .border_color(theme.border.opacity(0.4))
                                    .text_size(TEXT)
                                    .truncate()
                                    .child(cell.to_string())
                            }))
                    })),
            )
            .into_any_element()
    }

    pub(super) fn render_image_preview(&self, display_path: &Path, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        div()
            .id("preview-image-scroll")
            .size_full()
            .overflow_scroll()
            .p_6()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.secondary.opacity(0.25))
            .child(
                div()
                    .id("preview-image")
                    .max_w_full()
                    .max_h_full()
                    .rounded(layout::RADIUS)
                    .overflow_hidden()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .child(img(display_path.to_path_buf()).max_w_full().max_h_full().object_fit(ObjectFit::Contain))
                    .context_menu(copy_image_menu(display_path.to_path_buf())),
            )
            .into_any_element()
    }

    pub(super) fn render_binary_summary(&self, size: u64, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let name = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string());
        let is_local = self.machine.is_none();
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .px_6()
            .gap(layout::SPACE_3)
            .child(
                div()
                    .size(px(48.))
                    .rounded(px(12.))
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(self.kind.icon()).size(px(22.)).text_color(theme.muted_foreground)),
            )
            .child(
                div()
                    .max_w(px(360.))
                    .text_center()
                    .text_size(TEXT)
                    .font_weight(FontWeight::MEDIUM)
                    .truncate()
                    .child(name),
            )
            .child(
                div()
                    .max_w(px(360.))
                    .text_center()
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .child(format!(
                        "{} · {}",
                        format_bytes(size),
                        t("Binary file preview is not supported")
                    )),
            )
            .child(
                div()
                    .mt_1()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(
                        Button::new("binary-download")
                            .primary()
                            .small()
                            .disabled(self.saving)
                            .app_icon(IconName::Download)
                            .app_label(if is_local { t("Save As…") } else { t("Download") })
                            .on_click(cx.listener(|this, _, window, cx| this.save_as(window, cx))),
                    )
                    .when(is_local, |this| {
                        this.child(
                            Button::new("binary-finder")
                                .outline()
                                .small()
                                .app_icon(IconName::FolderOpen)
                                .app_label(reveal_label())
                                .on_click(cx.listener(|this, _, _, cx| this.reveal_in_finder(cx))),
                        )
                        .child(
                            Button::new("binary-open-system")
                                .outline()
                                .small()
                                .app_icon(IconName::ExternalLink)
                                .app_label(t("Open with Default App"))
                                .on_click(cx.listener(|this, _, _, cx| cx.open_with_system(&this.path))),
                        )
                    }),
            )
            .into_any_element()
    }
}
