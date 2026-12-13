//! The main window: sidebar, conversation or editor, and the surfaces panel.

use crate::style::AppButtonStyle as _;

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, kbd::Kbd,
    popover::Popover,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    input::{Editor, EditorState, Input, InputEvent, InputState},
    menu::ContextMenuExt as _,
    notification::{Notification, NotificationType},
    resizable::{HandleEdge, resize_handle},
    window_paddings,
    WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::assets::IconName;

use crate::{
    CloseTab, NewTab, NewThread, NextTab, OpenFolder, PrevTab, ReopenTab, SelectLastTab,
    SelectTab1, SelectTab2, SelectTab3, SelectTab4, SelectTab5, SelectTab6, SelectTab7, SelectTab8, OpenSettings, OpenUsage, OpenSurface, RefreshProject, Save, Search,
    OpenEditor, ToggleGitPanel, ToggleSidebar, ToggleTerminal,
    agent_panel::{AgentPanel, AgentPanelEvent, ChatTabIcon, GroupOverview, SidebarTab},
    search_palette::{self, SearchPalette, SearchPaletteEvent, Target},
    file_tree::{FileTree, FileTreeEvent},
    git::{self, RepoSnapshot},
    surface_host::{SurfaceHost, SurfaceHostEvent},
    terminal_workspace::{
        CloseTerminalTab, EqualizePanes, FocusDirection, FocusNextPane, FocusPaneDown,
        FocusPaneLeft, FocusPaneRight, FocusPaneUp, FocusPrevPane, NewTerminalPage, SplitAxis,
        SplitPaneDown, SplitPaneRight, TerminalWorkspace, TerminalWorkspaceEvent, ToggleZoomPane,
    },
    threads::SidebarLayout,
};
use crate::style::chrome_button;
use crate::style::layout;
use crate::style::size::{TEXT, ICON, TAB_ACTION_ICON};
use crate::i18n::{t, tf};


mod dialogs;
mod editor;
mod header;
mod sidebar;

const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_secs(3);
const SIDEBAR_DEFAULT: Pixels = px(260.);
const SIDEBAR_MIN: Pixels = px(220.);
const SIDEBAR_MAX: Pixels = px(600.);
const LEFT_RAIL_WIDTH: Pixels = px(48.);
const CONVERSATION_MIN: Pixels = px(420.);
const SURFACES_DEFAULT: Pixels = px(360.);
const SURFACES_MIN: Pixels = px(300.);
const SURFACES_MAX: Pixels = px(720.);

pub fn minimum_window_size() -> Size<Pixels> {
    size(SIDEBAR_MIN + CONVERSATION_MIN + SURFACES_MIN, px(0.))
}

/// Open a main window on folder `root` and workspace `workspace` (each
/// picked by the window when `None`), offset from the window in front.
pub fn open_main_window(root: Option<PathBuf>, workspace: Option<String>, cx: &mut App) {
    let mut bounds = WindowBounds::centered(size(px(1280.), px(820.)), cx);
    if let Some(front) = cx.active_window().and_then(|w| w.update(cx, |_, window, _| window.bounds()).ok()) {
        let mut moved = front;
        moved.origin += point(px(28.), px(28.));
        bounds = WindowBounds::Windowed(moved);
    }
    let options = WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(minimum_window_size()),
        titlebar: Some(TitlebarOptions {
            title: Some("Codey".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(14.), px(13.))),
        }),
        window_decorations: window_decorations(),
        ..Default::default()
    };
    if let Err(err) = gpui_kit::open_window(options, cx, move |window, cx| {
        crate::style::apply(window, cx);
        cx.new(|cx| Workspace::new(root, workspace, window, cx))
    }) {
        eprintln!("codey: cannot open a window: {err:#}");
    }
}

/// ⌘⇧N: a window on a workspace no window shows yet; with none left, the
/// window showing the one used last comes to the front.
pub fn open_new_window(cx: &mut App) {
    let hub = crate::hub::hub(cx);
    let shared = hub.read(cx).shared();
    crate::hub_view::prune(&mut shared.borrow_mut(), cx);
    let free = shared.borrow().free_workspace();
    match free {
        Some(id) => open_main_window(None, Some(id), cx),
        None => {
            let last = {
                let s = shared.borrow();
                s.store.active_workspace.as_deref().and_then(|id| s.view_of(id, u64::MAX))
            };
            if let Some(view) = last {
                crate::hub_view::WindowRef::of(&view).window.update(cx, |_, window, _| window.activate_window()).ok();
            }
        }
    }
}

enum TabContent {
    Editor(Entity<EditorState>),
    Message(SharedString),
}

struct EditorTab {
    /// The device the file is on; `None` is this one.
    machine: Option<String>,
    path: PathBuf,
    content: TabContent,
    dirty: bool,
    modified_at: Option<SystemTime>,
    _subscription: Option<Subscription>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Agent,
    Editor,
}

#[derive(Clone, Copy)]
enum PanelDivider {
    Sidebar,
    Surfaces,
}

