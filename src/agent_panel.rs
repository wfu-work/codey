//! Agent mode: a list of threads and a conversation with a coding agent.

use crate::style::AppButtonStyle as _;

mod bots_ui;
mod choice_card;
mod composer;
mod conversation;
mod machines;
mod sidebar;
mod turns;
mod ui_cards;
#[cfg(test)]
mod tests;
use turns::*;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
};

use agl::protocol::AgentInfo;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    input::{InputEvent, Textarea, TextareaState},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu},
    WindowExt as _,
    popover::Popover,
    Disableable as _,
    shimmer::ShimmerText,
    spinner::Spinner,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use std::{cell::{Ref, RefCell, RefMut}, rc::Rc};

use codey_core::turn_cards::{AutomationSetupCard, extract_automation_setup_cards};
use codey_core::ui_cards::{MessageSegment, has_ui_cards, split_message_ui_segments};
use crate::hub::{Hub, HubEvent, PromptState, Shared};

use crate::{
    agent_icons::{agent_color, agent_icon},
    agl_bridge,
    file_tree::DraggedFile,
    git::ProjectGit,
    chat_tabs::TabSet,
    i18n::{t, tf},
    image_clipboard::copy_image_menu,
    model_picker::{ModelPicker, ModelPickerEvent, model_display_name},
    project_avatar::{ProjectAvatar, avatar_size},
    project_dialog::{ProjectDialog, ProjectDialogEvent},
    project_filter::{ProjectFilter, ProjectFilterEvent, ProjectSelection},
    workspace_switcher::{MenuDevice, WorkspaceMenu, WorkspaceMenuEvent},
    remote,
    tasks::{RunContext, ScheduledTask},
    project_picker::{ProjectPicker, ProjectPickerEvent, ProjectPickerSelection},
    threads::{
        ACCESS_LEVELS, CacheMiss, ChatItem, Thread, ToolStatus, TurnUsage, access_name, agent_name,
        UserMessage, clock_time, display_title, is_image_path,
        Worktree, format_tokens, now_secs, project_label, save_pasted_image,
    },
};
use crate::style::{
    layout,
    size::{TEXT, ICON},
};

/// Threads listed per project before "Show more".
const THREADS_PER_PROJECT: usize = 8;

