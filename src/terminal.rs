//! An embedded terminal: `alacritty_terminal` runs the PTY and parses escape
//! sequences, and this view paints the visible grid in fixed-width cells.
//!
//! The shell runs on this machine, or on another device: then its PTY is
//! over there ([`crate::pty_host`]) and only its bytes travel.

use std::{borrow::Cow, path::PathBuf, sync::Arc};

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
struct Listener(mpsc::UnboundedSender<TermEvent>);

impl EventListener for Listener {
    fn send_event(&self, event: TermEvent) {
        self.0.unbounded_send(event).ok();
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

struct VisibleCell {
    row: usize,
    column: usize,
    width_in_cells: f32,
    text: SharedString,
    run: TextRun,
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
    title: SharedString,
    exited: bool,
    selecting: bool,
    /// Active IME composition text (preedit), rendered inline at the cursor.
    marked_text: String,
    /// Selected sub-range within `marked_text` in UTF-16 code units.
    marked_selected_range: Option<std::ops::Range<usize>>,
    focus_handle: FocusHandle,
    _events_task: Task<()>,
}

/// A command line for this device's shell (PowerShell on Windows, `sh`
/// elsewhere) that starts `program` with `args`, and `env` set for it alone.
pub(crate) fn shell_command(program: &str, args: &[&str], env: &[(String, String)]) -> String {
    let quote = |s: &str| {
        if cfg!(windows) {
            format!("'{}'", s.replace('\'', "''"))
        } else {
            format!("'{}'", s.replace('\'', r"'\''"))
        }
    };
    let mut line = String::new();
    for (name, value) in env {
        if cfg!(windows) {
            line.push_str(&format!("$env:{name}={}; ", quote(value)));
        } else {
            line.push_str(&format!("{name}={} ", quote(value)));
        }
    }
    if cfg!(windows) {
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

impl EventEmitter<TerminalExited> for TerminalView {}
impl EventEmitter<TerminalTitleChanged> for TerminalView {}
impl EventEmitter<TerminalMetaChanged> for TerminalView {}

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
        let listener = Listener(tx);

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

        Ok(Self::build(term, Link::Local(notifier), machine, size, rx, cx))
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
        let size = TermSize {
            columns: 80,
            lines: 24,
            cell_width: px(8.),
            cell_height: line_height(cx.theme().font_size),
        };
        let (tx, rx) = mpsc::unbounded();
        let listener = Listener(tx);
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
            size,
            term.clone(),
            listener,
            from_view,
        ));
        Self::build(term, Link::Remote(to_remote), view_machine, size, rx, cx)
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
        let listener = Listener(tx);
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
            from_view,
        ));
        Ok(Self::build_with_meta(term, Link::Remote(to_remote), view_machine, size, rx, Some(meta_rx), cx))
    }

    fn build(
        term: Arc<FairMutex<Term<Listener>>>,
        link: Link,
        machine: Option<String>,
        size: TermSize,
        rx: mpsc::UnboundedReceiver<TermEvent>,
        cx: &mut App,
    ) -> Entity<Self> {
        Self::build_with_meta(term, link, machine, size, rx, None, cx)
    }

    fn build_with_meta(
        term: Arc<FairMutex<Term<Listener>>>,
        link: Link,
        machine: Option<String>,
        size: TermSize,
        mut rx: mpsc::UnboundedReceiver<TermEvent>,
        meta_rx: Option<mpsc::UnboundedReceiver<crate::pty_host::MuxMeta>>,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| {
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
                while let Some(event) = rx.next().await {
                    // Coalesce bursts of output into a single repaint.
                    let mut events = vec![event];
                    while let Ok(event) = rx.try_recv() {
                        events.push(event);
                    }
                    let result = this.update(cx, |this: &mut Self, cx| {
                        for event in events {
                            this.handle_event(event, cx);
                        }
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
                title: shell_name().into(),
                exited: false,
                selecting: false,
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
                cx.emit(TerminalExited { success: Some(status.success()) });
            }
            TermEvent::Exit if !self.exited => {
                self.exited = true;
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