impl Render for PanelDivider {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// Room for the macOS traffic lights in the transparent title bar; on Linux
/// the window buttons drawn by [`Workspace::render_window_buttons`] sit there.
pub(crate) const TRAFFIC_LIGHTS_WIDTH: f32 = 86.;
/// How far a press in the title bar travels before it drags the window, so
/// a click on one of its buttons stays a click.
const WINDOW_DRAG_SLOP: Pixels = px(4.);

/// Linux draws no title bar for a window like this one, so the window draws
/// its own frame: the shadow and resize edges come with the root, the
/// buttons and the dragging from [`Workspace`].
fn window_decorations() -> Option<WindowDecorations> {
    cfg!(target_os = "linux").then_some(WindowDecorations::Client)
}

/// Whether this window draws its own title bar buttons: on Linux when it
/// draws its own frame, on Windows unless full screen, where the system
/// answers for no part of the window.
fn draws_window_buttons(window: &Window) -> bool {
    if cfg!(target_os = "windows") {
        return !window.is_fullscreen();
    }
    cfg!(target_os = "linux") && matches!(window.window_decorations(), Decorations::Client { .. })
}

type OverviewGitEntry = ((Option<String>, PathBuf), Option<RepoSnapshot>);

pub struct Workspace {
    root: Option<PathBuf>,
    /// The chat tab whose title is being typed: its thread and the input.
    renaming_tab: Option<(u64, Entity<InputState>)>,
    _rename_subscription: Option<Subscription>,
    /// The active thread's worktree, shown in the file tree, surfaces and git
    /// status in place of `root`.
    work_dir: Option<PathBuf>,
    /// The other device the conversation shown runs on, and its folder
    /// there: the surfaces show that in place of anything on this one.
    remote: Option<(String, Option<PathBuf>)>,
    /// The active bot id when showing a bot private chat.
    active_bot: Option<String>,
    active_bot_chat: bool,
    /// The active plain chat thread id on another device.
    active_remote_chat_thread: Option<u64>,
    /// The main window shows the agent; an editor window, opened from it, the editor.
    mode: Mode,
    /// From the main window: its editor window, while open.
    editor_window: Option<(AnyWindowHandle, WeakEntity<Workspace>)>,
    /// From an editor window: the main window that opened it.
    main_window: Option<(AnyWindowHandle, WeakEntity<Workspace>)>,
    agent_panel: Entity<AgentPanel>,
    /// The panel's conversation and thread list, embedded cached.
    chat_view: Entity<crate::panel_views::ChatView>,
    sidebar_view: Entity<crate::panel_views::SidebarView>,
    settings: Entity<crate::settings::Settings>,
    settings_open: bool,
    settings_epoch: u64,
    usage_panel: Entity<crate::usage_panel::UsagePanel>,
    file_tree: Entity<FileTree>,
    surfaces: Entity<SurfaceHost>,
    terminal_workspace: Entity<TerminalWorkspace>,
    tabs: Vec<EditorTab>,
    active_tab: Option<usize>,
    chat_tabs_scroll: ScrollHandle,
    last_chat_tab: Cell<Option<(usize, usize)>>,
    git: RepoSnapshot,
    overview_open: bool,
    overview_model_picker: bool,
    overview_access_picker: bool,
    overview_git: Option<OverviewGitEntry>,
    overview_poll: Option<Task<()>>,
    /// Active chat-tab context menu token used to temporarily hide native webviews.
    chat_tab_menu_id: usize,
    chat_tab_menu_open: bool,
    show_sidebar: bool,
    sidebar_width: Pixels,
    surfaces_width: Pixels,
    focus_handle: FocusHandle,
    /// Where a press in the title bar landed, until it drags the window or lets go.
    window_drag: Option<Point<Pixels>>,
    /// The open search palette's subscription.
    _palette: Option<Subscription>,
    _poll_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

pub(crate) fn language_for(path: &Path) -> &'static str {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match name.as_str() {
        "cargo.lock" => return "toml",
        "makefile" | "gnumakefile" => return "make",
        ".bashrc" | ".zshrc" | ".profile" | ".bash_profile" => return "bash",
        _ => {}
    }
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "rs" => "rust",
        "go" => "go",
        "py" | "pyi" => "python",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "json" | "jsonc" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "md" | "markdown" | "mdx" => "markdown",
        "sh" | "bash" | "zsh" => "bash",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
        "css" | "scss" => "css",
        "html" | "htm" | "svg" | "xml" => "html",
        "java" => "java",
        "diff" | "patch" => "diff",
        _ => "text",
    }
}

fn modified_at(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Read a file for display, or explain why it cannot be shown.
fn load_text(path: &Path) -> Result<String, SharedString> {
    let meta = std::fs::metadata(path).map_err(|e| SharedString::from(e.to_string()))?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(too_large(meta.len()));
    }
    let bytes = std::fs::read(path).map_err(|e| SharedString::from(e.to_string()))?;
    text_of(bytes)
}

fn too_large(bytes: u64) -> SharedString {
    tf("File is too large to open ({size} MB)", &[("size", (bytes / 1024 / 1024).to_string())]).into()
}

fn text_of(bytes: Vec<u8>) -> Result<String, SharedString> {
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return Err(t("Binary file is not displayed").into());
    }
    String::from_utf8(bytes).map_err(|_| t("File is not valid UTF-8").into())
}

/// [`load_text`] for a file on another device, through its agl. Blocks.
fn load_remote_text(machine: &str, path: &Path) -> Result<String, SharedString> {
    use base64::Engine as _;
    // Its size first: a big file is not worth the trip. Prefer cross-platform
    // `fs.stat`, falling back to `wc -c` on older POSIX remotes.
    let size = if let Ok(stat) = crate::exec::call_sync(machine, "fs.stat", serde_json::json!({ "path": path })) {
        if stat["exists"].as_bool() == Some(false) {
            return Err(format!("{} does not exist", path.display()).into());
        }
        stat["size"].as_u64()
    } else {
        let dir = crate::paths::remote_parent(path).unwrap_or_else(|| PathBuf::from("/"));
        let name = path.to_string_lossy();
        crate::exec::run(Some(machine), &dir, &["wc", "-c", &name], &[])
            .ok()
            .filter(|out| out.ok())
            .and_then(|out| out.stdout.split_whitespace().next()?.parse().ok())
    };
    if let Some(size) = size
        && size > MAX_FILE_BYTES
    {
        return Err(too_large(size));
    }
    let file = crate::exec::call(machine, "fs.read", serde_json::json!({ "path": path })).map_err(SharedString::from)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(file["content_base64"].as_str().unwrap_or_default())
        .map_err(|err| SharedString::from(err.to_string()))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(too_large(bytes.len() as u64));
    }
    text_of(bytes)
}