/// An error line for display. The errors Codey writes itself are stored in
/// English and shown in the current language; agents' own errors pass through.
pub fn display_error(text: &str) -> String {
    match text {
        "Interrupted" => t("Interrupted").into(),
        "The turn failed" => t("The turn failed").into(),
        other => other.to_string(),
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Which section the Agent sidebar currently shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SidebarTab {
    Projects,
    Chats,
    Bots,
    Terminal,
}

impl SidebarTab {
    fn from_setting(value: Option<&str>) -> Self {
        match value {
            Some("chats" | "chat") => Self::Chats,
            Some("bots") => Self::Bots,
            Some("terminal" | "terminals") => Self::Terminal,
            _ => Self::Projects,
        }
    }

    fn as_setting(self) -> &'static str {
        match self {
            Self::Projects => "projects",
            Self::Chats => "chats",
            Self::Bots => "bots",
            Self::Terminal => "terminal",
        }
    }
}

/// What a tab in the header shows.
pub struct ChatTab {
    /// The thread it shows; `None` for a new thread.
    pub id: Option<u64>,
    pub title: String,
    pub icon: ChatTabIcon,
    pub running: bool,
}

#[derive(Clone)]
pub enum ChatTabIcon {
    New,
    Agent(String),
    Bot { id: String, avatar: String },
    Group(u64),
}

pub(crate) struct GroupOverview {
    pub thread: u64,
    pub title: String,
    pub member_names: Vec<String>,
    pub member_count: usize,
    pub shared_access: Option<String>,
    pub folder: Option<PathBuf>,
    pub editable: bool,
}

impl ChatTab {
    fn from_thread(id: Option<u64>, state: &Shared) -> Self {
        let Some(thread) = id.and_then(|id| state.thread(id)) else {
            return Self { id, title: t("New thread").into(), icon: ChatTabIcon::New, running: false };
        };
        let running = state.is_busy(thread.id);
        if thread.is_bot_chat()
            && let Some(bot) = thread.bot.as_deref().and_then(|id| state.store.bot(id))
        {
            return Self {
                id,
                title: bot.name.clone(),
                icon: ChatTabIcon::Bot { id: bot.id.clone(), avatar: bot.avatar.clone() },
                running: running || !state.group_busy(thread.id).is_empty(),
            };
        }
        if thread.is_group_chat() {
            return Self {
                id,
                title: state.store.group_of(thread).map_or(&thread.title, |group| &group.name).clone(),
                icon: ChatTabIcon::Group(thread.id),
                running: running || !state.group_busy(thread.id).is_empty(),
            };
        }
        Self { id, title: display_title(&thread.title), icon: ChatTabIcon::Agent(thread.agent.clone()), running }
    }
}

/// The agent the private composer's picker can open. Keep an installed
/// selection even if it was later disabled for new chats. When the chosen
/// CLI is missing, the fallback is offered for explicit selection only.
fn private_chat_selection(
    thread: &Thread,
    detected: Option<&[AgentInfo]>,
    enabled: &[String],
    preferred: Option<&str>,
) -> (Option<String>, Option<String>, Option<String>) {
    let agents = detected.unwrap_or_default();
    if agents.iter().any(|a| a.available && a.id == thread.agent) {
        return (Some(thread.agent.clone()), thread.model.clone(), thread.effort.clone());
    }
    (crate::bots::available_agent(agents, enabled, preferred).map(|a| a.id.clone()), None, None)
}

fn needs_private_agent_choice(thread: &Thread, offered: Option<&str>) -> bool {
    thread.is_bot_chat() && !thread.agent.is_empty() && offered != Some(thread.agent.as_str())
}

pub(crate) enum BotModelState {
    Detecting,
    Failed,
    EnableAgents,
    InstallLocal,
    NoneInstalled,
    Ready {
        agent: String,
        label: String,
        effort: Option<String>,
        running: bool,
    },
}

pub enum AgentPanelEvent {
    OpenFile { machine: Option<String>, path: PathBuf },
    OpenDirectory { machine: Option<String>, path: PathBuf },
    OpenUrl { machine: Option<String>, url: String },
    OpenGenerativeUi { thread_id: u64, title: String, card: codey_core::ui_cards::UiCard },
    OpenProjectInEditor { machine: Option<String>, project: PathBuf },
    SwitchProject(Option<PathBuf>),
    TurnFinished,
    /// A scheduled task was added, changed, removed, or ran.
    TasksChanged,
    /// Open a terminal on `machine` (`None` = this device), optionally running `command`.
    RunInTerminal { machine: Option<String>, command: Option<String> },
    /// Move an existing agent operation into a terminal tab.
    ShowAgentOperation(SharedString, Entity<crate::surfaces::TerminalSurface>),
    /// Open Settings → Agents for `machine` (`None` = this device).
    OpenAgentSettings(Option<String>),
    /// Open Settings → Automation for `machine` (`None` = this device).
    OpenAutomationSettings(Option<String>),
    /// Open Settings → Workspaces.
    OpenWorkspaceSettings,
    /// Open Settings → Scheduled tasks on the task with this id.
    OpenTask(String),
    /// Close the top-right overview popover (e.g. after picking a bot's model there).
    CloseOverview,
    /// Open the top-right overview popover directly on the model picker (for bot chats).
    OpenOverviewModelPicker,
    #[cfg(feature = "artifacts")]
    OpenArtifacts,
}

#[derive(Clone, Debug)]
enum RemoteLookup<T> {
    Pending,
    Ready(T),
}

pub struct AgentPanel {
    /// What every window shares (`crate::hub`), and the same state to read
    /// without going through the app context.
    hub: Entity<Hub>,
    shared: Rc<RefCell<Shared>>,
    /// The workspace this window shows.
    workspace: Option<String>,
    entity_id: EntityId,
    project: Option<PathBuf>,
    active: Option<u64>,
    /// The agents of `agents_machine`: the open thread's machine, or the
    /// next new thread's.
    agents: Option<Result<Vec<AgentInfo>, String>>,
    agents_machine: Option<String>,
    /// The machine the next new thread runs on; `None` is this one.
    machine: Option<String>,
    /// The composer's project/bot menu, and whether it is open.
    project_picker: Entity<ProjectPicker>,
    project_picker_open: bool,
    /// Bot picked on the new-conversation screen: sending opens its private chat.
    picked_bot: Option<String>,
    /// The workspace menu at the top of the sidebar, and whether it is open.
    workspace_menu: Entity<WorkspaceMenu>,
    workspace_menu_open: bool,
    /// The dialog that makes or renames a project, while it is up.
    project_dialog: Option<(Entity<ProjectDialog>, Subscription)>,
    /// The Projects section's filter menu, and whether it is open.
    project_filter: Entity<ProjectFilter>,
    project_filter_open: bool,
    /// The one project the sidebar shows, picked in that menu; `None` shows all.
    shown_project: ProjectSelection,
    /// The agent, model, effort and access level for the next new thread.
    agent: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    access: String,
    /// Whether a new thread on a git project gets a worktree of its own.
    use_worktree: bool,
    /// The worktree of the project a new thread goes on in, with the
    /// threads already there, instead.
    reuse_worktree: Option<Worktree>,
    picker: Entity<ModelPicker>,
    picker_open: bool,
    overview_picker_open: bool,
    /// Open composer popovers/dropdowns that could overlap a side-panel native WebView.
    open_composer_menus: HashSet<&'static str>,
    /// Interactive choice/question card drafts keyed by `(thread_id, item_ix)`.
    choice_card_drafts: HashMap<(u64, usize), choice_card::ChoiceCardDraft>,
    /// Monotonic revision bumped whenever a choice card's selection/custom input changes.
    choice_card_rev: u64,
    /// State for declarative `codey-ui` inline cards (secrets, forms, carousels, tables).
    ui_cards_state: RefCell<ui_cards::UiCardsStore>,
    /// Bumped whenever a `codey-ui` card updates so virtualized rows re-measure.
    ui_card_rev: u64,
    /// Threads of closed tabs, most recent last, for reopening.
    closed_tabs: Vec<u64>,
    /// Threads where the user opted to keep full history instead of compacting
    /// before the next send after prompt cache expiry.
    keep_full_history: HashSet<u64>,
    sidebar_tab: SidebarTab,
    /// Sidebar sections collapsed while using the unified List layout.
    collapsed_sections: HashSet<SidebarTab>,
    /// Archived threads are listed at the foot of the sidebar, folded.
    archived_expanded: bool,
    /// The background tasks above the composer are listed one by one.
    tasks_expanded: bool,
    /// Redraws once a second while a shown background task runs (its time).
    tasks_tick: Option<Task<()>>,
    all_flat_threads: bool,
    navigation_history: Vec<u64>,
    navigation_index: usize,
    all_projects: bool,
    expanded_projects: HashSet<PathBuf>,
    /// Projects showing all their threads, not only the latest few.
    long_projects: HashSet<Option<PathBuf>>,
    expanded: HashSet<(u64, usize)>,
    /// Tool groups the user opened (true) or closed (false), by first item.
    groups: HashMap<(u64, usize), bool>,
    /// "Worked for …" folds the user opened, by the turn's first work item.
    worked: HashSet<(u64, usize)>,
    /// "Worked for …" folds toggled at least once, so initial mount stays static.
    worked_toggled: HashSet<(u64, usize)>,
    /// The answer last copied, to show a check.
    copied: Option<(u64, usize)>,
    composer: Entity<TextareaState>,
    composer_view: Entity<crate::panel_views::ComposerView>,
    composer_has_text: bool,
    composer_is_artifacts: bool,
    composer_mention_active: bool,
    /// The highlighted mention suggestion, if enabled for the current edit.
    mention_selection: Option<usize>,
    /// Whether `composer` is configured to start at a single row (for bot chats).
    composer_single_line: bool,
    /// Whether the bot composer has expanded from its single-line pill into a
    /// multi-line card. Latched across soft-wrap width changes to avoid flicker.
    bot_composer_expanded: bool,
    /// Files attached to the composer, sent with the next message.
    attachments: Vec<PathBuf>,
    /// Source device ID for composer attachments dragged from a remote file tree.
    remote_attachments: HashMap<PathBuf, String>,
    git_project: Option<(Option<String>, PathBuf)>,
    project_git: Option<ProjectGit>,
    ssh_branch: Option<String>,
    git_poll: Option<Task<()>>,
    start_branch: Option<String>,
    /// The transcript, virtualized: one row per turn (and one for the
    /// "Working…" line), laid out only while in view. It follows the tail
    /// as a reply grows; scrolling up stops that, so a running turn cannot
    /// drag the reader back down, and scrolling back to the end resumes it.
    chat_list: ListState,
    /// The thread the rows are of, its turns, and a cheap signature of each
    /// row, to tell the list which rows to measure again.
    chat_thread: Option<u64>,
    chat_turns: Vec<Turn>,
    chat_sigs: Vec<u64>,
    /// Whether the transcript keeps to its end, as the list last reported.
    follow: bool,
    /// The transcript row at the top of the view, for the question rail.
    chat_top: usize,
    /// The question rail's mark under the pointer: its row.
    rail_hover: Option<usize>,
    /// Whether the transcript is wide enough for the question rail beside
    /// its text (as last laid out).
    rail_fits: bool,
    /// The dialog making or editing a bot, while it is up.
    bot_dialog: Option<(Entity<crate::bot_dialog::BotDialog>, Subscription)>,
    /// The dialog starting or editing a group chat, while it is up.
    group_dialog: Option<(Entity<crate::bot_dialog::GroupDialog>, Subscription)>,
    /// The bot/group chat transcript, virtualized with `ListState` so only rows
    /// in view (and a margin) are built and laid out.
    group_list: ListState,
    group_thread: Option<u64>,
    group_rows: Vec<bots_ui::GroupChatRow>,
    group_sigs: Vec<u64>,
    group_follow: bool,
    collapsed_peer_cards: HashSet<String>,
    /// Cached default workspace directory for `(machine, bot_id)` on remote devices.
    remote_bot_workspaces: RemoteWorkspaceCache,
    /// Cached remote file modification times (Unix seconds) for `(machine, path)`.
    remote_file_mtimes: RemoteMtimeCache,
    /// Cached local preview paths for remote generated images `(machine, remote_path)`.
    remote_image_previews: RemotePreviewCache,
    /// Bumped whenever an async remote workspace or mtime lookup completes so
    /// virtualized remote chat rows re-measure.
    remote_probe_rev: u64,
    _subscriptions: Vec<Subscription>,
}

type RemoteWorkspaceCache = RefCell<HashMap<(String, String), RemoteLookup<Option<PathBuf>>>>;
type RemoteMtimeCache = RefCell<HashMap<(String, PathBuf), RemoteLookup<Option<u64>>>>;
type RemotePreviewCache = RefCell<HashMap<(String, PathBuf), RemoteLookup<Option<PathBuf>>>>;

impl EventEmitter<AgentPanelEvent> for AgentPanel {}

impl AgentPanel {
    /// A window's panel, on `workspace`; else on the one used last, or one
    /// no other window shows.
    pub fn new(workspace: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 12)
                .submit_on_enter(true)
                .placeholder(t("Ask anything, or describe a change to make"))
        });
        let picker = cx.new(|cx| ModelPicker::new(window, cx));
        let project_picker = cx.new(|cx| ProjectPicker::new(window, cx));
        let project_filter = cx.new(|cx| ProjectFilter::new(window, cx));
        let workspace_menu = cx.new(|cx| WorkspaceMenu::new(window, cx));
        let composer_view = {
            let panel = cx.entity();
            cx.new(|cx| crate::panel_views::ComposerView::new(&panel, cx))
        };
        let mut subscriptions = vec![
            cx.subscribe_in(&workspace_menu, window, Self::on_workspace_menu),
            cx.subscribe(&project_filter, |this, _, event: &ProjectFilterEvent, cx| {
                match event {
                    ProjectFilterEvent::Pick(selection) => {
                        this.shown_project = selection.clone();
                        this.all_flat_threads = false;
                        if let ProjectSelection::Project(project) = selection {
                            this.expanded_projects.insert(project.clone());
                        }
                        this.project_filter_open = false;
                    }
                    ProjectFilterEvent::Sort(sort) => {
                        this.sm().store.project_sort = *sort;
                        this.s().store.save();
                        cx.refresh_windows();
                    }
                    ProjectFilterEvent::FlatByTime(flat) => {
                        this.sm().store.flat_project_threads = *flat;
                        this.s().store.save();
                        this.project_filter_open = false;
                        cx.refresh_windows();
                    }
                }
                cx.notify();
            }),
            cx.subscribe_in(
                &composer,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::PressEnter { shift: false, .. } => this.send(window, cx),
                        // Only redraw the isolated composer view when its chrome
                        // state actually changes (empty/non-empty send button,
                        // bot single/multi-line expansion, or group `@mention`).
                        InputEvent::Change => {
                            let (has_text, is_artifacts, mention_active, expand_changed) = {
                                let input = this.composer.read(cx);
                                let text = input.value();
                                let has_text = !text.trim().is_empty();
                                let is_artifacts = this.is_artifacts_command(&text);
                                let group_chat = this.active_thread().is_some_and(|t| t.is_group_chat());
                                let mention_active = group_chat
                                    && input.selected_range() == (input.cursor()..input.cursor())
                                    && bots_ui::has_mention_query(&text, input.cursor());
                                let expand_changed = this.composer_single_line
                                    && this.bot_composer_expanded != this.compute_bot_composer_expanded(&text, cx);
                                (has_text, is_artifacts, mention_active, expand_changed)
                            };
                            let mut dirty = false;
                            if has_text != this.composer_has_text {
                                this.composer_has_text = has_text;
                                dirty = true;
                            }
                            if is_artifacts != this.composer_is_artifacts {
                                this.composer_is_artifacts = is_artifacts;
                                dirty = true;
                            }
                            if mention_active {
                                this.mention_selection = Some(0);
                                this.composer_mention_active = true;
                                dirty = true;
                            } else if this.composer_mention_active || this.mention_selection.is_some() {
                                this.mention_selection = None;
                                this.composer_mention_active = false;
                                dirty = true;
                            }
                            if expand_changed {
                                dirty = true;
                            }
                            if dirty {
                                this.notify_composer(cx);
                            }
                        }
                        InputEvent::Blur => {
                            let had_mention = this.mention_selection.take().is_some()
                                || std::mem::take(&mut this.composer_mention_active);
                            if had_mention {
                                this.notify_composer(cx);
                            }
                        }
                        _ => {}
                    }
                },
            ),
            cx.observe(&composer, {
                let mut last_selection = 0..0;
                let mut last_wrap_rows = 1usize;
                move |this, composer, cx| {
                    let (selection, wrap_rows, text_for_expand) = {
                        let input = composer.read(cx);
                        let selection = input.selected_range();
                        let wrap_rows = input.display_map().wrap_row_count();
                        let text_for_expand = (this.composer_single_line && wrap_rows != last_wrap_rows)
                            .then(|| input.value());
                        (selection, wrap_rows, text_for_expand)
                    };
                    let mut dirty = false;
                    if selection != last_selection {
                        last_selection = selection;
                        if this.mention_selection.is_some() {
                            dirty = true;
                        }
                    }
                    if wrap_rows != last_wrap_rows {
                        last_wrap_rows = wrap_rows;
                        if let Some(text) = text_for_expand
                            && this.bot_composer_expanded != this.compute_bot_composer_expanded(&text, cx)
                        {
                            dirty = true;
                        }
                    }
                    if dirty {
                        this.notify_composer(cx);
                    }
                }
            }),
            cx.subscribe_in(&picker, window, Self::on_picker_event),
            cx.subscribe_in(&project_picker, window, Self::on_project_picker),
            // Model names and efforts arrive as the picker loads them.
            // Ignore search/hover redraws inside the picker popup.
            cx.observe(&picker, {
                let mut last_rev = 0u64;
                move |_, picker, cx| {
                    let rev = picker.read(cx).models_rev();
                    if rev != last_rev {
                        last_rev = rev;
                        cx.notify();
                    }
                }
            }),
        ];

        // Detecting agents starts agl and probes every CLI's version.
        cx.on_next_frame(window, |this, _, cx| {
            let machine = this.machine.clone();
            this.agents_machine = machine.clone();
            this.picker.update(cx, |picker, cx| picker.set_machine(machine.clone(), cx));
            this.detect_agents(machine, cx);
        });

        let hub = crate::hub::hub(cx);
        let shared = hub.read(cx).shared();
        subscriptions.push(cx.subscribe_in(&hub, window, Self::on_hub_event));
        subscriptions.push(cx.observe(&hub, |_, _, cx| cx.notify()));
        let window_handle = window.window_handle();
        cx.on_release({
            let shared = shared.clone();
            move |this, _| {
                let mut s = shared.borrow_mut();
                s.views_mut().remove(&this.entity_id.as_u64());
                s.save_windows();
            }
        })
        .detach();
        crate::hub_view::prune(&mut shared.borrow_mut(), cx);
        shared.borrow_mut().store.close_hidden_chat_tabs();
        let borrowed = shared.borrow();
        let store = &borrowed.store;
        crate::style::set_typography(store.typography.clone(), cx);
        if let Some(theme) = store.theme.clone() {
            crate::style::set_choice(theme, window, cx);
        }
        // Rows well above and below the view stay laid out, so a fast
        // scroll rarely shows a row being measured.
        let group_list = ListState::new(0, ListAlignment::Top, px(1200.));
        group_list.set_follow_mode(FollowMode::Tail);
        {
            let panel = cx.weak_entity();
            group_list.set_scroll_handler(move |event, _, cx| {
                let following = event.is_following_tail;
                panel
                    .update(cx, |this, cx| {
                        if this.group_follow != following {
                            this.group_follow = following;
                            cx.notify();
                        }
                    })
                    .ok();
            });
        }
        let chat_list = ListState::new(0, ListAlignment::Top, px(1200.));
        chat_list.set_follow_mode(FollowMode::Tail);
        {
            let panel = cx.weak_entity();
            chat_list.set_scroll_handler(move |event, _, cx| {
                let following = event.is_following_tail;
                let top = event.visible_range.start;
                panel
                    .update(cx, |this, cx| {
                        if this.follow != following || this.chat_top != top {
                            this.follow = following;
                            this.chat_top = top;
                            cx.notify();
                        }
                    })
                    .ok();
            });
        }
        let workspace = {
            let free = |id: &String| !borrowed.views().values().any(|v| v.workspace.as_ref() == Some(id));
            workspace
                .filter(|id| store.workspaces.iter().any(|w| &w.id == id))
                .or_else(|| store.active_workspace.clone().filter(free))
                .or_else(|| store.workspaces.iter().map(|w| w.id.clone()).find(free))
                .or_else(|| store.active_workspace.clone())
        };
        let machine = store.workspaces.iter().find(|w| Some(&w.id) == workspace.as_ref()).and_then(|w| w.device.clone());
        let (agent, model, effort, access) = (store.agent.clone(), store.model.clone(), store.effort.clone(), store.access.clone());
        let sidebar_tab = SidebarTab::from_setting(store.tab.as_deref());
        drop(borrowed);
        let entity_id = cx.entity_id();
        {
            let mut s = shared.borrow_mut();
            s.views_mut().insert(entity_id.as_u64(), crate::hub_view::WindowRef::view(window_handle, cx.weak_entity(), workspace.clone()));
            s.save_windows();
        }
        Self {
            hub,
            shared,
            workspace,
            entity_id,
            machine: machine.clone(),
            agents_machine: machine,
            project_picker,
            project_picker_open: false,
            picked_bot: None,
            workspace_menu,
            workspace_menu_open: false,
            project_dialog: None,
            project_filter,
            project_filter_open: false,
            shown_project: ProjectSelection::All,
            agent,
            model,
            effort,
            access,
            use_worktree: false,
            reuse_worktree: None,
            picker,
            picker_open: false,
            overview_picker_open: false,
            open_composer_menus: HashSet::new(),
            choice_card_drafts: HashMap::new(),
            choice_card_rev: 0,
            ui_cards_state: RefCell::new(ui_cards::UiCardsStore::default()),
            ui_card_rev: 0,
            closed_tabs: Vec::new(),
            keep_full_history: HashSet::new(),
            sidebar_tab,
            collapsed_sections: HashSet::new(),
            archived_expanded: false,
            tasks_expanded: false,
            tasks_tick: None,
            all_flat_threads: false,
            navigation_history: Vec::new(),
            navigation_index: 0,
            all_projects: false,
            expanded_projects: HashSet::new(),
            long_projects: HashSet::new(),
            project: None,
            active: None,
            agents: None,
            expanded: HashSet::new(),
            groups: HashMap::new(),
            worked: HashSet::new(),
            worked_toggled: HashSet::new(),
            copied: None,
            composer,
            composer_view,
            composer_has_text: false,
            composer_is_artifacts: false,
            composer_mention_active: false,
            mention_selection: None,
            composer_single_line: false,
            bot_composer_expanded: false,
            attachments: Vec::new(),
            remote_attachments: HashMap::new(),
            git_project: None,
            project_git: None,
            ssh_branch: None,
            git_poll: None,
            start_branch: None,
            chat_list,
            chat_thread: None,
            chat_turns: Vec::new(),
            chat_sigs: Vec::new(),
            follow: true,
            chat_top: 0,
            rail_hover: None,
            rail_fits: false,
            bot_dialog: None,
            group_dialog: None,
            group_list,
            group_thread: None,
            group_rows: Vec::new(),
            group_sigs: Vec::new(),
            group_follow: true,
            collapsed_peer_cards: HashSet::new(),
            remote_bot_workspaces: RefCell::new(HashMap::new()),
            remote_file_mtimes: RefCell::new(HashMap::new()),
            remote_image_previews: RefCell::new(HashMap::new()),
            remote_probe_rev: 0,
            _subscriptions: subscriptions,
        }
    }

    pub fn set_project(&mut self, project: Option<PathBuf>, cx: &mut Context<Self>) {
        // Opening an existing conversation can change the root without
        // restoring a removed project to the list.
        let listed = project.as_ref().filter(|path| {
            !self.s().store.workspaces.iter().any(|ws| Some(&ws.id) == self.workspace.as_ref() && ws.removed(path))
        });
        if let Some(project) = listed {
            // Start with the current repository's conversations visible.
            if self.project.is_none() && self.expanded_projects.is_empty() {
                self.expanded_projects.insert(project.clone());
            }
            self.sm().store.projects.retain(|p| p != project);
            self.sm().store.projects.insert(0, project.clone());
            // A folder opened here joins the workspace shown, when it is this device's.
            let active = self.workspace.clone();
            if let Some(ws) = self.sm().store.workspaces.iter_mut().find(|w| Some(&w.id) == active.as_ref() && w.device.is_none()) {
                ws.add_project(project);
            }
        }
        if self.s().store.last_project.as_ref() != listed || listed.is_some() {
            self.sm().store.last_project = listed.cloned();
            self.s().store.save();
        }
        if self.project == project {
            return;
        }
        self.project = project;
        // Each project has its own tabs; show the one last active there.
        let current = self.tab_set_mut().current();
        self.active = current;
        if let Some(id) = current
            && self.s().thread(id).is_some_and(|t| t.machine.is_some())
        {
            self.request_remote_thread(id, true);
        }
        self.sync_machine(cx);
        cx.notify();
    }

    pub fn composer_focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.read(cx).focus_handle(cx)
    }

    fn focus_composer(&self, window: &mut Window, cx: &mut App) {
        self.composer_focus_handle(cx).focus(window, cx);
    }

    /// A new thread opens in a tab of its own.
    pub fn new_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let preferred = if self.project.is_some() { SidebarTab::Projects } else { SidebarTab::Chats };
        self.leave_terminal_tab(Some(preferred));
        self.new_tab(window, cx);
    }

    // ---- Tabs ---------------------------------------------------------------

    /// The open project's tabs in the workspace shown, if any yet.
    fn tab_set(&self) -> Option<Ref<'_, TabSet>> {
        let workspace = &self.workspace;
        let project = &self.project;
        Ref::filter_map(self.s(), |s| s.store.tabs.iter().find(|t| &t.project == project && &t.workspace == workspace)).ok()
    }

    /// The open project's tabs in the workspace shown, created on first use.
    fn tab_set_mut(&mut self) -> RefMut<'_, TabSet> {
        let workspace = self.workspace.clone();
        let project = self.project.clone();
        RefMut::map(self.sm(), |s| {
            let tabs = &mut s.store.tabs;
            let ix = match tabs.iter().position(|t| t.project == project && t.workspace == workspace) {
                Some(ix) => ix,
                None => match tabs.iter().position(|t| t.project == project && t.workspace.is_none()) {
                    // Tabs from before workspaces join the first one to open them.
                    Some(ix) => {
                        tabs[ix].workspace = workspace;
                        ix
                    }
                    None => {
                        tabs.push(TabSet::new(project, workspace));
                        tabs.len() - 1
                    }
                },
            };
            &mut tabs[ix]
        })
    }

    /// Tell the other windows what this one shows.
    fn report(&self) {
        let mut s = self.sm();
        let Some(view) = s.views_mut().get_mut(&self.entity_id.as_u64()) else { return };
        view.active = self.active;
        if view.workspace != self.workspace {
            view.workspace = self.workspace.clone();
            s.save_windows();
        }
    }

    /// Whether any tab shows a thread; a lone new tab cannot be closed.
    pub fn has_open_thread(&self) -> bool {
        self.tab_set().is_some_and(|s| s.tabs.iter().any(Option::is_some))
    }

    /// The open project's tabs, and the active one.
    pub fn tab_items(&self) -> (Vec<ChatTab>, usize) {
        let (tabs, active) = match self.tab_set() {
            Some(set) => (set.tabs.clone(), set.active),
            None => (vec![self.active], 0),
        };
        let s = self.s();
        let items = tabs.into_iter().map(|id| ChatTab::from_thread(id, &s)).collect();
        (items, active)
    }

    /// Give a thread a title of the user's own.
    pub fn rename_thread(&mut self, id: u64, title: &str, cx: &mut Context<Self>) {
        let title: String = title.trim().chars().take(120).collect();
        if title.is_empty() {
            return;
        }
        if let Some(mut thread) = self.thread_mut(id) {
            thread.title = title;
        }
        self.s().store.save();
        cx.notify();
    }

    /// Close every tab but `ix`; the threads stay in the sidebar.
    pub fn close_other_tabs(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let closed = self.tab_set_mut().close_others(ix);
        self.closed_tabs.extend(closed);
        self.show_active_tab(window, cx);
    }

    /// Close the tabs after `ix`.
    pub fn close_tabs_to_right(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let closed = self.tab_set_mut().close_right(ix);
        self.closed_tabs.extend(closed);
        self.show_active_tab(window, cx);
    }

    /// Show what the active tab holds.
    fn show_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.tab_set_mut().current();
        match current {
            Some(id) => self.select_thread(id, window, cx),
            None => {
                self.active = None;
                self.sync_machine(cx);
                self.focus_composer(window, cx);
            }
        }
        self.s().store.save();
        cx.notify();
    }

    pub fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picked_bot = None;
        self.tab_set_mut().open_new();
        self.show_active_tab(window, cx);
    }

    /// Close tab `ix`, or the active one. The thread stays in the sidebar.
    pub fn close_tab(&mut self, ix: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let closed = {
            let mut set = self.tab_set_mut();
            let ix = ix.unwrap_or(set.active);
            set.close(ix)
        };
        if let Some(id) = closed {
            self.closed_tabs.push(id);
        }
        self.show_active_tab(window, cx);
    }

    /// Reopen the tab closed last whose thread still exists.
    pub fn reopen_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while let Some(id) = self.closed_tabs.pop() {
            if self.s().thread(id).is_some_and(Thread::can_open_chat) {
                self.tab_set_mut().open(id);
                self.show_active_tab(window, cx);
                return;
            }
        }
    }

    pub fn select_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.tab_set_mut().select(ix);
        self.show_active_tab(window, cx);
    }

    pub fn select_last_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        {
            let mut set = self.tab_set_mut();
            let last = set.tabs.len().saturating_sub(1);
            set.select(last);
        }
        self.show_active_tab(window, cx);
    }

    pub fn cycle_tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.tab_set_mut().cycle(delta);
        self.show_active_tab(window, cx);
    }

    /// Open `id` in a tab of its own (⌘-click, middle-click), or switch to
    /// the tab already showing it.
    fn open_in_new_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let s = self.s();
        let Some(thread) = s.thread(id).filter(|t| t.can_open_chat()) else {
            return;
        };
        // Another project's or workspace's thread gets its tab when
        // `select_thread` moves there.
        let elsewhere = s.store.workspace_of(thread).map(|w| &w.id) != self.workspace.as_ref();
        let here = !elsewhere && (thread.machine.is_some() || thread.project == self.project);
        drop(s);
        if here {
            self.tab_set_mut().open(id);
        }
        self.select_thread(id, window, cx);
        self.s().store.save();
    }

    /// Whether a tab of its project shows `id`.
    fn is_open_in_tab(&self, thread: &Thread) -> bool {
        let project = if thread.machine.is_some() { &self.project } else { &thread.project };
        let s = self.s();
        let workspace = s.store.workspace_of(thread).map(|w| w.id.clone());
        s.store
            .tabs
            .iter()
            .find(|s| &s.project == project && s.workspace == workspace)
            .is_some_and(|s| s.tabs.contains(&Some(thread.id)))
    }


    fn active_thread(&self) -> Option<Ref<'_, Thread>> {
        let id = self.active?;
        Ref::filter_map(self.s(), |s| s.thread(id)).ok()
    }

    /// The shared state, to read; never held across a change to it.
    fn s(&self) -> Ref<'_, Shared> {
        self.shared.borrow()
    }

    /// The shared state, to change.
    fn sm(&self) -> RefMut<'_, Shared> {
        self.shared.borrow_mut()
    }

    fn thread_mut(&mut self, id: u64) -> Option<RefMut<'_, Thread>> {
        RefMut::filter_map(self.sm(), |s| s.thread_mut(id)).ok()
    }

    fn agent_display_name(&self, id: &str) -> String {
        match &self.agents {
            Some(Ok(agents)) => agents
                .iter()
                .find(|a| a.id == id)
                .map(|a| a.name.clone())
                .unwrap_or_else(|| agent_name(id)),
            _ => agent_name(id),
        }
    }

    /// Every thread, for the search palette.
    pub fn threads(&self) -> Ref<'_, [Thread]> {
        Ref::map(self.s(), |s| s.store.threads.as_slice())
    }

    pub(crate) fn is_visible_thread(&self, thread: &Thread) -> bool {
        self.s().is_visible_thread(thread)
    }

    /// Projects opened, most recent first.
    pub fn recent_projects(&self) -> Ref<'_, [PathBuf]> {
        Ref::map(self.s(), |s| s.store.projects.as_slice())
    }

    /// The folder a window opens on when it is given none: the last one
    /// opened, if this window's workspace is this device's and has it (or
    /// has no folders yet); else that workspace's first folder still here.
    /// None for a workspace on another device: its folders are there.
    pub fn default_root(&self) -> Option<PathBuf> {
        let s = self.s();
        let ws = s.store.workspaces.iter().find(|w| Some(&w.id) == self.workspace.as_ref());
        let last = s.store.last_project.clone().filter(|p| p.is_dir() && !ws.is_some_and(|ws| ws.removed(p)));
        match ws {
            Some(ws) if ws.device.is_some() => None,
            Some(ws) if !ws.projects.is_empty() && !last.as_ref().is_some_and(|p| ws.projects.contains(p)) => {
                ws.projects.iter().find(|p| p.is_dir()).cloned().or(last)
            }
            _ => last,
        }
    }

    pub fn select_thread(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let (project, remote, machine, home, is_bot_space) = {
            let s = self.s();
            let Some(thread) = s.thread(id).filter(|t| t.can_open_chat()) else {
                return;
            };
            (
                thread.project.clone(),
                thread.machine.is_some(),
                thread.machine.clone(),
                s.store.workspace_of(thread).map(|w| w.id.clone()),
                thread.is_bot_space(),
            )
        };
        // Another window shows the thread's workspace: it opens it there.
        if let Some(home) = home.as_deref().filter(|home| Some(*home) != self.workspace.as_deref())
            && self.hand_off(home, move |panel, window, cx| panel.select_thread(id, window, cx), cx) {
                return;
            }
        if self.navigation_history.get(self.navigation_index) != Some(&id) {
            if !self.navigation_history.is_empty() {
                self.navigation_history.truncate(self.navigation_index + 1);
            }
            self.navigation_history.push(id);
            self.navigation_index = self.navigation_history.len() - 1;
        }
        // The sidebar shows the workspace the thread is in.
        let switched = home.is_some() && home != self.workspace;
        if switched {
            self.workspace = home;
            self.shown_project = ProjectSelection::All;
            self.machine = machine;
            self.remember_workspace();
        } else if home.is_none() && self.machine != machine {
            self.machine = machine;
        }
        self.active = Some(id);
        self.picked_bot = None;
        let preferred_tab = if is_bot_space {
            SidebarTab::Bots
        } else if project.is_some() {
            SidebarTab::Projects
        } else {
            SidebarTab::Chats
        };
        self.leave_terminal_tab(Some(preferred_tab));
        if self.sm().unread.remove(&id) {
            let _ = crate::desktop_core::client::action(crate::desktop_core::Action::Read(id));
        }
        if remote {
            self.request_remote_thread(id, true);
        }
        // A folder on another machine is not one to open here: clear any stale
        // local project when moving onto a remote thread so tabs aren't filed under it.
        if remote && self.project.is_some() {
            cx.emit(AgentPanelEvent::SwitchProject(None));
            self.project = None;
            self.tab_set_mut().open(id);
        } else if !remote && project != self.project {
            cx.emit(AgentPanelEvent::SwitchProject(project.clone()));
            self.project = project;
            // Another project's thread gets a tab there, beside its others.
            self.tab_set_mut().open(id);
        } else if switched {
            // So does another workspace's.
            self.tab_set_mut().open(id);
        } else {
            // Like following a link: the active tab shows it.
            self.tab_set_mut().navigate(id);
        }
        self.report();
        self.sync_machine(cx);
        self.pin_to_bottom(cx);
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// Do `f` in the window that shows workspace `id`, if another one does,
    /// bringing it to the front; `false` when none does.
    fn hand_off(
        &self,
        workspace: &str,
        f: impl FnOnce(&mut AgentPanel, &mut Window, &mut Context<AgentPanel>) + 'static,
        cx: &mut Context<Self>,
    ) -> bool {
        crate::hub_view::prune(&mut self.sm(), cx);
        let Some(view) = self.s().view_of(workspace, self.entity_id.as_u64()) else {
            return false;
        };
        cx.defer(move |cx| {
            let target = crate::hub_view::WindowRef::of(&view);
            let panel = target.panel.clone();
            target
                .window
                .update(cx, |_, window, cx| {
                    window.activate_window();
                    panel.update(cx, |panel, cx| f(panel, window, cx)).ok();
                })
                .ok();
        });
        true
    }

    /// New windows open on the workspace and device used last.
    fn remember_workspace(&mut self) {
        let mut s = self.sm();
        s.store.active_workspace = self.workspace.clone();
        s.store.machine = self.machine.clone();
        s.store.save();
    }

    pub fn can_navigate(&self, forward: bool) -> bool {
        if forward {
            self.navigation_index + 1 < self.navigation_history.len()
        } else {
            self.navigation_index > 0
        }
    }

    pub fn navigate(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_navigate(forward) { return; }
        if forward { self.navigation_index += 1; } else { self.navigation_index -= 1; }
        let id = self.navigation_history[self.navigation_index];
        self.select_thread(id, window, cx);
    }

    /// Go to the end of the transcript and follow it again. The list keeps
    /// to the end itself while rows below lay out (markdown grows a row
    /// after its first frame).
    fn pin_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.follow = true;
        self.chat_list.set_follow_mode(FollowMode::Tail);
        cx.notify();
    }

    /// Keep to the end of the transcript if the reader is following it.
    fn follow_to_bottom(&mut self) {
        if self.follow {
            self.chat_list.scroll_to_end();
        }
        if self.group_follow {
            self.group_list.scroll_to_end();
        }
    }

    /// Measure every transcript row again (the theme or text size changed).
    pub fn remeasure_chat(&self) {
        self.chat_list.remeasure();
        self.group_list.remeasure();
    }

    pub(super) fn notify_composer(&self, cx: &mut Context<Self>) {
        self.composer_view.update(cx, |_, cx| cx.notify());
    }

    pub(crate) fn render_active_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let active_id = self
            .active_thread()
            .filter(|t| {
                t.group.is_some()
                    || !t.items.is_empty()
                    || self.s().pending_prompts.contains_key(&t.id)
            })
            .map(|t| t.id);
        let (is_bot_composer, placeholder_name) = active_id
            .and_then(|id| {
                let s = self.s();
                let t = s.thread(id)?;
                let is_bot = t.is_bot_chat() || t.is_group_chat();
                let name = is_bot
                    .then(|| {
                        t.bot
                            .as_deref()
                            .and_then(|bid| s.store.bot(bid).map(|b| b.name.clone()))
                            .or_else(|| {
                                let title = display_title(&t.title);
                                (!title.is_empty()).then_some(title)
                            })
                    })
                    .flatten();
                Some((is_bot, name))
            })
            .unwrap_or((false, None));
        self.sync_composer_for_mode(placeholder_name, is_bot_composer, window, cx);
        let composer_text = self.composer.read(cx).value();
        self.composer_has_text = !composer_text.trim().is_empty();
        self.composer_is_artifacts = self.is_artifacts_command(&composer_text);
        if is_bot_composer {
            self.update_bot_composer_expanded(&composer_text, cx);
        }
        let s = self.s();
        let thread = active_id.and_then(|id| s.thread(id));
        self.render_composer(thread, window, cx)
    }

    fn delete_thread(&mut self, id: u64, cx: &mut Context<Self>) {
        self.remove_thread(id, true, cx);
    }

    /// Delete after asking: unlike archiving, it cannot be undone.
    fn confirm_delete(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((title, own_folder)) = self
            .s()
            .thread(id)
            .map(|t| (t.title.clone(), t.project.is_none() && t.machine.is_none() && !t.is_bot_space()))
        else {
            return;
        };
        let message = tf("Delete “{title}”?", &[("title", title)]);
        // One with no project takes its own folder with it.
        let detail = if own_folder {
            t("The conversation is removed for good, with its folder and the files made in it. To hide it but keep them, archive it instead.")
        } else {
            t("The conversation is removed for good. To hide it but keep it, archive it instead.")
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &message,
            Some(detail),
            &[PromptButton::ok(t("Delete")), PromptButton::cancel(t("Cancel"))],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |this, cx| this.delete_thread(id, cx)).ok();
            }
        })
        .detach();
    }

    /// Drop a thread; `propagate` also deletes it on the device it runs on.
    fn remove_thread(&mut self, id: u64, propagate: bool, cx: &mut Context<Self>) {
        self.hub.update(cx, |hub, cx| hub.remove_thread(id, propagate, cx));
    }



    /// Take the images in a paste; `true` when there were any, so the
    /// textarea leaves the rest of the paste alone.
    fn paste(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        let mut pasted = false;
        for entry in item.entries() {
            match entry {
                ClipboardEntry::Image(image) => {
                    if let Some(path) = save_pasted_image(image) {
                        self.attachments.push(path);
                        pasted = true;
                    }
                }
                // Image files copied in Finder are attached where they are.
                ClipboardEntry::ExternalPaths(paths) => {
                    for path in paths.paths().iter().filter(|p| is_image_path(p)) {
                        if !self.attachments.contains(path) {
                            self.attachments.push(path.clone());
                        }
                        pasted = true;
                    }
                }
                ClipboardEntry::String(_) => {}
            }
        }
        if pasted {
            cx.notify();
        }
        pasted
    }

    fn project_target(&self, thread: Option<&Thread>) -> Option<(Option<String>, PathBuf)> {
        let (machine, project) = match thread {
            Some(thread) => (thread.machine.clone(), thread.project.clone()),
            None => match &self.machine {
                Some(machine) => (Some(machine.clone()), self.s().store.remote_dirs.get(machine).cloned()),
                None => (None, self.project.clone()),
            },
        };
        project.map(|project| (machine, project))
    }

    fn poll_project_git(&mut self, target: Option<(Option<String>, PathBuf)>, cx: &mut Context<Self>) {
        if self.git_project == target {
            return;
        }
        self.git_project = target.clone();
        self.project_git = None;
        self.ssh_branch = None;
        self.start_branch = None;
        self.reuse_worktree = None;
        self.git_poll = target.map(|(machine, path)| cx.spawn(async move |this, cx| {
            loop {
                if let Some(machine) = machine.as_deref().filter(|machine| crate::ssh::is_ssh(machine) && !crate::ssh::keeps_own(machine)) {
                    let branch = crate::ssh::current_branch(machine, &path).await;
                    if this.update(cx, |this, cx| {
                        if let Ok(branch) = branch
                            && branch != this.ssh_branch
                        {
                            this.ssh_branch = branch;
                            cx.notify();
                        }
                    }).is_err() {
                        break;
                    }
                    cx.background_executor().timer(std::time::Duration::from_secs(5)).await;
                    continue;
                }
                let git = match machine.as_deref() {
                    Some(machine) => agl_bridge::backend_for(Some(machine), crate::sync::SERVICE)
                        .call("git.project", serde_json::json!({ "path": path }))
                        .await
                        .ok()
                        .and_then(|reply| serde_json::from_value::<Option<ProjectGit>>(reply).ok()),
                    None => {
                        let path = path.clone();
                        Some(cx.background_executor().spawn(async move { ProjectGit::read(&path) }).await)
                    }
                };
                if this.update(cx, |this, cx| {
                    if let Some(git) = git
                        && git != this.project_git
                    {
                        this.project_git = git;
                        cx.notify();
                    }
                }).is_err() {
                    break;
                }
                cx.background_executor().timer(std::time::Duration::from_secs(5)).await;
            }
        }));
    }

    /// Pick files to attach: images show as pictures, other files by name.
    fn attach_images(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t("Attach").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            this.update(cx, |this, cx| this.attach_files(paths, cx)).ok();
        })
        .detach();
    }

    fn set_composer_menu_open(&mut self, id: &'static str, open: bool, cx: &mut Context<Self>) {
        let changed = if open {
            self.open_composer_menus.insert(id)
        } else {
            self.open_composer_menus.remove(id)
        };
        if changed {
            cx.notify();
        }
    }

    /// Whether a floating popover or dropdown in the conversation pane is open
    /// and could overlap a native WebView in the side panel.
    pub(crate) fn has_webview_overlay(&self, cx: &App) -> bool {
        let thread = self.active_thread();
        let group = thread.as_deref().filter(|t| t.is_group_chat());
        let picked_bot = thread.is_none().then(|| self.active_picked_bot()).flatten();
        let is_bot_composer = thread.as_deref().is_some_and(|t| t.is_bot_chat() || t.is_group_chat());
        let show_agent_controls = !is_bot_composer && picked_bot.is_none();
        let group_busy = group.is_some_and(|t| !self.hub.read(cx).group_busy(t.id).is_empty());
        let running = group_busy || thread.as_deref().is_some_and(|t| self.s().running.contains(&t.id));
        let choosing = thread.is_none();
        let (agent, _, _) = self.composer_selection(thread.as_deref());
        let model_picker_open = self.picker_open
            && show_agent_controls
            && !running
            && matches!(&self.agents, Some(Ok(_)))
            && agent.is_some();
        let project_picker_open = self.project_picker_open && choosing;
        let menu_open = self.open_composer_menus.iter().any(|&id| match id {
            "agents-error" => show_agent_controls && matches!(&self.agents, Some(Err(_))),
            "access-picker" => show_agent_controls,
            "workspace-picker" | "branch-picker" => choosing && picked_bot.is_none() && self.project_target(None).is_some(),
            _ => true,
        });
        model_picker_open || project_picker_open || menu_open
    }

    fn attach_files(&mut self, paths: impl IntoIterator<Item = PathBuf>, cx: &mut Context<Self>) {
        for path in paths {
            self.remote_attachments.remove(&path);
            if !self.attachments.contains(&path) {
                self.attachments.push(path);
            }
        }
        cx.notify();
    }

    fn attach_dragged_file(&mut self, machine: Option<String>, path: PathBuf, cx: &mut Context<Self>) {
        match machine {
            Some(device) => {
                self.remote_attachments.insert(path.clone(), device);
                if !self.attachments.contains(&path) {
                    self.attachments.push(path);
                }
                cx.notify();
            }
            None => self.attach_files([path], cx),
        }
    }

    fn remove_attachment(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.attachments.len() {
            let path = self.attachments.remove(ix);
            let was_remote = self.remote_attachments.remove(&path).is_some();
            if !was_remote {
                crate::hub::delete_pasted_images(&[path]);
            }
            cx.notify();
        }
    }


    fn is_artifacts_command(&self, text: &str) -> bool {
        cfg!(feature = "artifacts") && self.attachments.is_empty() && text.trim() == "/artifacts"
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().trim().to_string();
        #[cfg(feature = "artifacts")]
        if self.is_artifacts_command(&text) {
            self.composer.update(cx, |composer, cx| composer.set_value("", window, cx));
            cx.emit(AgentPanelEvent::OpenArtifacts);
            cx.notify();
            return;
        }
        if text.is_empty() && self.attachments.is_empty() {
            return;
        }

        if self.active.is_none()
            && let Some(bot) = self.active_picked_bot()
        {
            let bot_id = bot.id.clone();
            self.picked_bot = None;
            let Some(chat_id) = self.hub.update(cx, |hub, cx| hub.bot_chat(&bot_id, cx)) else {
                return;
            };
            self.select_thread(chat_id, window, cx);
        }

        let private = self.active_thread().filter(|t| t.is_bot_chat()).map(|thread| {
            let agent = self.composer_selection(Some(&thread)).0;
            (needs_private_agent_choice(&thread, agent.as_deref()), thread.agent.is_empty(), agent)
        });
        if let Some((needs_choice, unconfigured, selected)) = private {
            let Some(agent) = selected.filter(|_| !needs_choice) else { return };
            if unconfigured {
                // Persist the first choice before dispatching the topic.
                self.choose_model(agent, None, Some(None), cx);
            }
        }

        let id = match self.active {
            Some(id) => id,
            None => {
                let Some(agent) = self.agent.clone() else {
                    return;
                };
                let mut thread = match self.machine.clone() {
                    Some(machine) => {
                        let mut thread = Thread::new(
                            self.s().store.remote_dirs.get(&machine).cloned(),
                            agent,
                            self.access.clone(),
                        );
                        thread.machine_name = Some(self.machine_name(&machine, None));
                        thread.machine = Some(machine);
                        thread
                    }
                    None => Thread::new(self.project.clone(), agent, self.access.clone()),
                };
                thread.workspace = self.workspace.clone();
                thread.model = self.model.clone();
                thread.effort = self.effort.clone();
                thread.title = if text.is_empty() {
                    "Image".to_string()
                } else {
                    text.lines().next().unwrap_or("").chars().take(60).collect()
                };
                if self.git_project == self.project_target(None)
                    && let Some(git) = &self.project_git
                {
                    if let Some(worktree) = self.reuse_worktree.clone() {
                        // On its branch, as the threads already there are.
                        thread.worktree = Some(worktree);
                    } else {
                        if self.use_worktree {
                            thread.worktree = Some(Worktree::from_project(git, thread.id, &thread.title));
                        }
                        thread.start_branch = self.start_branch.take();
                    }
                }
                let id = thread.id;
                self.sm().store.threads.insert(0, thread);
                self.active = Some(id);
                self.picked_bot = None;
                self.tab_set_mut().navigate(id);
                id
            }
        };

        let attachment_machines: HashMap<PathBuf, String> = self
            .attachments
            .iter()
            .filter_map(|p| self.remote_attachments.get(p).map(|m| (p.clone(), m.clone())))
            .collect();
        let compact_first = !text.trim().eq_ignore_ascii_case("/compact")
            && !self.keep_full_history.contains(&id)
            && self.s().thread(id).is_some_and(|t| {
                self.resume_compaction_tokens(t, self.s().is_busy(id)).is_some()
            });
        let message = UserMessage {
            text,
            images: self.attachments.clone(),
            attachment_machines,
            compact_first,
            ..Default::default()
        };
        let group = self.s().thread(id).is_some_and(|t| t.group.is_some());
        let sent = if group {
            self.send_to_group(id, message, cx)
        } else {
            self.hub.update(cx, |hub, cx| hub.enqueue(id, message, cx))
        };
        if !sent { return; }
        self.keep_full_history.remove(&id);
        if let Some(mut thread) = self.thread_mut(id) {
            thread.resume_from_message();
        }
        self.attachments.clear();
        self.remote_attachments.clear();
        self.composer
            .update(cx, |composer, cx| composer.set_value("", window, cx));
        self.follow = true;
        self.chat_list.set_follow_mode(FollowMode::Tail);
        self.notify_composer(cx);
        cx.notify();
    }

    pub fn submit_from_surface(&mut self, thread_id: u64, prompt: String, cx: &mut Context<Self>) {
        self.resume_thread_after_card(thread_id, prompt, cx);
    }

    pub(super) fn resume_thread_after_card(&mut self, thread_id: u64, reply: String, cx: &mut Context<Self>) {
        let message = UserMessage::from(reply);
        let group = self.s().thread(thread_id).is_some_and(|t| t.group.is_some());
        if group {
            self.send_to_group(thread_id, message, cx);
        } else {
            self.hub.update(cx, |hub, cx| hub.enqueue(thread_id, message, cx));
        }
        self.follow = true;
        self.chat_list.set_follow_mode(FollowMode::Tail);
        cx.notify();
    }

    fn can_steer(&self, id: u64) -> bool {
        self.s().can_steer(id)
    }

    fn is_busy(&self, id: u64) -> bool {
        self.s().is_busy(id)
    }

    fn dispatch_prompt(&mut self, id: u64, steer: bool, cx: &mut Context<Self>) {
        self.hub.update(cx, |hub, cx| hub.dispatch_prompt(id, steer, cx));
    }



    fn remove_pending_prompt(&mut self, id: u64, turn_id: &str, cx: &mut Context<Self>) {
        self.hub.update(cx, |hub, cx| hub.remove_pending_prompt(id, turn_id, cx));
    }

    fn retry_pending_prompt(&mut self, id: u64, turn_id: &str, cx: &mut Context<Self>) {
        self.hub.update(cx, |hub, cx| hub.retry_pending_prompt(id, turn_id, cx));
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.active else { return };
        if self.s().thread(id).is_some_and(|t| t.group.is_some()) {
            self.hub.update(cx, |hub, cx| hub.stop_group(id, cx));
            return;
        }
        self.hub.update(cx, |hub, cx| hub.stop(id, cx));
    }

    fn answer(&mut self, thread_id: u64, request_id: String, decision: &str, cx: &mut Context<Self>) {
        self.hub.update(cx, |hub, cx| hub.answer(thread_id, request_id, decision, cx));
    }

}
