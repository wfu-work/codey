//! An embedded terminal: `alacritty_terminal` runs the PTY and parses escape
//! sequences, and this view paints the visible grid in fixed-width cells.
//!
//! The shell runs on this machine, or on another device: then its PTY is
//! over there ([`crate::pty_host`]) and only its bytes travel.

use std::{
    borrow::Cow,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use alacritty_terminal::{
    event::{Event as TermEvent, EventListener, Notify, OnResize, WindowSize},
    event_loop::{EventLoop, Msg, Notifier},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point as GridPoint, Side},
    selection::{Selection, SelectionType},
    sync::FairMutex,
    term::{
        self, Term, TermMode,
        cell::Flags,
        color::Colors,
    },
    tty,
    vte::ansi::{Color as AnsiColor, CursorShape, NamedColor, Processor, Rgb},
};
use anyhow::Context as _;
use futures::{SinkExt as _, StreamExt as _, channel::mpsc};
use smallvec::SmallVec;
use tokio_tungstenite::tungstenite::Message;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

const PADDING: f32 = 6.;

fn line_height(font_size: Pixels) -> Pixels {
    px((f32::from(font_size) * 1.4).ceil())
}

actions!(terminal, [Copy, Paste, SendTab, SendShiftTab, Clear]);

pub fn init(cx: &mut App) {
    // Copy, paste and clear are bound in `keymap`, so they can be changed.
    cx.bind_keys([
        // The window root binds tab for focus navigation; keep it for the shell.
        KeyBinding::new("tab", SendTab, Some("Terminal")),
        KeyBinding::new("shift-tab", SendShiftTab, Some("Terminal")),
    ]);
}

/// The default shell's name, the tab title until the shell sets one.
fn shell_name() -> String {
    if cfg!(windows) {
        return "PowerShell".into();
    }
    std::env::var("SHELL")
        .ok()
        .and_then(|shell| std::path::Path::new(&shell).file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "sh".into())
}

#[derive(Clone)]
struct Listener {
    tx: mpsc::UnboundedSender<TermEvent>,
    wakeup_pending: Arc<AtomicBool>,
}

impl Listener {
    fn new(tx: mpsc::UnboundedSender<TermEvent>) -> Self {
        Self {
            tx,
            wakeup_pending: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: TermEvent) {
        if matches!(event, TermEvent::Wakeup)
            && self.wakeup_pending.swap(true, Ordering::AcqRel)
        {
            return;
        }
        self.tx.unbounded_send(event).ok();
    }
}

#[derive(Clone, Copy, PartialEq)]
struct TermSize {
    columns: usize,
    lines: usize,
    cell_width: Pixels,
    cell_height: Pixels,
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.lines
    }
    fn screen_lines(&self) -> usize {
        self.lines
    }
    fn columns(&self) -> usize {
        self.columns
    }
}

impl TermSize {
    fn window_size(&self) -> WindowSize {
        WindowSize {
            num_lines: self.lines as u16,
            num_cols: self.columns as u16,
            cell_width: f32::from(self.cell_width) as u16,
            cell_height: f32::from(self.cell_height) as u16,
        }
    }
}

struct VisibleBgSpan {
    row: usize,
    start_col: usize,
    width_in_cells: f32,
    color: Hsla,
}

struct VisibleSegment {
    row: usize,
    start_col: usize,
    /// `Some(width_in_cells)` for wide / combining cells painted centered in their
    /// cell box; `None` for contiguous single-width runs shaped in one call with
    /// `force_width = Some(cell_width)` (which hits GPUI's LineLayoutCache).
    single_cell_width: Option<f32>,
    text: SharedString,
    runs: SmallVec<[TextRun; 4]>,
}

/// A detected clickable URL/hyperlink under the mouse cursor in the terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TerminalLinkMatch {
    /// Normalized `http://` or `https://` URL ready to open.
    url: String,
    /// Visible viewport cell ranges `(row, start_col, end_col_exclusive)` covered
    /// by the link (may span multiple rows for wrapped lines).
    spans: Vec<(usize, usize, usize)>,
}

impl TerminalLinkMatch {
    fn contains_cell(&self, row: usize, col: usize) -> bool {
        self.spans
            .iter()
            .any(|&(r, start, end)| r == row && col >= start && col < end)
    }
}