/// Write a file on another device, through its agl. Blocks.
fn save_remote_text(machine: &str, path: &Path, text: &str) -> Result<(), String> {
    use base64::Engine as _;
    let content = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    crate::exec::call(machine, "fs.write", serde_json::json!({ "path": path, "content_base64": content })).map(|_| ())
}

impl Workspace {
    /// The main window, showing the agent.
    pub fn new(root: Option<PathBuf>, workspace: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let agent_panel = cx.new(|cx| AgentPanel::new(workspace, window, cx));
        // Launched without a folder (from Finder or the Dock): pick up where
        // the last run left off, in the workspace shown. The very first run
        // opens nothing.
        let root = root.or_else(|| agent_panel.read(cx).default_root());
        let this = Self::build(root, Mode::Agent, agent_panel, None, window, cx);
        if this.is_terminal_mode(cx) {
            this.terminal_workspace.update(cx, |tw, cx| tw.activate(window, cx));
        } else {
            let handle = this.agent_panel.read(cx).composer_focus_handle(cx);
            handle.focus(window, cx);
        }
        this
    }

    /// An editor window for `root`. It shares the main window's agent panel
    /// (for settings and the search palette) without showing or steering it.
    fn new_editor(
        machine: Option<String>,
        root: Option<PathBuf>,
        main_window: (AnyWindowHandle, WeakEntity<Workspace>),
        agent_panel: Entity<AgentPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::build(None, Mode::Editor, agent_panel, Some(main_window), window, cx);
        if root.is_some() {
            this.set_location(machine, root, window, cx);
        }
        this.focus_handle.focus(window, cx);
        this
    }

