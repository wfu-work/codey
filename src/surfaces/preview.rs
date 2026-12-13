//! Preview: side-by-side file preview beside a conversation.
//!
//! Renders Markdown, HTML, SVG, PDF, images, CSV/TSV, and syntax-highlighted
//! source files (both local and on remote devices), with a Preview/Source
//! toggle and quick actions to download/save, reveal in Finder, open in the
//! browser, or open in the editor window.

#[cfg(any(target_os = "macos", target_os = "windows"))]
use std::sync::OnceLock;
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    input::{Editor, EditorState, InputEvent},
    menu::{ContextMenuExt as _, DropdownMenu as _},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_webview::WebView;

use super::{Extension, Host, Manifest, Request, Surface, SurfaceContext, SurfaceView, empty_state};
use crate::{
    i18n::{t, tf},
    image_clipboard::copy_image_menu,
    style::{
        AppButtonStyle as _, layout,
        size::TEXT,
    },
};

const MAX_TEXT_BYTES: u64 = 4 * 1024 * 1024;
const MAX_BINARY_PREVIEW_BYTES: u64 = 24 * 1024 * 1024;
const MAX_CSV_PREVIEW_ROWS: usize = 500;
const MAX_CSV_PREVIEW_COLS: usize = 64;

#[derive(Default)]
pub struct PreviewExt;

impl Extension for PreviewExt {
    fn manifest(&self) -> &Manifest {
        static MANIFEST: Manifest = Manifest {
            id: "preview",
            name: "Preview",
            icon: IconName::FileText,
            key: 'V',
        };
        &MANIFEST
    }

    fn multiple(&self) -> bool {
        true
    }

    fn listed(&self) -> bool {
        false
    }

