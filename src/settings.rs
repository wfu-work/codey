//! The full-page settings view with a left navigation rail and back-to-app control.

use crate::style::AppButtonStyle as _;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    Disableable as _,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    menu::DropdownMenu as _,
    switch::Switch,
    window_paddings,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::json;

use crate::desktop_devices::{self, call as device_call};

use crate::{
    agent_icons::agent_icon,
    keymap,
    agent_panel::AgentPanel,
    peer, remote, style,
    themes::{self, Palette, THEMES},
};
use crate::style::size::{TEXT, ICON};
use crate::i18n::{t, tf};

#[path = "settings_tasks.rs"]
mod tasks_pane;
#[path = "settings_ssh.rs"]
mod ssh_pane;
#[path = "settings_script.rs"]
mod script_pane;
#[path = "settings_workspaces.rs"]
mod workspaces_pane;
#[path = "settings_im_channels.rs"]
mod im_channels_pane;
#[path = "settings_automation.rs"]
mod automation_pane;

const NAV_WIDTH: f32 = 240.;
const CONTENT_MAX_WIDTH: Pixels = px(840.);
const CONTENT_PADDING: Pixels = px(36.);
const CARD_PADDING: Rems = rems(1.);
const REPO: &str = "https://github.com/wfu-work/codey";
/// About-section links.
const ABOUT_LINKS: &[(&str, &str)] = &[
    ("Source code", REPO),
    ("Feedback", "https://github.com/wfu-work/codey/issues"),
];
const THEME_CARD_MIN_WIDTH: Pixels = px(188.);
const CARD_BORDER: Pixels = px(2.);

mod about;
mod agents;
mod devices;
mod general;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    General,
    Appearance,
    Agents,
    Tasks,
    Automation,
    ImChannels,
    Devices,
    Workspaces,
    Shortcuts,
    About,
}

/// The tabs of Settings → Devices.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DeviceTab {
    /// This machine's account and sharing settings, authorization code, and
    /// other devices connected by account or authorization code.
    Account,
    /// Servers reached over SSH.
    Ssh,
    /// Servers installed and connected via script or agent skill.
    Script,
}

impl DeviceTab {
    const ALL: [DeviceTab; 3] = [DeviceTab::Account, DeviceTab::Ssh, DeviceTab::Script];

    fn label(self) -> &'static str {
        match self {
            DeviceTab::Account => "Account connection",
            DeviceTab::Ssh => "SSH connection",
            DeviceTab::Script => "Script connection",
        }
    }
}

/// Which section's device picker: each keeps the device it shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DeviceFilter {
    Agents,
    Tasks,
    Workspaces,
    Automation,
    ImChannels,
}

impl Section {
    /// The sidebar's groups: the app itself, then what spans devices.
    const GROUPS: [(Option<&'static str>, &'static [Section]); 2] = [
        (None, &[Section::General, Section::Appearance, Section::Shortcuts, Section::About]),
        (
            Some("Multi-device sync"),
            &[
                Section::Devices,
                Section::Workspaces,
                Section::Agents,
                Section::Tasks,
                Section::Automation,
                Section::ImChannels,
            ],
        ),
    ];

    fn label(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Appearance => "Appearance",
            Section::Agents => "Agents",
            Section::Tasks => "Scheduled tasks",
            Section::Automation => "Automation",
            Section::ImChannels => "IM Channels",
            Section::Devices => "Devices",
            Section::Workspaces => "Workspaces",
            Section::Shortcuts => "Shortcuts",
            Section::About => "About",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Section::General => IconName::Settings,
            Section::Appearance => IconName::Palette,
            Section::Agents => IconName::Bot,
            Section::Tasks => IconName::CalendarClock,
            Section::Automation => IconName::Globe,
            Section::ImChannels => IconName::Send,
            Section::Devices => IconName::Monitor,
            Section::Workspaces => IconName::Layers,
            Section::Shortcuts => IconName::Keyboard,
            Section::About => IconName::Info,
        }
    }
}