    fn build(
        root: Option<PathBuf>,
        mode: Mode,
        agent_panel: Entity<AgentPanel>,
        main_window: Option<(AnyWindowHandle, WeakEntity<Workspace>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let file_tree = cx.new(FileTree::new);
        let surfaces = cx.new(|cx| SurfaceHost::new(mode == Mode::Agent, cx));
        let (ws_id, ws_machine) = {
            let panel = agent_panel.read(cx);
            (panel.active_workspace_id(), panel.workspace_machine())
        };
        let terminal_workspace = cx.new(|cx| TerminalWorkspace::new(ws_id, ws_machine, root.clone(), cx));

        let settings = cx.new(|cx| crate::settings::Settings::new(&agent_panel, cx));
        let mut subscriptions = vec![
            cx.subscribe(&settings, |this, _, event: &crate::settings::SettingsEvent, cx| match event {
                crate::settings::SettingsEvent::Close => this.close_settings(cx),
            }),
            cx.subscribe_in(
                &file_tree,
                window,
                |this, _, event: &FileTreeEvent, window, cx| match event {
                    FileTreeEvent::OpenFile(path) => {
                        let machine = this.remote.as_ref().map(|(machine, _)| machine.clone());
                        this.open_file(machine, path.clone(), window, cx);
                    }
                },
            ),
            cx.subscribe_in(&surfaces, window, |this, _, event: &SurfaceHostEvent, window, cx| match event {
                SurfaceHostEvent::OpenFile { machine, path } => {
                    this.preview_or_open_file(machine.clone(), path.clone(), window, cx);
                }
                SurfaceHostEvent::OpenInEditor { machine, path } => {
                    this.show_file(machine.clone(), path.clone(), window, cx);
                }
                SurfaceHostEvent::ToggleSidebar => this.toggle_sidebar(&ToggleSidebar, window, cx),
                SurfaceHostEvent::Navigate(forward) => {
                    let forward = *forward;
                    this.agent_panel.update(cx, |panel, cx| panel.navigate(forward, window, cx));
                    this.sync_chrome(cx);
                }
                SurfaceHostEvent::SubmitToThread { thread_id, text } => {
                    let thread_id = *thread_id;
                    let text = text.clone();
                    this.agent_panel
                        .update(cx, |panel, cx| panel.submit_from_surface(thread_id, text, cx));
                }
            }),
            cx.observe(&surfaces, |_, _, cx| cx.notify()),
            cx.subscribe_in(&terminal_workspace, window, |this, _, event: &TerminalWorkspaceEvent, window, cx| match event {
                TerminalWorkspaceEvent::Activated => {
                    if !this.is_terminal_mode(cx) {
                        this.enter_terminal_mode(window, cx);
                    }
                }
                TerminalWorkspaceEvent::OpenUrl { machine, url } => {
                    this.surfaces.update(cx, |surfaces, cx| {
                        surfaces.open_url_on(machine.clone(), url.clone(), window, cx);
                    });
                }
            }),
            cx.observe_in(&terminal_workspace, window, |this, _, window, cx| {
                if this.is_terminal_mode(cx) {
                    this.sync_surfaces(window, cx);
                }
                cx.notify();
            }),
            // The system went light or dark: each window redraws in its theme.
            cx.observe_window_appearance(window, |_, _, cx| crate::style::changed(cx)),
        ];
        if mode == Mode::Agent {
            subscriptions.push(
                cx.observe_global::<crate::updater::AvailableUpdate>(|_, cx| cx.notify()),
            );
            subscriptions.push(
                cx.observe_global::<crate::desktop_core::ServiceUpgradeStatus>(|_, cx| cx.notify()),
            );
            subscriptions.push(cx.subscribe_in(&agent_panel, window, Self::on_agent_event));
            subscriptions.push(cx.observe_in(&agent_panel, window, |this, _, window, cx| {
                this.sync_agent_surface_location(window, cx);
                this.sync_terminal_workspace_context(cx);
                this.sync_chrome(cx);
                this.sync_surface_overlay(window, cx);
                cx.notify();
            }));
        }

        let mut this = Self {
            root: None,
            work_dir: None,
            remote: None,
            active_bot: None,
            active_bot_chat: false,
            active_remote_chat_thread: None,
            renaming_tab: None,
            _rename_subscription: None,
            mode,
            editor_window: None,
            main_window,
            settings,
            settings_open: false,
            settings_epoch: 0,
            usage_panel: cx.new(|cx| crate::usage_panel::UsagePanel::new(&agent_panel, cx)),
            chat_view: cx.new(|cx| crate::panel_views::ChatView::new(agent_panel.clone(), cx)),
            sidebar_view: cx.new(|cx| crate::panel_views::SidebarView::new(agent_panel.clone(), terminal_workspace.clone(), cx)),
            agent_panel,
            file_tree,
            surfaces,
            terminal_workspace,
            tabs: Vec::new(),
            active_tab: None,
            chat_tabs_scroll: ScrollHandle::new(),
            last_chat_tab: Cell::new(None),
            git: RepoSnapshot::default(),
            overview_open: false,
            overview_model_picker: false,
            overview_access_picker: false,
            overview_git: None,
            overview_poll: None,
            chat_tab_menu_id: 0,
            chat_tab_menu_open: false,
            show_sidebar: true,
            sidebar_width: SIDEBAR_DEFAULT,
            surfaces_width: SURFACES_DEFAULT,
            focus_handle: cx.focus_handle(),
            window_drag: None,
            _palette: None,
            _poll_task: None,
            _subscriptions: subscriptions,
        };
        if root.is_some() {
            this.set_root(root, window, cx);
        }
        // A window that opens on another device's workspace or a bot chat.
        this.sync_agent_surface_location(window, cx);
        this
    }

    /// Point the surfaces at what the window shows: the active terminal page's
    /// folder in Terminal mode, or the conversation's / project's folder.
    fn sync_surfaces(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_terminal_mode(cx) {
            let (machine, dir) = self.terminal_workspace.read(cx).active_location();
            let location = crate::surfaces::SurfaceContext {
                machine,
                project: dir.clone(),
                project_folder: dir,
                ..Default::default()
            };
            self.surfaces.update(cx, |surfaces, cx| surfaces.set_location(location, window, cx));
            return;
        }
        let (machine, dir) = self.conversation_location();
        let (project, bot, thread, bot_chat) = match self.mode {
            Mode::Agent => (
                self.agent_panel.read(cx).conversation_project(),
                self.active_bot.clone(),
                self.active_remote_chat_thread,
                self.active_bot_chat,
            ),
            Mode::Editor => (self.root.clone(), None, None, false),
        };
        let location = crate::surfaces::SurfaceContext {
            machine,
            project: dir,
            project_folder: project,
            bot,
            thread,
            bot_chat,
            ..Default::default()
        };
        self.surfaces.update(cx, |surfaces, cx| surfaces.set_location(location, window, cx));
    }

    fn conversation_location(&self) -> (Option<String>, Option<PathBuf>) {
        match &self.remote {
            Some((machine, dir)) => (Some(machine.clone()), dir.clone()),
            None => (None, self.shown_dir()),
        }
    }

    /// The folder the file tree, surfaces and git status show.
    fn shown_dir(&self) -> Option<PathBuf> {
        self.work_dir.clone().or_else(|| self.root.clone())
    }

    /// Show a thread's worktree in place of the project, or (`None`) the
    /// project again.
    fn set_work_dir(&mut self, work_dir: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.work_dir = work_dir;
        let dir = self.shown_dir();
        self.git = RepoSnapshot::default();
        self.file_tree.update(cx, |tree, cx| tree.set_root(dir, cx));
        self.sync_surfaces(window, cx);
    }

    fn set_root(&mut self, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.set_location(None, root, window, cx);
    }

    fn set_location(&mut self, machine: Option<String>, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == Mode::Editor {
            self.remote = machine.as_ref().map(|id| (id.clone(), root.clone()));
        }
        self.root = root.clone();
        self.work_dir = None;
        self.tabs.clear();
        self.active_tab = None;
        self.git = RepoSnapshot::default();
        self.file_tree
            .update(cx, |tree, cx| tree.set_location(machine.clone(), root.clone(), cx));
        if self.mode == Mode::Agent {
            self.agent_panel
                .update(cx, |panel, cx| panel.set_project(root.clone(), cx));
        }
        self.sync_surfaces(window, cx);

        let app = match self.mode {
            Mode::Agent => "Codey",
            Mode::Editor => t("Codey Editor"),
        };
        let title = root
            .as_ref()
            .map(|r| format!("{} — {app}", crate::threads::project_label(r)))
            .unwrap_or_else(|| app.into());
        window.set_window_title(&title);

        self._poll_task = root.map(|_| {
            cx.spawn_in(window, async move |this, cx| {
                loop {
                    let Ok(root) = this.read_with(cx, |this, _| this.shown_dir()) else {
                        break;
                    };
                    let Some(root) = root else { break };
                    // Only the editor shows the file tree; its folders are
                    // read here, off the UI thread, with the git status.
                    let dirs = this
                        .read_with(cx, |this, cx| {
                            (this.mode == Mode::Editor && machine.is_none()).then(|| this.file_tree.read(cx).loaded_dirs())
                        })
                        .ok()
                        .flatten();
                    let machine = machine.clone();
                    let (snapshot, listing) = cx
                        .background_executor()
                        .spawn(async move { (git::snapshot(machine.as_deref(), &root), dirs.map(FileTree::read_dirs)) })
                        .await;
                    let alive = this.update_in(cx, |this, window, cx| {
                        this.apply_snapshot(snapshot.unwrap_or_default(), listing, window, cx);
                    });
                    if alive.is_err() {
                        break;
                    }
                    cx.background_executor().timer(POLL_INTERVAL).await;
                }
            })
        });
        cx.notify();
    }

    /// Bring the tree, git panel and clean tabs up to date with the disk.
    fn apply_snapshot(
        &mut self,
        snapshot: RepoSnapshot,
        listing: Option<crate::file_tree::Listing>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = snapshot != self.git;
        self.git = snapshot.clone();
        self.file_tree.update(cx, |tree, cx| {
            tree.set_git(snapshot, cx);
            if let Some(listing) = listing {
                tree.apply_listing(listing, cx);
            }
        });
        if changed {
            self.surfaces.update(cx, |surfaces, cx| surfaces.refresh(window, cx));
        }
        self.reload_changed_tabs(window, cx);
        // Nothing new on disk: nothing to redraw.
        if changed {
            cx.notify();
        }
    }

    fn reload_changed_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for tab in &mut self.tabs {
            // A file on another device is read when it is opened.
            if tab.dirty || tab.machine.is_some() {
                continue;
            }
            let TabContent::Editor(editor) = &tab.content else {
                continue;
            };
            let current = modified_at(&tab.path);
            if current.is_none() || current == tab.modified_at {
                continue;
            }
            tab.modified_at = current;
            if let Ok(text) = load_text(&tab.path) {
                editor.update(cx, |editor, cx| {
                    let position = editor.cursor_position();
                    editor.set_value(text, window, cx);
                    editor.set_cursor_position(position, window, cx);
                });
            }
        }
    }