/// What the view tells a shell on another device.
enum RemoteMsg {
    Input(Vec<u8>),
    Resize { cols: u16, rows: u16 },
}

/// Where the shell is.
enum Link {
    Local(Notifier),
    Remote(tokio::sync::mpsc::UnboundedSender<RemoteMsg>),
}

pub struct TerminalView {
    term: Arc<FairMutex<Term<Listener>>>,
    link: Link,
    machine: Option<String>,
    size: TermSize,
    bounds: Bounds<Pixels>,
    bounds_measured: bool,
    title: SharedString,
    exited: bool,
    reconnecting: bool,
    selecting: bool,
    /// Mouse button currently pressed and forwarded to the PTY under `TermMode::MOUSE_MODE`.
    mouse_reported_button: Option<MouseButton>,
    /// Last 0-based viewport `(col, row)` reported to the PTY for drag/motion deduplication.
    last_mouse_cell: Option<(usize, usize)>,
    /// Last mouse position inside the terminal bounds (for refreshing hovered links on scroll/output).
    last_hover_position: Option<Point<Pixels>>,
    /// Last 0-based viewport `(col, row)` inspected for terminal links.
    last_hover_cell: Option<(usize, usize)>,
    /// Currently hovered URL/hyperlink in the visible terminal grid.
    hovered_link: Option<TerminalLinkMatch>,
    /// Whether the platform link-open modifier (`⌘` on macOS, `Ctrl` elsewhere) is currently held.
    link_modifier_down: bool,
    /// Link armed on `Cmd`/`Ctrl` + left mouse down, triggered on mouse up if not dragged away.
    pending_link_click: Option<(String, Point<Pixels>)>,
    /// Fractional scroll remainders (in cell units) so smooth trackpad scrolls
    /// accumulate across events instead of rounding small deltas to zero.
    scroll_remainder_x: f32,
    scroll_remainder_y: f32,
    /// Active IME composition text (preedit), rendered inline at the cursor.
    marked_text: String,
    /// Selected sub-range within `marked_text` in UTF-16 code units.
    marked_selected_range: Option<std::ops::Range<usize>>,
    focus_handle: FocusHandle,
    _events_task: Task<()>,
}

/// A command line for `machine`'s shell (PowerShell on Windows, `sh` elsewhere)
/// that starts `program` with `args`, and `env` set for it alone.
pub(crate) fn shell_command_for(
    machine: Option<&str>,
    program: &str,
    args: &[&str],
    env: &[(String, String)],
) -> String {
    let is_windows = match machine {
        None => cfg!(windows),
        Some(_) => program.contains('\\') || program.as_bytes().get(1) == Some(&b':'),
    };
    let quote = |s: &str| {
        if is_windows {
            format!("'{}'", s.replace('\'', "''"))
        } else {
            format!("'{}'", s.replace('\'', r"'\''"))
        }
    };
    let mut line = String::new();
    for (name, value) in env {
        if is_windows {
            line.push_str(&format!("$env:{name}={}; ", quote(value)));
        } else {
            line.push_str(&format!("{name}={} ", quote(value)));
        }
    }
    if is_windows {
        line.push_str("& ");
    }
    line.push_str(&quote(program));
    for arg in args {
        line.push(' ');
        line.push_str(arg);
    }
    line
}

/// The shell or command ended; `success` is its exit status, when known.
pub struct TerminalExited {
    pub success: Option<bool>,
}

/// The shell updated its terminal title (OSC 0/2).
pub struct TerminalTitleChanged(pub SharedString);

/// Structured metadata update from a persistent multiplexer session
/// (detected agent, explicit status pill, title, activity).
pub struct TerminalMetaChanged(pub crate::pty_host::MuxMeta);

/// The user clicked a URL/hyperlink in the terminal output.
pub struct TerminalOpenUrl {
    /// The device the terminal runs on (`None` = this device).
    pub machine: Option<String>,
    /// Normalized `http://` or `https://` URL.
    pub url: String,
}

impl EventEmitter<TerminalExited> for TerminalView {}
impl EventEmitter<TerminalTitleChanged> for TerminalView {}
impl EventEmitter<TerminalMetaChanged> for TerminalView {}
impl EventEmitter<TerminalOpenUrl> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TerminalView {
    pub fn new(cwd: Option<PathBuf>, cx: &mut App) -> anyhow::Result<Entity<Self>> {
        Self::local(cwd, None, Vec::new(), cx)
    }