/// The agent settings being edited.
struct AgentEditor {
    device: Option<String>,
    id: String,
    source: Option<String>,
    new_protocol: Option<agl::agents::Protocol>,
    name: Entity<InputState>,
    original_name: String,
    path: Entity<InputState>,
    args: Entity<TextareaState>,
    /// `NAME=value` per line, set on the agent's processes.
    env: Entity<TextareaState>,
    /// The executable when the editor opened, to tell whether it changed.
    original_command: String,
    /// Whether that executable was chosen here, not found on the PATH.
    custom_command: bool,
    original_env: Vec<(String, String)>,
    original_args: Vec<String>,
    editable: bool,
    builtin: bool,
    loading: bool,
    icon: IconChoice,
    error: Option<String>,
    saving: bool,
    confirm_delete: bool,
}

impl AgentEditor {
    fn is_draft(&self) -> bool {
        self.source.is_some() || self.new_protocol.is_some()
    }
}

enum IconChoice {
    Keep,
    Picked(PathBuf),
    /// Back to the agent's own logo.
    Reset,
}

#[derive(Clone)]
enum AgentTest {
    Running,
    Passed(std::time::Duration),
    Failed(String),
}

/// Whether devices can join through a Codey Server account. Without it
/// devices connect with an authorization code only; a machine already
/// signed in still shows the account and can sign out.
const ACCOUNTS: bool = true;

/// Shortcuts that belong to one control and cannot be changed.
const FIXED_SHORTCUTS: &[(&str, &str)] = &[
    ("↩", "Send message"),
    ("⇧↩", "New line in message"),
    ("⌘1 … ⌘9", "Pick a model"),
];

fn logo() -> Arc<Image> {
    static LOGO: OnceLock<Arc<Image>> = OnceLock::new();
    LOGO.get_or_init(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("../assets/codey.png").to_vec(),
        ))
    })
    .clone()
}

/// What a command run from the Agents page does to an agent's CLI.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AgentOperationKind {
    Install,
    Update,
    Uninstall,
}

/// An install, update or uninstall command from agl, running in a terminal
/// under the agent's row.
struct AgentOperation {
    device: Option<String>,
    agent: String,
    kind: AgentOperationKind,
    command: String,
    terminal: Result<Entity<crate::terminal::TerminalView>, String>,
    tab: Option<WeakEntity<crate::surfaces::TerminalSurface>>,
    finished: bool,
    /// The command ended with an error (or its status is unknown).
    failed: bool,
    _exit: Option<Subscription>,
    _open_url: Option<Subscription>,
}

/// Looking up the agents' newest published versions.
enum AgentUpdates {
    Unchecked,
    Checking,
    Checked(HashMap<String, crate::agl_bridge::AgentUpdate>),
}

pub enum SettingsEvent {
    Close,
}

impl EventEmitter<SettingsEvent> for Settings {}