    /// An editor on `text`, and what marks its tab dirty when it changes.
    fn editor_content(path: &Path, text: String, window: &mut Window, cx: &mut Context<Self>) -> (TabContent, Option<Subscription>) {
        let language = language_for(path);
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .line_number(true)
        });
        editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
        let subscription = cx.subscribe(&editor, |this, editor, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(tab) = this.tabs.iter_mut().find(|tab| {
                    matches!(&tab.content, TabContent::Editor(e) if *e == editor)
                })
                    && !tab.dirty {
                        tab.dirty = true;
                        cx.notify();
                    }
        });
        (TabContent::Editor(editor), Some(subscription))
    }

}

impl Workspace {
    fn on_agent_event(
        &mut self,
        _: &Entity<AgentPanel>,
        event: &AgentPanelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            AgentPanelEvent::OpenFile { machine, path } => {
                // A file the conversation names is on the device it runs on.
                let (default_machine, root) = match self.remote.clone() {
                    Some((machine, dir)) => (Some(machine), dir),
                    None => (None, self.shown_dir()),
                };
                let machine = machine.clone().or(default_machine);
                let path = match (&root, path.is_relative()) {
                    (Some(root), true) => root.join(path),
                    _ => path.clone(),
                };
                if self.overview_open {
                    self.set_overview_open(false, cx);
                }
                self.close_settings(cx);
                self.preview_or_open_file(machine, path, window, cx);
            }
            AgentPanelEvent::OpenDirectory { machine, path } => {
                let (default_machine, root) = match self.remote.clone() {
                    Some((machine, dir)) => (Some(machine), dir),
                    None => (None, self.shown_dir()),
                };
                let machine = machine.clone().or(default_machine);
                let path = match (&root, path.is_relative()) {
                    (Some(root), true) => root.join(path),
                    _ => path.clone(),
                };
                if self.overview_open {
                    self.set_overview_open(false, cx);
                }
                self.close_settings(cx);
                match self.mode {
                    Mode::Agent => {
                        self.surfaces.update(cx, |surfaces, cx| {
                            surfaces.open_directory(machine, path, window, cx);
                        });
                    }
                    Mode::Editor => {
                        self.show_sidebar = true;
                        self.file_tree.update(cx, |tree, cx| {
                            if self.root.as_ref().is_some_and(|root| machine.is_none() && path.starts_with(root)) {
                                tree.reveal_dir(&path, cx);
                            } else {
                                tree.set_title_project(None, cx);
                                tree.set_location(machine, Some(path), cx);
                            }
                        });
                        cx.notify();
                    }
                }
            }
            AgentPanelEvent::OpenUrl { machine, url } => {
                if self.overview_open {
                    self.set_overview_open(false, cx);
                }
                self.close_settings(cx);
                let default_machine = self.remote.as_ref().map(|(m, _)| m.clone());
                let machine = machine.clone().or(default_machine);
                self.surfaces.update(cx, |surfaces, cx| {
                    surfaces.open_url_on(machine, url.clone(), window, cx);
                });
            }
            AgentPanelEvent::OpenGenerativeUi { thread_id, title, card } => {
                if self.overview_open {
                    self.set_overview_open(false, cx);
                }
                self.close_settings(cx);
                self.surfaces.update(cx, |surfaces, cx| {
                    surfaces.open_generative_ui(*thread_id, title.clone(), card.clone(), window, cx);
                });
            }
            AgentPanelEvent::SwitchProject(project) => {
                if *project != self.root {
                    self.set_root(project.clone(), window, cx);
                }
            }
            AgentPanelEvent::OpenProjectInEditor { machine, project } => {
                self.show_editor_window(machine.clone(), Some(project.clone()), true, window, cx);
            }
            AgentPanelEvent::OpenAgentSettings(machine) => {
                if self.overview_open {
                    self.set_overview_open(false, cx);
                }
                let machine = machine.clone();
                self.settings
                    .update(cx, |settings, cx| settings.show_agents_for(machine, cx));
                self.open_settings_view(window, cx);
            }
            AgentPanelEvent::OpenAutomationSettings(machine) => {
                if self.overview_open {
                    self.set_overview_open(false, cx);
                }
                let machine = machine.clone();
                self.settings
                    .update(cx, |settings, cx| settings.show_automation_for(machine, cx));
                self.open_settings_view(window, cx);
            }
            AgentPanelEvent::OpenWorkspaceSettings => {
                let machine = self.agent_panel.read(cx).workspace_machine();
                self.settings.update(cx, |settings, cx| {
                    settings.reset_device_filters(machine, cx);
                    settings.show_workspaces(cx);
                });
                self.open_settings_view(window, cx);
            }
            AgentPanelEvent::CloseOverview => {
                self.set_overview_open(false, cx);
            }
            AgentPanelEvent::OpenOverviewModelPicker => {
                let opened = self.agent_panel.update(cx, |panel, cx| panel.open_overview_picker(window, cx));
                if opened {
                    self.overview_open = true;
                    self.overview_model_picker = true;
                    self.overview_access_picker = false;
                    cx.notify();
                } else {
                    let machine = self.agent_panel.read(cx).workspace_machine();
                    self.settings
                        .update(cx, |settings, cx| settings.show_agents_for(machine, cx));
                    self.open_settings_view(window, cx);
                }
            }
            AgentPanelEvent::OpenTask(id) => {
                let id = id.clone();
                self.settings.update(cx, |settings, cx| {
                    settings.show_tasks(cx);
                    settings.edit_task(&id, window, cx);
                });
                self.open_settings_view(window, cx);
            }
            AgentPanelEvent::RunInTerminal { machine, command } => {
                if self.overview_open {
                    self.set_overview_open(false, cx);
                }
                self.close_settings(cx);
                self.surfaces.update(cx, |surfaces, cx| {
                    surfaces.run_in_terminal(machine.clone(), command.as_deref(), window, cx);
                });
            }
            AgentPanelEvent::ShowAgentOperation(title, terminal) => {
                self.close_settings(cx);
                self.surfaces.update(cx, |surfaces, cx| {
                    surfaces.show_terminal_session(title.clone(), terminal.clone(), window, cx);
                });
            }
            AgentPanelEvent::TasksChanged => {
                self.settings.update(cx, |_, cx| cx.notify());
                cx.notify();
            }
            #[cfg(feature = "artifacts")]
            AgentPanelEvent::OpenArtifacts => {
                self.surfaces.update(cx, |surfaces, cx| surfaces.open("artifacts", window, cx));
            }
            AgentPanelEvent::TurnFinished => {
                self.file_tree.update(cx, |tree, cx| tree.refresh(cx));
                self.surfaces.update(cx, |surfaces, cx| surfaces.refresh(window, cx));
            }
        }
    }

    /// Preview a file in the side panel when in Agent mode, or open it in an
    /// editor tab when in an Editor window.
    fn preview_or_open_file(&mut self, machine: Option<String>, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        match self.mode {
            Mode::Agent => {
                self.surfaces.update(cx, |surfaces, cx| {
                    surfaces.preview_file(machine, path, window, cx);
                });
            }
            Mode::Editor => self.open_file(machine, path, window, cx),
        }
    }

}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // This window's workspace's theme, before anything reads it.
        let choice = self.agent_panel.read(cx).theme_choice();
        crate::style::use_theme(&choice, window, cx);
        let theme = cx.theme().clone();
        self.sync_surface_overlay(window, cx);

        let reserve_window_buttons = !cfg!(target_os = "macos") || !window.is_fullscreen();
        let terminal_mode = self.is_terminal_mode(cx);
        let content = if terminal_mode {
            self.terminal_workspace.update(cx, |tw, cx| tw.render_canvas(window, cx))
        } else {
            match self.mode {
                Mode::Agent => crate::panel_views::cached(self.chat_view.clone()).into_any_element(),
                Mode::Editor => self.render_editor_area(cx),
            }
        };

        let center = div()
            .h_full()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(self.render_header(reserve_window_buttons, cx))
            .when_some(self.render_service_upgrade_banner(cx), |this, banner| this.child(banner))
            .child(div().flex_1().min_h_0().min_w_0().child(content));

        let surfaces_visible = self.surfaces.read(cx).is_visible();
        // Expanded, the panel takes the conversation's place.
        let expanded = self.surfaces.read(cx).is_expanded();
        let surfaces_webview = self.surfaces.read(cx).has_native_webview();
        let inset = window_paddings(window);
        let width = window.viewport_size().width - inset.left - inset.right;
        let sidebar_min = self.sidebar_min_width(cx);
        let (sidebar_width, surfaces_width) = self.side_widths(width, surfaces_visible, sidebar_min);
        let dragging_panels = cx.has_active_drag();

        let sidebar_target = if self.show_sidebar { sidebar_width } else { px(0.) };
        let animated_sidebar_w = gpui_kit::base::spring(
            "workspace-sidebar-width",
            sidebar_target,
            crate::motion::tokens::SPRING_SMOOTH.with_travel(!dragging_panels),
            window,
            cx,
        );
        let sidebar_inner_w = if self.show_sidebar {
            sidebar_width
        } else {
            self.sidebar_width.max(sidebar_min)
        };
        let render_sidebar_panel = self.show_sidebar || animated_sidebar_w > px(0.5);

        let surfaces_target = if surfaces_visible && !expanded {
            surfaces_width
        } else {
            px(0.)
        };
        let animated_surfaces_w = gpui_kit::base::spring(
            "workspace-surfaces-width",
            surfaces_target,
            crate::motion::tokens::SPRING_SMOOTH
                .with_travel(!dragging_panels && !surfaces_webview && !expanded),
            window,
            cx,
        );
        let surfaces_inner_w = if surfaces_visible && surfaces_width > px(0.) {
            surfaces_width
        } else {
            self.surfaces_width.max(px(260.))
        };
        let render_surfaces_panel = !expanded
            && (surfaces_visible || (!surfaces_webview && animated_surfaces_w > px(0.5)));

        let main = div()
            .id("workspace-panels")
            .size_full()
            .flex()
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<PanelDivider>, _, cx| {
                this.resize_panel_at(
                    *event.drag(cx),
                    event.bounds.size.width,
                    event.event.position.x - event.bounds.left(),
                    cx,
                );
            }))
            .when(render_sidebar_panel, |main| {
                main.child(
                    div()
                        .relative()
                        .flex_none()
                        .w(animated_sidebar_w)
                        .h_full()
                        .overflow_hidden()
                        .child(
                            div()
                                .w(sidebar_inner_w)
                                .h_full()
                                .child(self.render_sidebar(reserve_window_buttons, window, cx)),
                        )
                        .when(self.show_sidebar, |this| {
                            this.child(Self::panel_divider(PanelDivider::Sidebar, cx))
                        }),
                )
            })
            .when(!expanded, |main| main.child(center))
            .when(render_surfaces_panel, |main| {
                main.child(
                    div()
                        .relative()
                        .flex_none()
                        .w(animated_surfaces_w)
                        .h_full()
                        .overflow_hidden()
                        .child(
                            div()
                                .w(surfaces_inner_w)
                                .h_full()
                                .child(self.surfaces.clone()),
                        )
                        .when(surfaces_visible, |this| {
                            this.child(Self::panel_divider(PanelDivider::Surfaces, cx))
                        }),
                )
            })
            .when(expanded, |main| main.child(div().flex_1().min_w_0().h_full().child(self.surfaces.clone())));

        let inner = div()
            .when(terminal_mode, |this| {
                this.key_context("TerminalWorkspace")
                    .on_action(cx.listener(|this, _: &SplitPaneRight, window, cx| {
                        this.terminal_workspace.update(cx, |tw, cx| tw.split_focused_pane(SplitAxis::Horizontal, window, cx));
                    }))
                    .on_action(cx.listener(|this, _: &SplitPaneDown, window, cx| {
                        this.terminal_workspace.update(cx, |tw, cx| tw.split_focused_pane(SplitAxis::Vertical, window, cx));
                    }))
                    .on_action(cx.listener(|this, _: &CloseTerminalTab, window, cx| {
                        this.terminal_workspace.update(cx, |tw, cx| tw.close_tab(None, window, cx));
                    }))
                    .on_action(cx.listener(|this, _: &ToggleZoomPane, window, cx| {
                        this.terminal_workspace.update(cx, |tw, cx| tw.toggle_zoom_pane(window, cx));
                    }))
                    .on_action(cx.listener(|this, _: &EqualizePanes, _, cx| {
                        this.terminal_workspace.update(cx, |tw, cx| tw.equalize_panes(cx));
                    }))
                    .on_action(cx.listener(|this, _: &FocusNextPane, window, cx| {
                        this.terminal_workspace.update(cx, |tw, cx| tw.cycle_pane(1, window, cx));
                    }))
                    .on_action(cx.listener(|this, _: &FocusPrevPane, window, cx| {
                        this.terminal_workspace.update(cx, |tw, cx| tw.cycle_pane(-1, window, cx));
                    }))
                    .on_action(cx.listener(|this, _: &FocusPaneLeft, window, cx| {
                        this.terminal_workspace.update(cx, |tw, cx| tw.focus_pane_in_direction(FocusDirection::Left, window, cx));
                    }))
                    .on_action(cx.listener(|this, _: &FocusPaneRight, window, cx| {
                        this.terminal_workspace.update(cx, |tw, cx| tw.focus_pane_in_direction(FocusDirection::Right, window, cx));
                    }))
                    .on_action(cx.listener(|this, _: &FocusPaneUp, window, cx| {
                        this.terminal_workspace.update(cx, |tw, cx| tw.focus_pane_in_direction(FocusDirection::Up, window, cx));
                    }))
                    .on_action(cx.listener(|this, _: &FocusPaneDown, window, cx| {
                        this.terminal_workspace.update(cx, |tw, cx| tw.focus_pane_in_direction(FocusDirection::Down, window, cx));
                    }))
                    .on_action(cx.listener(|this, _: &NewTerminalPage, window, cx| {
                        this.terminal_workspace.update(cx, |tw, cx| tw.create_page(None, None, window, cx));
                    }))
            })
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(div().flex_1().min_h_0().child(if self.settings_open {
                use crate::motion::MotionExt as _;
                div()
                    .size_full()
                    .child(self.settings.clone())
                    .enter_slide_y(("settings-open", self.settings_epoch), crate::motion::tokens::SLIDE_CONTENT_Y)
                    .into_any_element()
            } else {
                main.into_any_element()
            }))
            .when(draws_window_buttons(window), |this| this.child(self.render_window_buttons(window, cx)))
            .when(self.mode == Mode::Editor && !self.settings_open, |this| {
                this.child(self.render_status_bar(cx))
            });

        div()
            .key_context("Workspace")
            .size_full()
            .on_action(cx.listener(Self::open_folder))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::toggle_git_panel))
            .on_action(cx.listener(Self::toggle_terminal))
            .on_action(cx.listener(Self::open_surface))
            .on_action(cx.listener(Self::refresh_project))
            .on_action(cx.listener(Self::open_editor))
            .on_action(cx.listener(Self::new_thread))
            .on_action(cx.listener(Self::new_tab))
            .on_action(cx.listener(|this, _: &ReopenTab, window, cx| {
                if this.is_terminal_mode(cx) {
                    this.terminal_workspace.update(cx, |tw, cx| tw.reopen_tab(window, cx));
                } else {
                    this.with_tabs(window, cx, |panel, window, cx| panel.reopen_tab(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                if this.is_terminal_mode(cx) {
                    this.terminal_workspace.update(cx, |tw, cx| tw.cycle_tab(1, window, cx));
                } else {
                    this.with_tabs(window, cx, |panel, window, cx| panel.cycle_tab(1, window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| {
                if this.is_terminal_mode(cx) {
                    this.terminal_workspace.update(cx, |tw, cx| tw.cycle_tab(-1, window, cx));
                } else {
                    this.with_tabs(window, cx, |panel, window, cx| panel.cycle_tab(-1, window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &SelectTab1, window, cx| {
                if this.is_terminal_mode(cx) {
                    this.terminal_workspace.update(cx, |tw, cx| tw.select_tab(0, window, cx));
                } else {
                    this.with_tabs(window, cx, |p, w, cx| p.select_tab(0, w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &SelectTab2, window, cx| {
                if this.is_terminal_mode(cx) {
                    this.terminal_workspace.update(cx, |tw, cx| tw.select_tab(1, window, cx));
                } else {
                    this.with_tabs(window, cx, |p, w, cx| p.select_tab(1, w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &SelectTab3, window, cx| {
                if this.is_terminal_mode(cx) {
                    this.terminal_workspace.update(cx, |tw, cx| tw.select_tab(2, window, cx));
                } else {
                    this.with_tabs(window, cx, |p, w, cx| p.select_tab(2, w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &SelectTab4, window, cx| {
                if this.is_terminal_mode(cx) {
                    this.terminal_workspace.update(cx, |tw, cx| tw.select_tab(3, window, cx));
                } else {
                    this.with_tabs(window, cx, |p, w, cx| p.select_tab(3, w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &SelectTab5, window, cx| {
                if this.is_terminal_mode(cx) {
                    this.terminal_workspace.update(cx, |tw, cx| tw.select_tab(4, window, cx));
                } else {
                    this.with_tabs(window, cx, |p, w, cx| p.select_tab(4, w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &SelectTab6, window, cx| {
                if this.is_terminal_mode(cx) {
                    this.terminal_workspace.update(cx, |tw, cx| tw.select_tab(5, window, cx));
                } else {
                    this.with_tabs(window, cx, |p, w, cx| p.select_tab(5, w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &SelectTab7, window, cx| {
                if this.is_terminal_mode(cx) {
                    this.terminal_workspace.update(cx, |tw, cx| tw.select_tab(6, window, cx));
                } else {
                    this.with_tabs(window, cx, |p, w, cx| p.select_tab(6, w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &SelectTab8, window, cx| {
                if this.is_terminal_mode(cx) {
                    this.terminal_workspace.update(cx, |tw, cx| tw.select_tab(7, window, cx));
                } else {
                    this.with_tabs(window, cx, |p, w, cx| p.select_tab(7, w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &SelectLastTab, window, cx| {
                if this.is_terminal_mode(cx) {
                    this.terminal_workspace.update(cx, |tw, cx| tw.select_last_tab(window, cx));
                } else {
                    this.with_tabs(window, cx, |panel, window, cx| panel.select_last_tab(window, cx));
                }
            }))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::open_usage))
            .on_action(cx.listener(Self::search))
            // Linux has no title bar of its own here: a press anywhere in
            // the header row drags the window once it has moved far enough.
            .when(cfg!(target_os = "linux"), |this| {
                this.on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, window, _| {
                    let top = event.position.y - window_paddings(window).top;
                    this.window_drag = (event.click_count == 1 && top < layout::HEADER).then_some(event.position);
                }))
                .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                    let Some(from) = this.window_drag else { return };
                    // Let go, or dragging something of its own, such as a panel divider.
                    if !event.dragging() || cx.has_active_drag() {
                        this.window_drag = None;
                        return;
                    }
                    let moved = event.position - from;
                    if moved.x.abs() > WINDOW_DRAG_SLOP || moved.y.abs() > WINDOW_DRAG_SLOP {
                        this.window_drag = None;
                        window.start_window_move();
                    }
                }))
            })
            .child(inner)
    }
}