    pub(crate) fn installer(command: String, cx: &mut App) -> anyhow::Result<Entity<Self>> {
        #[cfg(windows)]
        let shell = tty::Shell::new("powershell.exe".into(), vec!["-NoProfile".into(), "-Command".into(), command]);
        #[cfg(not(windows))]
        let shell = tty::Shell::new("/bin/sh".into(), vec!["-c".into(), command]);
        Self::local(Some(crate::paths::home()), Some(shell), Vec::new(), cx)
    }

    /// Run a one-shot install/update/uninstall command on `machine` (`None` = this device),
    /// emitting [`TerminalExited`] with the command's exit status when it finishes.
    pub(crate) fn installer_on(
        machine: Option<String>,
        command: String,
        cx: &mut App,
    ) -> anyhow::Result<Entity<Self>> {
        let Some(machine) = machine else {
            return Self::installer(command, cx);
        };
        if let Some((program, args, env)) = crate::ssh::shell_with_command(&machine, &command, false) {
            return Self::local_with_machine(
                Some(machine),
                None,
                Some(tty::Shell::new(program, args)),
                env,
                cx,
            );
        }
        Ok(Self::remote_with_command(machine, None, None, None, Some((command, false)), cx))
    }

    /// Open an interactive shell on `machine`, optionally running `command` immediately
    /// while keeping the shell open for follow-up commands.
    pub(crate) fn remote_interactive(
        machine: String,
        command: Option<String>,
        cx: &mut App,
    ) -> Entity<Self> {
        if let Some(cmd) = command.as_deref() {
            if let Some((program, args, env)) = crate::ssh::shell_with_command(&machine, cmd, true)
                && let Ok(view) = Self::local_with_machine(
                    Some(machine.clone()),
                    None,
                    Some(tty::Shell::new(program, args)),
                    env,
                    cx,
                )
            {
                return view;
            }
            return Self::remote_with_command(machine, None, None, None, Some((cmd.to_string(), true)), cx);
        }
        Self::remote(machine, None, None, None, cx)
    }

    fn local(cwd: Option<PathBuf>, shell: Option<tty::Shell>, extra_env: Vec<(String, String)>, cx: &mut App) -> anyhow::Result<Entity<Self>> {
        Self::local_with_machine(None, cwd, shell, extra_env, cx)
    }

    fn local_with_machine(
        machine: Option<String>,
        cwd: Option<PathBuf>,
        shell: Option<tty::Shell>,
        extra_env: Vec<(String, String)>,
        cx: &mut App,
    ) -> anyhow::Result<Entity<Self>> {
        let size = TermSize {
            columns: 80,
            lines: 24,
            cell_width: px(8.),
            cell_height: line_height(cx.theme().font_size),
        };
        let (tx, rx) = mpsc::unbounded();
        let listener = Listener::new(tx);
        let wakeup_pending = listener.wakeup_pending.clone();

        let config = term::Config {
            scrolling_history: 10_000,
            ..Default::default()
        };
        let term = Arc::new(FairMutex::new(Term::new(config, &size, listener.clone())));

        let mut env = std::collections::HashMap::new();
        env.insert("TERM".to_string(), "xterm-256color".to_string());
        env.insert("COLORTERM".to_string(), "truecolor".to_string());
        env.insert("TERM_PROGRAM".to_string(), "codey".to_string());
        env.extend(extra_env);
        let installing = shell.is_some();
        if installing {
            env.insert("PATH".to_string(), crate::surfaces::shell_path().to_string_lossy().into_owned());
        }
        let options = tty::Options {
            shell,
            working_directory: cwd,
            drain_on_exit: installing,
            env,
            // Windows only: quote the shell's arguments, as Alacritty does by default.
            #[cfg(windows)]
            escape_args: true,
        };
        let pty = tty::new(&options, size.window_size(), 0)?;
        let event_loop = EventLoop::new(term.clone(), listener, pty, installing, false)?;
        let notifier = Notifier(event_loop.channel());
        event_loop.spawn();

        Ok(Self::build(term, Link::Local(notifier), machine, size, rx, wakeup_pending, cx))
    }