pub struct Settings {
    section: Section,
    section_epoch: u64,
    agent_panel: WeakEntity<AgentPanel>,
    port_input: Option<Entity<InputState>>,
    port_saved: bool,
    port_error: Option<String>,
    autostart: Option<Result<bool, String>>,
    autostart_error: Option<String>,
    /// Every device, while Devices is shown.
    devices: Option<Result<Vec<remote::Device>, String>>,
    loading_devices: bool,
    device_state: Option<desktop_devices::State>,
    /// A sign-in, sign-out or other device action is under way.
    busy: bool,
    /// The last device action's failure.
    device_error: Option<String>,
    name_input: Option<Entity<InputState>>,
    /// The self-hosted `codey-server` base URL input in Settings → Devices.
    site_url_input: Option<Entity<InputState>>,
    site_url_saved: bool,
    site_url_error: Option<String>,
    /// The authorization code pasted to connect a device.
    auth_input: Option<Entity<InputState>>,
    /// The SSH server being added or changed, with its inputs.
    ssh_form: Option<ssh_pane::SshForm>,
    /// Why a server could not be removed.
    ssh_error: Option<String>,
    script_platform: crate::script_connect::Platform,
    script_copy: Option<script_pane::CopyState>,
    /// Enter in each input does what its button does.
    _input_subscriptions: Vec<Subscription>,
    /// The device being renamed.
    renaming: Option<String>,
    /// An action waiting for a second click.
    confirm: Option<Confirm>,
    /// Connecting or verifying a device.
    link: Option<Link>,
    /// The authorization code was just copied.
    copied: bool,
    /// Latest published server release version, for offering remote server updates.
    latest_server_version: Option<String>,
    /// In-progress or recent remote self-update state per device id.
    remote_updates: HashMap<String, RemoteUpdateState>,
    /// The agent whose settings are open, with its inputs.
    agent_editor: Option<AgentEditor>,
    /// Connection tests, by agent: running, or how the last one went.
    agent_tests: HashMap<String, AgentTest>,
    /// The install, update or uninstall under way or just finished.
    agent_operation: Option<AgentOperation>,
    agent_device: Option<String>,
    /// The device whose scheduled tasks show; None is this one.
    task_device: Option<String>,
    /// The device whose workspaces show; None is this one.
    workspace_device: Option<String>,
    /// The device whose IM Channels show; None is this one.
    im_channel_device: Option<String>,
    imc: im_channels_pane::ImChannelsState,
    /// The device whose Automation settings show; None is this one.
    automation_device: Option<String>,
    automation: automation_pane::AutomationState,
    /// The tab Settings → Devices shows.
    device_tab: DeviceTab,
    /// The workspace being made or changed.
    workspace_editor: Option<workspaces_pane::WorkspaceEditor>,
    /// The workspace waiting for its deletion to be confirmed.
    workspace_delete: Option<String>,
    /// Why a workspace could not be deleted.
    workspace_error: Option<String>,
    /// Newer versions found for this machine's agents.
    agent_updates: AgentUpdates,
    /// Incremented on manual "Detect again" to trigger a bounded 360° icon spin.
    agent_detect_epoch: u64,
    /// The agent whose uninstall waits for a second click.
    agent_uninstall: Option<String>,
    /// The scheduled task being made or changed, with its inputs.
    task_editor: Option<tasks_pane::TaskEditor>,
    /// The task waiting for its deletion to be confirmed.
    task_delete: Option<String>,
    /// Why a task could not be started on.
    task_error: Option<String>,
    /// Measuring every way to every device.
    measuring: bool,
    _devices_poll: Option<Task<()>>,
    _link_poll: Option<Task<()>>,
    /// Re-render About when an update turns up.
    _update_watch: Option<Subscription>,
    /// Re-render About when a deferred background-service upgrade changes state.
    _service_upgrade_watch: Option<Subscription>,
    /// Redraws About as a Windows or Linux update progresses.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    _update_activity_watch: Option<Subscription>,
    /// The shortcut waiting for its new keystroke.
    recording: Option<&'static str>,
    _recorder: Option<Subscription>,
}

#[derive(Clone, PartialEq, Eq)]
enum RemoteUpdateState {
    Updating,
    Restarting(String),
    Scheduled(String),
    Failed(String),
}

#[derive(Clone, PartialEq, Eq)]
enum Confirm {
    SignOut,
    /// Unpair the device with this public key.
    Unpair(String),
    /// Remove a device from the account.
    Revoke(String),
    /// Delete the SSH server with this id.
    RemoveSsh(String),
}

enum Link {
    /// On the device that connects: paste the other's authorization code,
    /// then wait until someone there accepts the request.
    Connect {
        contacting: bool,
        offer: Option<peer::Offer>,
        connected: bool,
        error: Option<String>,
    },
}