    fn build(&self, ctx: &SurfaceContext, host: Host, window: &mut Window, cx: &mut App) -> Box<dyn Surface> {
        let fallback = ctx.project.clone().unwrap_or_default();
        Box::new(cx.new(|cx| PreviewSurface::new(ctx.machine.clone(), fallback, host, window, cx)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileKind {
    Markdown,
    Html,
    Svg,
    Pdf,
    Image,
    Csv,
    Text,
    Binary,
}

impl FileKind {
    pub(crate) fn from_path(path: &Path) -> Self {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "md" | "markdown" | "mdx" => Self::Markdown,
            "html" | "htm" => Self::Html,
            "svg" => Self::Svg,
            "pdf" => Self::Pdf,
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "tif" | "tiff" => Self::Image,
            "csv" | "tsv" => Self::Csv,
            "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "rar" | "dmg" | "pkg" | "exe" | "dll"
            | "so" | "dylib" | "a" | "o" | "wasm" | "class" | "jar" | "docx" | "xlsx" | "pptx" | "doc"
            | "xls" | "ppt" | "mp3" | "wav" | "m4a" | "flac" | "ogg" | "mp4" | "mov" | "mkv" | "avi"
            | "webm" | "ttf" | "otf" | "woff" | "woff2" | "sqlite" | "db" => Self::Binary,
            _ => Self::Text,
        }
    }

    fn supports_toggle(self) -> bool {
        matches!(self, Self::Markdown | Self::Html | Self::Svg | Self::Csv)
    }

    fn default_mode(self) -> ViewMode {
        match self {
            Self::Markdown | Self::Html | Self::Svg | Self::Pdf | Self::Image | Self::Csv => ViewMode::Preview,
            Self::Text | Self::Binary => ViewMode::Source,
        }
    }

    fn uses_webview(self) -> bool {
        matches!(self, Self::Html | Self::Svg | Self::Pdf)
    }

    fn can_open_in_editor(self) -> bool {
        matches!(self, Self::Markdown | Self::Html | Self::Svg | Self::Csv | Self::Text)
    }

    pub(crate) fn icon(self) -> IconName {
        match self {
            Self::Markdown => IconName::FileText,
            Self::Html | Self::Svg => IconName::Globe,
            Self::Image => IconName::Image,
            Self::Pdf => IconName::FileText,
            Self::Csv => IconName::LayoutGrid,
            Self::Text => IconName::Code,
            Self::Binary => IconName::File,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewMode {
    Preview,
    Source,
}

enum LoadedData {
    Text {
        text: String,
        size: u64,
        modified_at: Option<SystemTime>,
        webview_file: Option<PathBuf>,
    },
    Image {
        display_path: PathBuf,
        size: u64,
        modified_at: Option<SystemTime>,
        dims: Option<(u32, u32)>,
    },
    Pdf {
        display_path: PathBuf,
        size: u64,
        modified_at: Option<SystemTime>,
    },
    Binary {
        size: u64,
        modified_at: Option<SystemTime>,
    },
}

enum ContentState {
    Loading,
    Error(SharedString),
    Text {
        text: String,
        size: u64,
        editor: Entity<EditorState>,
        webview_file: Option<PathBuf>,
        csv_rows: Option<Vec<Vec<String>>>,
    },
    Image {
        display_path: PathBuf,
        size: u64,
        dims: Option<(u32, u32)>,
    },
    Pdf {
        display_path: PathBuf,
        size: u64,
    },
    Binary {
        size: u64,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActionFeedback {
    Copied,
    Saved,
}

pub struct PreviewSurface {
    machine: Option<String>,
    path: PathBuf,
    kind: FileKind,
    mode: ViewMode,
    host: Host,
    content: ContentState,
    modified_at: Option<SystemTime>,
    load_generation: usize,
    render_generation: usize,
    webview: Option<Entity<WebView>>,
    webview_url: Option<String>,
    webview_error: Option<String>,
    active: bool,
    occluded: bool,
    menu_open: bool,
    dirty: bool,
    saving: bool,
    feedback: Option<ActionFeedback>,
    status_notice: Option<SharedString>,
    _editor_sub: Option<Subscription>,
    _feedback_task: Option<Task<()>>,
}

impl PreviewSurface {
    pub(crate) fn new(
        machine: Option<String>,
        path: PathBuf,
        host: Host,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let kind = FileKind::from_path(&path);
        let mode = kind.default_mode();
        let mut this = Self {
            machine,
            path,
            kind,
            mode,
            host,
            content: ContentState::Loading,
            modified_at: None,
            load_generation: 0,
            render_generation: 0,
            webview: None,
            webview_url: None,
            webview_error: None,
            active: true,
            occluded: false,
            menu_open: false,
            dirty: false,
            saving: false,
            feedback: None,
            status_notice: None,
            _editor_sub: None,
            _feedback_task: None,
        };
        this.load(false, window, cx);
        this
    }

    pub(crate) fn matches(&self, machine: &Option<String>, path: &Path) -> bool {
        &self.machine == machine && self.path == path
    }

    fn load(&mut self, silent: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.load_generation += 1;
        let generation = self.load_generation;
        if !silent {
            self.content = ContentState::Loading;
            self.webview_error = None;
            cx.notify();
        }
        let machine = self.machine.clone();
        let path = self.path.clone();
        let kind = self.kind;
        let dark = cx.theme().is_dark();

        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { load_file_data(machine.as_deref(), &path, kind, dark) })
                .await;
            this.update_in(cx, |this, window, cx| {
                if this.load_generation != generation {
                    return;
                }
                this.render_generation += 1;
                match result {
                    Ok(LoadedData::Text {
                        text,
                        size,
                        modified_at,
                        webview_file,
                    }) => {
                        this.modified_at = modified_at;
                        this.dirty = false;
                        let language = crate::workspace::language_for(&this.path);
                        let editor = cx.new(|cx| {
                            EditorState::new(window, cx)
                                .language(language)
                                .line_number(true)
                                .soft_wrap(false)
                                .folding(false)
                        });
                        editor.update(cx, |editor, cx| editor.set_value(text.clone(), window, cx));
                        this._editor_sub = Some(cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
                            if matches!(event, InputEvent::Change) && !this.dirty {
                                this.dirty = true;
                                this.status_notice = None;
                                cx.notify();
                            }
                        }));
                        let csv_rows = (this.kind == FileKind::Csv).then(|| {
                            let sep = if this
                                .path
                                .extension()
                                .and_then(|e| e.to_str())
                                .is_some_and(|e| e.eq_ignore_ascii_case("tsv"))
                            {
                                b'\t'
                            } else {
                                b','
                            };
                            parse_delimited(&text, sep, MAX_CSV_PREVIEW_ROWS, MAX_CSV_PREVIEW_COLS)
                        });
                        this.content = ContentState::Text {
                            text,
                            size,
                            editor,
                            webview_file,
                            csv_rows,
                        };
                        this.sync_webview(true, window, cx);
                    }
                    Ok(LoadedData::Image {
                        display_path,
                        size,
                        modified_at,
                        dims,
                    }) => {
                        this.modified_at = modified_at;
                        this.content = ContentState::Image {
                            display_path,
                            size,
                            dims,
                        };
                    }
                    Ok(LoadedData::Pdf {
                        display_path,
                        size,
                        modified_at,
                    }) => {
                        this.modified_at = modified_at;
                        this.content = ContentState::Pdf { display_path, size };
                        this.sync_webview(true, window, cx);
                    }
                    Ok(LoadedData::Binary { size, modified_at }) => {
                        this.modified_at = modified_at;
                        if this.kind != FileKind::Binary {
                            this.kind = FileKind::Binary;
                        }
                        this.content = ContentState::Binary { size };
                    }
                    Err(err) => {
                        this.content = ContentState::Error(err);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn webview_target_url(&self) -> Option<String> {
        if !self.kind.uses_webview() {
            return None;
        }
        let target_path = match &self.content {
            ContentState::Text { webview_file: Some(path), .. } => path,
            ContentState::Pdf { display_path, .. } => display_path,
            _ => return None,
        };
        url::Url::from_file_path(target_path).ok().map(String::from)
    }

    fn sync_webview(&mut self, force_reload: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.kind.uses_webview() || self.mode != ViewMode::Preview {
            if let Some(webview) = &self.webview {
                webview.update(cx, |w, _| w.hide());
            }
            return;
        }
        let Some(url) = self.webview_target_url() else {
            return;
        };
        if let Some(webview) = &self.webview {
            if force_reload || self.webview_url.as_deref() != Some(url.as_str()) {
                self.webview_url = Some(url.clone());
                webview.update(cx, |w, _| w.load_url(&url));
            }
            return;
        }
        let builder = wry::WebViewBuilder::new().with_url(&url);
        match WebView::build(builder, window, cx) {
            Ok(webview) => {
                self.webview_url = Some(url);
                self.webview_error = None;
                let entity = cx.new(|_| webview);
                if !self.active || self.occluded || self.menu_open || window.has_active_dialog(cx) {
                    entity.update(cx, |w, _| w.hide());
                }
                self.webview = Some(entity);
            }
            Err(err) => {
                self.webview_error = Some(tf("Could not create a web view: {err}", &[("err", err.to_string())]));
            }
        }
    }

    fn set_mode(&mut self, mode: ViewMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        if mode == ViewMode::Preview {
            self.sync_preview_from_editor(cx);
        }
        self.mode = mode;
        self.sync_webview(mode == ViewMode::Preview && self.dirty, window, cx);
        cx.notify();
    }

    fn sync_preview_from_editor(&mut self, cx: &App) {
        let dark = cx.theme().is_dark();
        let kind = self.kind;
        let path = self.path.clone();
        let machine = self.machine.clone();
        let ContentState::Text {
            text,
            size,
            editor,
            webview_file,
            csv_rows,
        } = &mut self.content
        else {
            return;
        };
        let current = editor.read(cx).value().to_string();
        if current == *text {
            return;
        }
        *size = current.len() as u64;
        *text = current;
        self.render_generation += 1;
        match kind {
            FileKind::Csv => {
                let sep = if path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("tsv"))
                {
                    b'\t'
                } else {
                    b','
                };
                *csv_rows = Some(parse_delimited(text, sep, MAX_CSV_PREVIEW_ROWS, MAX_CSV_PREVIEW_COLS));
            }
            FileKind::Html => {
                let cached = cache_key(machine.as_deref(), &path, "live-preview.html");
                if std::fs::write(&cached, text.as_bytes()).is_ok() {
                    *webview_file = Some(cached);
                }
            }
            FileKind::Svg => {
                if let Ok(cached) = write_svg_preview_html(machine.as_deref(), &path, text, dark) {
                    *webview_file = Some(cached);
                }
            }
            _ => {}
        }
    }

    fn save_edits(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let ContentState::Text { editor, .. } = &self.content else {
            return false;
        };
        if self.saving || !self.dirty {
            return true;
        }
        let editor = editor.clone();
        self.sync_preview_from_editor(cx);
        let text = editor.read(cx).value().to_string();
        let machine = self.machine.clone();
        let path = self.path.clone();
        self.saving = true;
        self.status_notice = None;
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if let Some(device) = machine {
                        save_remote_text(&device, &path, &text)
                    } else {
                        std::fs::write(&path, text.as_bytes()).map_err(|e| e.to_string())
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match result {
                    Ok(()) => {
                        this.dirty = false;
                        if this.machine.is_none() {
                            this.modified_at = std::fs::metadata(&this.path).and_then(|m| m.modified()).ok();
                        }
                        this.sync_webview(true, window, cx);
                        this.flash_feedback(ActionFeedback::Saved, cx);
                    }
                    Err(err) => {
                        this.status_notice = Some(tf("Could not save file: {err}", &[("err", err)]).into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        true
    }

    fn flash_feedback(&mut self, kind: ActionFeedback, cx: &mut Context<Self>) {
        self.feedback = Some(kind);
        self.status_notice = None;
        self._feedback_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1600)).await;
            this.update(cx, |this, cx| {
                if this.feedback == Some(kind) {
                    this.feedback = None;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    fn copy_content(&mut self, cx: &mut Context<Self>) {
        if let ContentState::Text { editor, .. } = &self.content {
            let text = editor.read(cx).value().to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.flash_feedback(ActionFeedback::Copied, cx);
        }
    }

    fn copy_path(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.path.display().to_string()));
        self.flash_feedback(ActionFeedback::Copied, cx);
    }

    fn reveal_in_finder(&self, cx: &mut Context<Self>) {
        if self.machine.is_none() {
            cx.reveal_path(&self.path);
        }
    }

    fn open_in_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        let machine = self.machine.clone();
        let path = self.path.clone();
        let host = self.host.clone();
        window.defer(cx, move |window, cx| {
            host.request(Request::InEditor { machine, path }, window, cx);
        });
    }

    fn open_in_browser(&mut self, cx: &mut Context<Self>) {
        let target = match (&self.content, self.kind) {
            (ContentState::Text { text, .. }, FileKind::Markdown) => {
                write_markdown_browser_html(&self.path, text, cx.theme().is_dark()).ok()
            }
            (ContentState::Text { csv_rows: Some(rows), .. }, FileKind::Csv) => {
                write_csv_browser_html(&self.path, rows, cx.theme().is_dark()).ok()
            }
            (ContentState::Text { webview_file: Some(path), .. }, FileKind::Html) => Some(path.clone()),
            (ContentState::Text { .. }, FileKind::Svg) => {
                if self.machine.is_none() {
                    Some(self.path.clone())
                } else {
                    cached_remote_raw_path(self.machine.as_deref(), &self.path).filter(|p| p.exists())
                }
            }
            (ContentState::Text { text, .. }, FileKind::Text) => {
                write_text_browser_html(&self.path, text, cx.theme().is_dark()).ok()
            }
            (ContentState::Image { display_path, .. }, _) | (ContentState::Pdf { display_path, .. }, _) => {
                Some(display_path.clone())
            }
            _ => self.machine.is_none().then(|| self.path.clone()),
        };
        let Some(target) = target else {
            return;
        };
        open_path_in_browser(&target, cx);
    }

    fn save_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let suggested = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_string());
        let default_dir = default_downloads_dir();
        let prompt = cx.prompt_for_new_path(&default_dir, Some(&suggested));
        let machine = self.machine.clone();
        let source_path = self.path.clone();
        let cached_source = match &self.content {
            ContentState::Image { display_path, .. } | ContentState::Pdf { display_path, .. } => {
                Some(display_path.clone())
            }
            _ => None,
        };
        let loaded_text = match &self.content {
            ContentState::Text { text, .. } => Some(text.clone()),
            _ => None,
        };

        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(dest))) = prompt.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.saving = true;
                this.status_notice = None;
                cx.notify();
            });
            let result = cx
                .background_executor()
                .spawn(async move {
                    if let Some(machine) = machine {
                        if let Some(cached) = cached_source.filter(|p| p.exists()) {
                            std::fs::copy(&cached, &dest).map(|_| ()).map_err(|e| e.to_string())
                        } else if let Some(text) = loaded_text {
                            std::fs::write(&dest, text.as_bytes()).map_err(|e| e.to_string())
                        } else {
                            let bytes = read_remote_bytes(&machine, &source_path, 100 * 1024 * 1024)
                                .map_err(|e| e.to_string())?;
                            std::fs::write(&dest, &bytes).map_err(|e| e.to_string())
                        }
                    } else {
                        std::fs::copy(&source_path, &dest).map(|_| ()).map_err(|e| e.to_string())
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.saving = false;
                match result {
                    Ok(()) => this.flash_feedback(ActionFeedback::Saved, cx),
                    Err(err) => {
                        this.status_notice = Some(tf("Could not save file: {err}", &[("err", err)]).into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn size_label(&self) -> Option<String> {
        let size = match &self.content {
            ContentState::Text { size, .. }
            | ContentState::Image { size, .. }
            | ContentState::Pdf { size, .. }
            | ContentState::Binary { size } => *size,
            ContentState::Loading | ContentState::Error(_) => return None,
        };
        let mut parts = vec![format_bytes(size)];
        if let ContentState::Image { dims: Some((w, h)), .. } = &self.content {
            parts.insert(0, format!("{w}×{h}"));
        }
        Some(parts.join(" · "))
    }

}

impl SurfaceView for PreviewSurface {
    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.active = active;
        self.update_webview_visibility(window, cx);
    }

    fn set_occluded(&mut self, occluded: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.occluded = occluded;
        self.update_webview_visibility(window, cx);
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dirty {
            return;
        }
        if self.machine.is_none() {
            let current = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
            if current.is_some() && current == self.modified_at {
                return;
            }
        }
        self.load(true, window, cx);
    }

    fn matches_file(&self, machine: &Option<String>, path: &std::path::Path) -> bool {
        self.matches(machine, path)
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.save_edits(window, cx)
    }
}

impl Render for PreviewSurface {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        self.update_webview_visibility(window, cx);

        let body: AnyElement = match &self.content {
            ContentState::Loading => empty_state(t("Loading…"), cx).into_any_element(),
            ContentState::Error(err) => empty_state(err.clone(), cx).into_any_element(),
            ContentState::Text {
                text,
                editor,
                csv_rows,
                ..
            } => match (self.kind, self.mode) {
                (FileKind::Markdown, ViewMode::Preview) => self.render_markdown_preview(text, cx),
                (FileKind::Csv, ViewMode::Preview) => {
                    self.render_csv_preview(csv_rows.as_deref().unwrap_or(&[]), cx)
                }
                (FileKind::Html | FileKind::Svg, ViewMode::Preview) => match (&self.webview, &self.webview_error) {
                    (_, Some(err)) => empty_state(err.clone(), cx).into_any_element(),
                    (Some(webview), None) => webview.clone().into_any_element(),
                    (None, None) => empty_state(t("Loading…"), cx).into_any_element(),
                },
                _ => {
                    let code_size = (theme.mono_font_size * 0.86).max(px(11.5));
                    div()
                        .size_full()
                        .child(
                            Editor::new(editor)
                                .small()
                                .text_size(code_size)
                                .line_height(relative(1.55))
                                .appearance(false)
                                .bordered(false)
                                .size_full(),
                        )
                        .into_any_element()
                }
            },
            ContentState::Image { display_path, .. } => self.render_image_preview(display_path, cx),
            ContentState::Pdf { .. } => match (&self.webview, &self.webview_error) {
                (_, Some(err)) => empty_state(err.clone(), cx).into_any_element(),
                (Some(webview), None) => webview.clone().into_any_element(),
                (None, None) => empty_state(t("Loading…"), cx).into_any_element(),
            },
            ContentState::Binary { size } => self.render_binary_summary(*size, cx),
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .on_action(cx.listener(|this, _: &crate::Save, window, cx| {
                this.save_edits(window, cx);
            }))
            .child(self.render_toolbar(cx))
            .when_some(self.status_notice.clone(), |this, notice| {
                this.child(
                    div()
                        .flex_none()
                        .px_3()
                        .py_1()
                        .bg(theme.danger.opacity(0.1))
                        .border_b_1()
                        .border_color(theme.danger.opacity(0.25))
                        .text_size(px(12.))
                        .text_color(theme.danger)
                        .child(notice),
                )
            })
            .child(div().flex_1().min_h_0().child(body))
    }
}

mod browser_export;
mod loader;
mod render;
#[cfg(test)]
mod tests;

pub(crate) use browser_export::parse_delimited;
pub(crate) use loader::{device_display_name, fetch_remote_image_to_cache, format_bytes, reveal_label};

use browser_export::{
    open_path_in_browser, write_csv_browser_html, write_markdown_browser_html,
    write_svg_preview_html, write_text_browser_html,
};
use loader::{
    cache_key, cached_remote_raw_path, default_downloads_dir, load_file_data,
    read_remote_bytes, save_remote_text,
};