    /// A shell in `cwd` (or `bot`'s workspace / plain chat `thread`'s folder
    /// when `cwd` is `None`) on another device. It opens at once and says so in
    /// the terminal when that device cannot be reached.
    pub fn remote(
        machine: String,
        cwd: Option<PathBuf>,
        bot: Option<String>,
        thread: Option<u64>,
        cx: &mut App,
    ) -> Entity<Self> {
        // A server reached over SSH: its shell is `ssh` itself, run here.
        if let Some((program, args, env)) = crate::ssh::shell(&machine, cwd.as_deref(), bot.as_deref(), thread)
            && let Ok(view) = Self::local_with_machine(Some(machine.clone()), None, Some(tty::Shell::new(program, args)), env, cx) {
                return view;
            }
        Self::remote_with_command(machine, cwd, bot, thread, None, cx)
    }

    fn remote_with_command(
        machine: String,
        cwd: Option<PathBuf>,
        bot: Option<String>,
        thread: Option<u64>,
        command: Option<(String, bool)>,
        cx: &mut App,
    ) -> Entity<Self> {
        let size = TermSize {
            columns: 80,
            lines: 24,
            cell_width: px(8.),
            cell_height: line_height(cx.theme().font_size),
        };
        let (tx, rx) = mpsc::unbounded();
        let (exit_tx, exit_rx) = mpsc::unbounded();
        let listener = Listener::new(tx);
        let wakeup_pending = listener.wakeup_pending.clone();
        let config = term::Config {
            scrolling_history: 10_000,
            ..Default::default()
        };
        let term = Arc::new(FairMutex::new(Term::new(config, &size, listener.clone())));
        let (to_remote, from_view) = tokio::sync::mpsc::unbounded_channel();
        let device = crate::remote::name_of(&machine);
        let view_machine = Some(machine.clone());
        let chat = thread.filter(|_| cwd.is_none() && bot.is_none()).map(|id| (machine.clone(), id));
        let resolve_cwd = async move {
            let Some((machine, id)) = chat else { return Ok(cwd) };
            // Use the same directory as the agent and the existing PTY open message.
            let reply = crate::agl_bridge::backend_for(Some(&machine), crate::sync::SERVICE)
                .call("threads.dir", serde_json::json!({ "id": id }))
                .await?;
            let path = reply["path"].as_str().filter(|p| !p.is_empty()).context("The device did not return the chat directory")?;
            Ok(Some(PathBuf::from(path)))
        };
        let connect = async move { crate::agl_bridge::open(Some(&machine), crate::pty_host::SERVICE).await };
        crate::agl_bridge::runtime().spawn(run_remote(
            connect,
            device,
            resolve_cwd,
            bot,
            command,
            size,
            term.clone(),
            listener,
            Some(exit_tx),
            from_view,
        ));
        Self::build_with_channels(
            term,
            Link::Remote(to_remote),
            view_machine,
            size,
            rx,
            wakeup_pending,
            None,
            None,
            Some(exit_rx),
            cx,
        )
    }

    /// Attach to (or create) a persistent multiplexer session on this device
    /// (`machine == None`) or another device (`machine == Some(...)`). Closing
    /// this view detaches cleanly while the shell and any coding agents keep
    /// running in the background daemon.
    pub fn mux(
        machine: Option<String>,
        session_id: String,
        cwd: Option<PathBuf>,
        restart: bool,
        cx: &mut App,
    ) -> anyhow::Result<Entity<Self>> {
        #[cfg(not(unix))]
        if machine.is_none() {
            return Self::new(cwd, cx);
        }

        let size = TermSize {
            columns: 80,
            lines: 24,
            cell_width: px(8.),
            cell_height: line_height(cx.theme().font_size),
        };
        let (tx, rx) = mpsc::unbounded();
        let (meta_tx, meta_rx) = mpsc::unbounded();
        let (reconnecting_tx, reconnecting_rx) = mpsc::unbounded();
        let listener = Listener::new(tx);
        let wakeup_pending = listener.wakeup_pending.clone();
        let config = term::Config {
            scrolling_history: 10_000,
            ..Default::default()
        };
        let term = Arc::new(FairMutex::new(Term::new(config, &size, listener.clone())));
        let (to_remote, from_view) = tokio::sync::mpsc::unbounded_channel();
        let device = machine
            .as_deref()
            .map(crate::remote::name_of)
            .unwrap_or_else(crate::remote::this_name);
        let view_machine = machine.clone();
        crate::agl_bridge::runtime().spawn(run_mux(
            machine,
            device,
            session_id,
            cwd,
            restart,
            size,
            term.clone(),
            listener,
            meta_tx,
            reconnecting_tx,
            from_view,
        ));
        Ok(Self::build_with_channels(
            term,
            Link::Remote(to_remote),
            view_machine,
            size,
            rx,
            wakeup_pending,
            Some(meta_rx),
            Some(reconnecting_rx),
            None,
            cx,
        ))
    }