impl Settings {
    pub fn new(agent_panel: &Entity<AgentPanel>, cx: &mut Context<Self>) -> Self {
        cx.observe(agent_panel, |_, _, cx| cx.notify()).detach();
        Self {
            section: Section::Appearance,
            section_epoch: 0,
            agent_panel: agent_panel.downgrade(),
            port_input: None,
            port_saved: false,
            port_error: None,
            autostart: None,
            autostart_error: None,
            devices: None,
            loading_devices: false,
            device_state: None,
            busy: false,
            device_error: None,
            name_input: None,
            site_url_input: None,
            site_url_saved: false,
            site_url_error: None,
            auth_input: None,
            ssh_form: None,
            ssh_error: None,
            script_platform: crate::script_connect::Platform::Unix,
            script_copy: None,
            latest_server_version: None,
            remote_updates: HashMap::new(),
            _input_subscriptions: Vec::new(),
            agent_editor: None,
            agent_tests: HashMap::new(),
            agent_operation: None,
            agent_device: None,
            task_device: None,
            workspace_device: None,
            im_channel_device: None,
            imc: im_channels_pane::ImChannelsState::default(),
            automation_device: None,
            automation: automation_pane::AutomationState::default(),
            device_tab: DeviceTab::Account,
            workspace_editor: None,
            workspace_delete: None,
            workspace_error: None,
            agent_updates: AgentUpdates::Unchecked,
            agent_detect_epoch: 0,
            agent_uninstall: None,
            task_editor: None,
            task_delete: None,
            task_error: None,
            renaming: None,
            confirm: None,
            link: None,
            copied: false,
            measuring: false,
            _devices_poll: None,
            _link_poll: None,
            _update_watch: None,
            _service_upgrade_watch: None,
            _update_activity_watch: None,
            recording: None,
            _recorder: None,
        }
    }

    pub(crate) fn show_appearance(&mut self, cx: &mut Context<Self>) {
        if self.section != Section::Appearance {
            self.section = Section::Appearance;
            self.section_epoch = self.section_epoch.wrapping_add(1);
        }
        cx.notify();
    }

    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        self.stop_recording(cx);
        cx.emit(SettingsEvent::Close);
    }

    /// An empty stretch of top bar that drags (or double-click zooms) the window.
    fn drag_strip(id: &'static str) -> impl IntoElement {
        div()
            .id(id)
            .flex_1()
            .h_full()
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

    fn render_nav(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let reserve_window_buttons = !cfg!(target_os = "macos") || !window.is_fullscreen();
        let back_hover = window.use_keyed_state("settings-back-hover", cx, |_, _| false);
        let back_hovered = *back_hover.read(cx);
        let back_nudge = gpui_kit::base::transition(
            "settings-back-arrow-nudge",
            if back_hovered { px(-2.5) } else { px(0.) },
            crate::motion::tokens::tactile(),
            window,
            cx,
        );
        let back_hover_cb = back_hover.clone();

        let flat_sections: Vec<Section> = Section::GROUPS
            .iter()
            .flat_map(|(_, sections)| sections.iter().copied())
            .collect();
        let selected_ix = flat_sections.iter().position(|&s| s == self.section);
        let nav_track = crate::motion::SlidingTrack::new(
            "settings-nav-track",
            crate::motion::SlidingAxis::Vertical,
            selected_ix,
            window,
            cx,
        );
        let nav_ready = nav_track.is_ready();

        let mut item_ix = 0usize;
        let mut group_children: Vec<AnyElement> = Vec::new();
        for (ix, (title, sections)) in Section::GROUPS.into_iter().enumerate() {
            if let Some(title) = title {
                group_children.push(
                    div()
                        .px_2()
                        .when(ix > 0, |this| this.pt_5())
                        .pb_2()
                        .text_size(TEXT)
                        .text_color(theme.muted_foreground)
                        .child(t(title))
                        .into_any_element(),
                );
            }
            for &section in sections {
                let current_ix = item_ix;
                item_ix += 1;
                group_children.push(
                    nav_track
                        .observe_item(current_ix, self.render_nav_item(section, nav_ready, cx))
                        .into_any_element(),
                );
            }
        }

        let nav_items = nav_track.observe_container(
            div()
                .relative()
                .flex()
                .flex_col()
                .gap_1()
                .children(nav_track.pill(theme.list_active, None, px(8.)))
                .children(group_children),
        );

        div()
            .w(px(NAV_WIDTH))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(theme.sidebar)
            .when(reserve_window_buttons, |this| {
                this.child(
                    div()
                        .h(style::layout::HEADER)
                        .flex_none()
                        .flex()
                        .child(Self::drag_strip("settings-nav-drag")),
                )
            })
            .child(
                div()
                    .px_3()
                    .pt(if reserve_window_buttons { px(8.) } else { px(16.) })
                    .pb_2()
                    .child(
                        div()
                            .id("settings-back-to-app")
                            .h(px(36.))
                            .px_2()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .rounded_lg()
                            .text_size(TEXT)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .cursor_pointer()
                            .hover(|this| this.bg(theme.list_hover))
                            .on_hover(move |hovered, _, cx| {
                                back_hover_cb.update(cx, |v, cx| {
                                    if *v != *hovered {
                                        *v = *hovered;
                                        cx.notify();
                                    }
                                });
                            })
                            .child(
                                div()
                                    .relative()
                                    .left(back_nudge)
                                    .flex()
                                    .items_center()
                                    .child(
                                        Icon::new(IconName::ArrowLeft)
                                            .size(ICON)
                                            .text_color(if back_hovered {
                                                theme.foreground
                                            } else {
                                                theme.muted_foreground
                                            }),
                                    ),
                            )
                            .child(t("Back to app"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("settings-nav-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_3()
                    .pt_2()
                    .pb_6()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .px_2()
                            .pb_2()
                            .text_size(TEXT)
                            .text_color(theme.muted_foreground)
                            .child(t("Settings")),
                    )
                    .child(nav_items),
            )
    }

    fn render_nav_item(&self, section: Section, pill_ready: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = cx.theme().clone();
        let selected = self.section == section;
        div()
            .id(section.label())
            .h(px(36.))
            .px_2()
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded_lg()
            .text_size(TEXT)
            .cursor_pointer()
            .when(selected && !pill_ready, |this| this.bg(theme.list_active))
            .when(!selected, |this| this.hover(|this| this.bg(theme.list_hover)))
            .child(
                Icon::new(section.icon())
                    .size(ICON)
                    .text_color(if selected { theme.primary } else { theme.muted_foreground }),
            )
            .child(t(section.label()))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_section(section, cx);
            }))
    }

    pub(crate) fn show_agents_for(&mut self, machine: Option<String>, cx: &mut Context<Self>) {
        if self.agent_device != machine {
            self.agent_device = machine;
            self.reset_agent_state();
        }
        self.select_section(Section::Agents, cx);
    }

    pub(crate) fn show_workspaces(&mut self, cx: &mut Context<Self>) {
        self.select_section(Section::Workspaces, cx);
    }

    pub(crate) fn show_automation_for(&mut self, machine: Option<String>, cx: &mut Context<Self>) {
        if self.automation_device != machine {
            self.automation_device = machine;
            self.automation.reset_for_device();
        }
        self.select_section(Section::Automation, cx);
    }

    fn reset_agent_state(&mut self) {
        self.agent_editor = None;
        self.agent_tests.clear();
        self.agent_operation = None;
        self.agent_updates = AgentUpdates::Unchecked;
        self.agent_uninstall = None;
    }

    fn select_section(&mut self, section: Section, cx: &mut Context<Self>) {
        if self.section != section {
            self.section = section;
            self.section_epoch = self.section_epoch.wrapping_add(1);
        }
        self.stop_recording(cx);
        if matches!(section, Section::Devices | Section::General | Section::Automation | Section::ImChannels) {
            self.watch_devices(cx);
        }
        if section == Section::Automation {
            self.load_automation(cx);
        }
        if section == Section::ImChannels {
            self.load_imc_overview(cx);
        }
        cx.notify();
    }

    pub(crate) fn reset_device_filters(&mut self, machine: Option<String>, cx: &mut Context<Self>) {
        if self.agent_editor.is_none()
            && self.agent_operation.as_ref().is_none_or(|op| op.finished)
            && self.agent_device != machine
        {
            self.agent_device = machine.clone();
            self.reset_agent_state();
        }
        if self.workspace_editor.is_none() {
            self.workspace_device = machine.clone();
        }
        if self.task_editor.is_none() {
            self.task_device = machine.clone();
        }
        if self.im_channel_device != machine {
            self.im_channel_device = machine.clone();
            self.imc.reset_for_device();
        }
        if self.automation_device != machine {
            self.automation_device = machine;
            self.automation.reset_for_device();
        }
        cx.notify();
    }

    fn device_heading(&self, title: &'static str, filter: DeviceFilter, cx: &Context<Self>) -> Div {
        let selected = match filter {
            DeviceFilter::Agents => self.agent_device.clone(),
            DeviceFilter::Tasks => self.task_device.clone(),
            DeviceFilter::Workspaces => self.workspace_device.clone(),
            DeviceFilter::Automation => self.automation_device.clone(),
            DeviceFilter::ImChannels => self.im_channel_device.clone(),
        };
        // This device goes by its name, tagged as this one in the menu.
        let mut choices = vec![(None, remote::this_name())];
        if let Some(panel) = self.agent_panel.upgrade() {
            let panel = panel.read(cx);
            let mut devices = panel.settings_devices();
            // A device with something of its own here is listed even offline.
            let mut add = |id: String, name: String| {
                if !devices.iter().any(|(device, _)| device == &id) {
                    devices.push((id, name));
                }
            };
            match filter {
                DeviceFilter::Tasks => {
                    for task in panel.tasks() {
                        if let Some(id) = task.context.machine {
                            let name = panel.machine_name(&id, task.context.machine_name.as_deref());
                            add(id, name);
                        }
                    }
                }
                DeviceFilter::Workspaces => {
                    for w in panel.workspaces() {
                        if let Some(id) = w.device {
                            let name = panel.machine_name(&id, w.device_name.as_deref());
                            add(id, name);
                        }
                    }
                }
                DeviceFilter::Agents | DeviceFilter::Automation | DeviceFilter::ImChannels => {}
            }
            if let Some(id) = &selected
                && !devices.iter().any(|(device, _)| device == id)
            {
                devices.push((id.clone(), panel.machine_name(id, None)));
            }
            choices.extend(devices.into_iter().map(|(id, name)| (Some(id), name)));
        }
        let label = choices.iter().find(|(choice, _)| choice == &selected)
            .map(|(_, label)| label.clone()).unwrap_or_else(|| t("Device").into());
        let settings = cx.entity().downgrade();
        // The picker goes under the title: on the right it would sit
        // against the window's close button.
        div().flex().flex_col().items_start().gap_3().mb_3()
            .child(div().text_size(TEXT).font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().muted_foreground).child(t(title)))
            .child(Button::new(match filter {
                    DeviceFilter::Agents => "agent-device-filter",
                    DeviceFilter::Tasks => "task-device-filter",
                    DeviceFilter::Workspaces => "workspace-device-filter",
                    DeviceFilter::Automation => "automation-device-filter",
                    DeviceFilter::ImChannels => "im-channel-device-filter",
                })
                .outline().app_icon(IconName::Monitor).app_label(label).dropdown_caret(true)
                .disabled(match filter {
                    DeviceFilter::Tasks => self.task_editor.is_some(),
                    DeviceFilter::Workspaces => self.workspace_editor.is_some(),
                    DeviceFilter::Agents => {
                        self.agent_editor.is_some()
                            || self.agent_operation.as_ref().is_some_and(|op| !op.finished)
                    }
                    DeviceFilter::Automation | DeviceFilter::ImChannels => false,
                })
                .dropdown_menu(move |menu, _, _| {
                    choices.iter().fold(menu, |menu, (choice, name)| {
                        let checked = choice == &selected;
                        let choice = choice.clone();
                        let settings = settings.clone();
                        let item = if choice.is_none() {
                            style::menu_item_with_badge(name.clone(), t("This device"))
                        } else {
                            style::menu_item(name.clone())
                        };
                        menu.item(item.checked(checked).on_click(move |_, _, cx| {
                            settings.update(cx, |this, cx| {
                                match filter {
                                    DeviceFilter::Tasks => {
                                        this.task_device = choice.clone();
                                        this.task_delete = None;
                                    }
                                    DeviceFilter::Workspaces => {
                                        this.workspace_device = choice.clone();
                                        this.workspace_delete = None;
                                        this.workspace_error = None;
                                    }
                                    DeviceFilter::Agents => {
                                        if this.agent_device != choice {
                                            this.agent_device = choice.clone();
                                            this.reset_agent_state();
                                        }
                                    }
                                    DeviceFilter::Automation => {
                                        if this.automation_device != choice {
                                            this.automation_device = choice.clone();
                                            this.automation.reset_for_device();
                                            this.load_automation(cx);
                                        }
                                    }
                                    DeviceFilter::ImChannels => {
                                        if this.im_channel_device != choice {
                                            this.im_channel_device = choice.clone();
                                            this.imc.reset_for_device();
                                            this.load_imc_overview(cx);
                                        }
                                    }
                                }
                                cx.notify();
                            }).ok();
                        }))
                    })
                }))
    }

    fn heading(title: &'static str, cx: &App) -> impl IntoElement {
        div()
            .mb_4()
            .text_size(TEXT)
            .font_weight(FontWeight::MEDIUM)
            .text_color(cx.theme().muted_foreground)
            .child(t(title))
    }

    /// A labelled setting: name and hint on the left, the control on the right.
    fn row(label: &'static str, hint: Option<String>, control: AnyElement, cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .py_3()
            .flex()
            .items_center()
            .gap_4()
            .border_b_1()
            .border_color(theme.border.opacity(0.6))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(TEXT).child(t(label)))
                    .when_some(hint, |this, hint| {
                        this.child(
                            div()
                                .text_size(TEXT)
                                .text_color(theme.muted_foreground)
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(hint),
                        )
                    }),
            )
            .child(control)
    }

}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        // Each input submits on Enter, like clicking its button.
        let on_enter = |input: &Entity<InputState>,
                        window: &mut Window,
                        cx: &mut Context<Self>,
                        submit: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            cx.subscribe_in(input, window, move |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    submit(this, window, cx);
                }
            })
        };
        if self.name_input.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(t("Device name")));
            let sub = on_enter(&input, window, cx, |this, _, cx| this.save_rename(cx));
            self._input_subscriptions.push(sub);
            self.name_input = Some(input);
        }
        if self.site_url_input.is_none() {
            let initial = remote::configured_site_url().unwrap_or_else(remote::site_url);
            let input = cx.new(|cx| {
                let mut st = InputState::new(window, cx).placeholder("https://codey.example.com");
                st.set_value(initial, window, cx);
                st
            });
            let sub = on_enter(&input, window, cx, |this, _, cx| this.save_site_url(cx));
            self._input_subscriptions.push(sub);
            self.site_url_input = Some(input);
        }
        if self.auth_input.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("codey1.…"));
            let sub = on_enter(&input, window, cx, |this, _, cx| this.submit_connect(cx));
            self._input_subscriptions.push(sub);
            self.auth_input = Some(input);
        }
        let content = match self.section {
            Section::General => self.render_general(window, cx),
            Section::Appearance => self.render_appearance(window, cx),
            Section::Agents => self.render_agents(window, cx),
            Section::Tasks => self.render_tasks(window, cx),
            Section::Automation => self.render_automation(window, cx),
            Section::ImChannels => self.render_im_channels(window, cx),
            Section::Devices => self.render_devices(window, cx),
            Section::Workspaces => self.render_workspaces(window, cx),
            Section::Shortcuts => self.render_shortcuts(cx),
            Section::About => self.render_about(cx),
        };
        div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .text_color(theme.foreground)
            .bg(theme.background)
            .child(self.render_nav(window, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(style::layout::HEADER)
                            .flex_none()
                            .flex()
                            .child(Self::drag_strip("settings-content-drag")),
                    )
                    .child(
                        div()
                            .id("settings-content")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .px(CONTENT_PADDING)
                            .pt_2()
                            .pb_8()
                            .child({
                                use crate::motion::MotionExt as _;
                                div()
                                    .w_full()
                                    .max_w(CONTENT_MAX_WIDTH)
                                    .mx_auto()
                                    .child(content)
                                    .enter_slide_x(
                                        ("settings-section", self.section_epoch),
                                        crate::motion::tokens::SLIDE_CONTENT_X,
                                    )
                            }),
                    ),
            )
    }
}