    fn build(
        term: Arc<FairMutex<Term<Listener>>>,
        link: Link,
        machine: Option<String>,
        size: TermSize,
        rx: mpsc::UnboundedReceiver<TermEvent>,
        wakeup_pending: Arc<AtomicBool>,
        cx: &mut App,
    ) -> Entity<Self> {
        Self::build_with_channels(term, link, machine, size, rx, wakeup_pending, None, None, None, cx)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_with_channels(
        term: Arc<FairMutex<Term<Listener>>>,
        link: Link,
        machine: Option<String>,
        size: TermSize,
        mut rx: mpsc::UnboundedReceiver<TermEvent>,
        wakeup_pending: Arc<AtomicBool>,
        meta_rx: Option<mpsc::UnboundedReceiver<crate::pty_host::MuxMeta>>,
        reconnecting_rx: Option<mpsc::UnboundedReceiver<bool>>,
        remote_exit_rx: Option<mpsc::UnboundedReceiver<Option<bool>>>,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| {
            if let Some(mut remote_exit_rx) = remote_exit_rx {
                cx.spawn(async move |this, cx| {
                    if let Some(success) = remote_exit_rx.next().await {
                        let _ = this.update(cx, |this: &mut Self, cx| {
                            if !this.exited {
                                this.exited = true;
                                cx.emit(TerminalExited { success });
                                cx.notify();
                            }
                        });
                    }
                })
                .detach();
            }
            if let Some(mut reconnecting_rx) = reconnecting_rx {
                cx.spawn(async move |this, cx| {
                    while let Some(mut reconnecting) = reconnecting_rx.next().await {
                        while let Ok(newer) = reconnecting_rx.try_recv() {
                            reconnecting = newer;
                        }
                        if this
                            .update(cx, |this: &mut Self, cx| {
                                if this.reconnecting != reconnecting {
                                    this.reconnecting = reconnecting;
                                    cx.notify();
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
            }
            if let Some(mut meta_rx) = meta_rx {
                cx.spawn(async move |this, cx| {
                    while let Some(mut meta) = meta_rx.next().await {
                        while let Ok(newer) = meta_rx.try_recv() {
                            meta = newer;
                        }
                        if this
                            .update(cx, |this: &mut Self, cx| {
                                if let Some(title) = meta.title.as_deref().filter(|t| !t.is_empty()) {
                                    let next: SharedString = title.to_string().into();
                                    if this.title != next {
                                        this.title = next.clone();
                                        cx.emit(TerminalTitleChanged(next));
                                    }
                                }
                                cx.emit(TerminalMetaChanged(meta));
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
            }

            let events_task = cx.spawn(async move |this, cx| {
                // Target ~120fps frame pacing during rapid output bursts while
                // keeping single keystrokes and sparse output at 0ms latency.
                const FRAME_BUDGET: Duration = Duration::from_millis(8);
                let mut last_notify = Instant::now() - FRAME_BUDGET;

                while let Some(event) = rx.next().await {
                    let mut events = vec![event];
                    while let Ok(event) = rx.try_recv() {
                        events.push(event);
                    }
                    // If we already painted within the current frame window and
                    // this batch only contains visual wakeups, wait out the rest
                    // of the 8ms frame budget so fast agent/build streams stay silky
                    // smooth instead of starving input and drag events.
                    let only_wakeups = events.iter().all(|e| matches!(e, TermEvent::Wakeup));
                    let elapsed = last_notify.elapsed();
                    if only_wakeups && elapsed < FRAME_BUDGET {
                        cx.background_executor()
                            .timer(FRAME_BUDGET - elapsed)
                            .await;
                        while let Ok(event) = rx.try_recv() {
                            events.push(event);
                        }
                    }
                    wakeup_pending.store(false, Ordering::Release);
                    last_notify = Instant::now();
                    let result = this.update(cx, |this: &mut Self, cx| {
                        for event in events {
                            this.handle_event(event, cx);
                        }
                        this.refresh_hovered_link_if_needed();
                        cx.notify();
                    });
                    if result.is_err() {
                        break;
                    }
                }
            });

            Self {
                term,
                link,
                machine,
                size,
                bounds: Bounds::default(),
                bounds_measured: false,
                title: shell_name().into(),
                exited: false,
                reconnecting: false,
                selecting: false,
                mouse_reported_button: None,
                last_mouse_cell: None,
                last_hover_position: None,
                last_hover_cell: None,
                hovered_link: None,
                link_modifier_down: false,
                pending_link_click: None,
                scroll_remainder_x: 0.0,
                scroll_remainder_y: 0.0,
                marked_text: String::new(),
                marked_selected_range: None,
                focus_handle: cx.focus_handle(),
                _events_task: events_task,
            }
        })
    }

    pub fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn handle_event(&mut self, event: TermEvent, cx: &mut Context<Self>) {
        match event {
            TermEvent::Title(title) => {
                let next: SharedString = title.into();
                if self.title != next {
                    self.title = next.clone();
                    cx.emit(TerminalTitleChanged(next));
                }
            }
            TermEvent::ResetTitle => {
                let next: SharedString = shell_name().into();
                if self.title != next {
                    self.title = next.clone();
                    cx.emit(TerminalTitleChanged(next));
                }
            }
            TermEvent::PtyWrite(text) => self.write(text.into_bytes()),
            TermEvent::ClipboardStore(_, text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text))
            }
            TermEvent::ClipboardLoad(_, format) => {
                let text = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .unwrap_or_default();
                self.write(format(&text).into_bytes());
            }
            TermEvent::ColorRequest(index, format) => {
                let color = self.term.lock().colors()[index].unwrap_or_else(|| default_rgb(index));
                self.write(format(color).into_bytes());
            }
            TermEvent::TextAreaSizeRequest(format) => {
                self.write(format(self.size.window_size()).into_bytes());
            }
            // The child's status comes before `Exit`.
            TermEvent::ChildExit(status) if !self.exited => {
                self.exited = true;
                self.reconnecting = false;
                cx.emit(TerminalExited { success: Some(status.success()) });
            }
            TermEvent::Exit if !self.exited => {
                self.exited = true;
                self.reconnecting = false;
                cx.emit(TerminalExited { success: None });
            }
            _ => {}
        }
    }

    fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        match &self.link {
            Link::Local(notifier) => notifier.notify(bytes),
            Link::Remote(remote) => {
                let _ = remote.send(RemoteMsg::Input(bytes.into().into_owned()));
            }
        }
    }

    /// Type a command into the shell and run it, as if typed.
    pub(crate) fn run_command(&mut self, command: &str) {
        self.input(format!("{command}\r").into_bytes());
    }

    fn input(&mut self, bytes: impl Into<Cow<'static, [u8]>>) {
        let mut term = self.term.lock();
        term.scroll_display(Scroll::Bottom);
        term.selection = None;
        drop(term);
        self.write(bytes);
    }

    fn set_bounds(&mut self, bounds: Bounds<Pixels>, cell_width: Pixels, cell_height: Pixels, cx: &mut Context<Self>) {
        self.bounds = bounds;
        self.bounds_measured = true;
        let columns = ((bounds.size.width / cell_width).floor() as usize).max(2);
        let lines = ((bounds.size.height / cell_height).floor() as usize).max(1);
        let size = TermSize {
            columns,
            lines,
            cell_width,
            cell_height,
        };
        if size != self.size {
            self.size = size;
            self.term.lock().resize(size);
            match &mut self.link {
                Link::Local(notifier) => notifier.on_resize(size.window_size()),
                Link::Remote(remote) => {
                    let _ = remote.send(RemoteMsg::Resize { cols: columns as u16, rows: lines as u16 });
                }
            }
            cx.notify();
        }
    }
}

impl Drop for TerminalView {
    fn drop(&mut self) {
        // A remote shell ends when its channel does.
        if let Link::Local(notifier) = &self.link {
            let _ = notifier.0.send(Msg::Shutdown);
        }
    }
}

mod input;
mod remote;
mod render;
#[cfg(test)]
mod tests;

use remote::{run_mux, run_remote};
use render::{default_rgb, resolve_color, rgb_to_hsla};