/// Why a paired device does not answer directly, in plain words.
fn direct_hint(note: &str) -> String {
    let note_lower = note.to_lowercase();
    if note_lower.contains("blocked") || note_lower.contains("permission") {
        t("Not reachable on this network: on macOS allow Codey in System Settings → Privacy & Security → Local Network, on both machines.").into()
    } else if note_lower.contains("timed out") {
        t("No answer on this network: guest or office Wi-Fi may keep devices apart, or a VPN takes the LAN traffic. Tailscale works around both.").into()
    } else if note_lower.contains("refused") {
        t("Found it, but the connection was refused: its Codey may be closed, outdated, or blocked by a firewall.").into()
    } else if note_lower.contains("no address") {
        t("It has no LAN or Tailscale address to reach it at.").into()
    } else {
        tf("Not reachable directly: {note}", &[("note", note.to_string())])
    }
}

/// What a bare `NAME` line is stored as.
fn shell_ref(name: &str) -> String {
    format!("${{{name}}}")
}

/// The editor's text for saved variables: a bare name for one taken from
/// the shell.
fn env_text(env: &[(String, String)]) -> String {
    env.iter()
        .map(|(k, v)| if *v == shell_ref(k) { k.clone() } else { format!("{k}={v}") })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `NAME=value` or `NAME` lines (blank lines and `#` comments skipped),
/// sorted by name.
fn parse_env(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut env = std::collections::BTreeMap::new();
    for (ix, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let valid = |name: &str| {
            name.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        };
        match line.split_once('=') {
            Some((name, value)) if valid(name.trim()) => {
                let value = value.trim();
                // Quotes as a shell would write them.
                let value = value
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                    .unwrap_or(value);
                env.insert(name.trim().to_string(), value.to_string());
            }
            // A bare name: its value from the user's shell, at each launch
            // (agl expands `${NAME}`).
            None if valid(line) => {
                env.insert(line.to_string(), shell_ref(line));
            }
            _ => return Err(tf("Environment line {n}: expected NAME=value.", &[("n", (ix + 1).to_string())])),
        }
    }
    Ok(env.into_iter().collect())
}

#[cfg(test)]
mod env_tests {
    #[test]
    fn parses_env_lines() {
        let env = super::parse_env("# key\nB=2\nexport A=\"x y\"\n\nC='z'\nD=a=b").unwrap();
        assert_eq!(
            env,
            vec![
                ("A".into(), "x y".into()),
                ("B".into(), "2".into()),
                ("C".into(), "z".into()),
                ("D".into(), "a=b".into())
            ]
        );
        assert!(super::parse_env("1BAD=x").is_err());
        assert_eq!(super::parse_env("MY_KEY").unwrap(), vec![("MY_KEY".into(), "${MY_KEY}".into())]);
        let saved = super::parse_env("MY_KEY\nB=2").unwrap();
        assert_eq!(super::env_text(&saved), "B=2\nMY_KEY");
        assert!(super::parse_env("1BAD").is_err());
        assert_eq!(super::parse_env("EMPTY=").unwrap(), vec![("EMPTY".into(), String::new())]);
    }
}

/// `text` as a QR code image (dark modules on white, with a quiet zone).
pub(crate) fn qr_image(text: &str) -> Option<Arc<Image>> {
    use qrcode::{EcLevel, QrCode, render::svg};
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::L).ok()?;
    let svg = code
        .render::<svg::Color>()
        .min_dimensions(480, 480)
        .dark_color(svg::Color("#000000"))
        .light_color(svg::Color("#ffffff"))
        .build();
    Some(Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes())))
}

#[cfg(test)]
mod qr_tests {
    #[test]
    fn a_long_authorization_code_fits_a_qr_code() {
        // Several endpoints make the code long; it must still render.
        let code = format!("codey1.{}", "A".repeat(1500));
        assert!(super::qr_image(&code).is_some());
    }
}
