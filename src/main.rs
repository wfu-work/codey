// A GUI app on Windows: no console window opens with it.
#![cfg_attr(all(windows, feature = "app", not(debug_assertions)), windows_subsystem = "windows")]
// Built without windows, what only they use goes unused.
#![cfg_attr(not(feature = "app"), allow(dead_code, unused_imports))]

// Workspace crate re-exports keep desktop modules concise while decoupling
// pure backend, CLI, and i18n crates from GPUI / WebView compilation.
pub use codey_i18n as i18n;
pub use codey_common::{chat_tabs, command, ids, paths, power, script_connect, themes};
pub use codey_core::{
    agl_bridge, automation, browser_bridge, browser_host, browser_use, cli_install, computer_use,
    db, desktop_devices, exec, git, imc, live, peer, project_logo, pty_host, remote, rt, serve,
    server_updater, service, services, ssh, sync, tasks, ui_cards, usage,
};
pub use codey_cli::{browser_cli, cli_cmd, computer_cli, mcp, peer_cli, task_cli, term_cli, thread_cli};

#[cfg(feature = "app")]
mod agent_icons;
#[cfg(feature = "app")]
mod agent_panel;
#[cfg(feature = "app")]
mod autostart;
#[cfg(feature = "app")]
mod background;
mod bot_avatars;
mod bots;
#[cfg(feature = "app")]
mod bot_dialog;
mod desktop_core;
mod device_cli;
#[cfg(feature = "app")]
mod file_tree;
#[cfg(feature = "app")]
mod git_panel;
mod hub;
#[cfg(feature = "app")]
mod hub_view;
#[cfg(feature = "app")]
mod icons;
#[cfg(feature = "app")]
mod im_channel_dialog;
#[cfg(feature = "app")]
mod image_clipboard;
#[cfg(feature = "app")]
mod keymap;
#[cfg(target_os = "macos")]
mod macos_install;
#[cfg(feature = "app")]
mod model_picker;
#[cfg(feature = "app")]
mod motion;
#[cfg(feature = "app")]
mod settings;
#[cfg(feature = "app")]
mod panel_views;
#[cfg(feature = "app")]
mod project_avatar;
#[cfg(feature = "app")]
mod project_dialog;
#[cfg(feature = "app")]
mod project_filter;
#[cfg(feature = "app")]
mod project_picker;
#[cfg(feature = "app")]
mod search_palette;
#[cfg(feature = "app")]
mod style;
#[cfg(feature = "app")]
mod surface_host;
#[cfg(feature = "app")]
mod surfaces;
#[cfg(feature = "app")]
mod terminal;
#[cfg(feature = "app")]
mod terminal_workspace;
mod threads;
#[cfg(feature = "app")]
mod tray;
#[cfg(all(feature = "app", target_os = "macos"))]
mod updater;
/// Sparkle is macOS only; Windows and Linux read the CDN's release feed.
#[cfg(all(feature = "app", not(target_os = "macos")))]
#[path = "online_updater.rs"]
mod updater;
#[cfg(all(test, feature = "app", target_os = "macos"))]
#[allow(dead_code)]
mod online_updater;
#[cfg(feature = "app")]
mod usage_panel;
#[cfg(feature = "app")]
mod workspace;
#[cfg(feature = "app")]
mod workspace_switcher;

#[cfg(feature = "app")]
use std::path::PathBuf;

#[cfg(feature = "app")]
use gpui_kit::*;


#[cfg(feature = "app")]
actions!(
    codey,
    [
        Quit,
        QuitCompletely,
        NewWindow,
        Minimize,
        OpenFolder,
        Save,
        CloseTab,
        ToggleSidebar,
        ToggleGitPanel,
        ToggleTerminal,
        RefreshProject,
        OpenEditor,
        NewThread,
        NewTab,
        ReopenTab,
        NextTab,
        PrevTab,
        SelectTab1,
        SelectTab2,
        SelectTab3,
        SelectTab4,
        SelectTab5,
        SelectTab6,
        SelectTab7,
        SelectTab8,
        SelectLastTab,
        OpenSettings,
        OpenUsage,
        CheckForUpdates,
        OpenSurface,
        Search,
    ]
);

/// Set when the updater runs, so the menu offers "Check for Updates…".
#[cfg(feature = "app")]
struct UpdaterRunning;
#[cfg(feature = "app")]
impl Global for UpdaterRunning {}

/// The menu bar, in the current language; set again when it changes.
#[cfg(feature = "app")]
pub fn set_app_menus(cx: &mut App) {
    use i18n::t;
    let mut app_menu = vec![
        MenuItem::action(t("Settings…"), OpenSettings),
        MenuItem::action(t("Usage…"), OpenUsage),
    ];
    #[cfg(target_os = "macos")]
    if cx.has_global::<UpdaterRunning>() {
        app_menu.push(MenuItem::action(t("Check for Updates…"), CheckForUpdates));
    }
    app_menu.push(MenuItem::separator());
    if background::enabled() {
        // Quit closes the desktop, and the service keeps working.
        app_menu.push(MenuItem::action(t("Quit Codey"), Quit));
        app_menu.push(MenuItem::action(t("Quit Codey Completely"), QuitCompletely));
    } else {
        app_menu.push(MenuItem::action(t("Quit Codey"), Quit));
    }
    cx.set_menus([
        Menu::new("Codey").items(app_menu),
        Menu::new(t("File")).items([
            MenuItem::action(t("New Thread"), NewThread),
            MenuItem::action(t("Open Folder…"), OpenFolder),
            MenuItem::action(t("Save"), Save),
            MenuItem::action(t("Close Tab"), CloseTab),
        ]),
        Menu::new(t("View")).items([
            MenuItem::action(t("Open Editor Window"), OpenEditor),
            MenuItem::separator(),
            MenuItem::action(t("Toggle Sidebar"), ToggleSidebar),
            MenuItem::action(t("Toggle Git Changes"), ToggleGitPanel),
            MenuItem::action(t("Open a Surface…"), OpenSurface),
            MenuItem::action(t("Toggle Terminal"), ToggleTerminal),
            MenuItem::separator(),
            MenuItem::action(t("Refresh"), RefreshProject),
        ]),
        // Desktop windows keep their own menu bar.
        Menu::new(t("Window")).items([
            MenuItem::action(t("New Window"), NewWindow),
            MenuItem::separator(),
            MenuItem::action(t("Minimize"), Minimize),
        ]),
    ]);
    tray::refresh(cx);
}

fn main() {
    desktop_core::set_build_id(env!("CODEY_BUILD_ID"));
    // `ssh` asking for a server's password (see `ssh::askpass`).
    if let Some(code) = ssh::askpass() {
        std::process::exit(code);
    }
    // Agents and computer use run as Codey itself (see `agl_bridge::set_home`);
    // those launches come back here first.
    // Task Scheduler cannot persist an environment block with its action.
    #[cfg(windows)]
    {
        let mut args = std::env::args_os().skip(1);
        if args.next().as_deref() == Some(std::ffi::OsStr::new("serve"))
            && args.next().as_deref() == Some(std::ffi::OsStr::new("--home"))
            && let Some(dir) = args.next() {
            // SAFETY: no worker thread has started.
            unsafe { std::env::set_var("CODEY_HOME", dir); }
            if args.next().as_deref() == Some(std::ffi::OsStr::new("--background")) {
                // A scheduled console build must leave its startup console
                // when the user logs in. Foreground CLI invocations keep it.
                unsafe { windows_sys::Win32::System::Console::FreeConsole() };
            }
        }
    }
    agl_bridge::set_home();
    if let Some(code) = agl_bridge::helper_from_args() {
        std::process::exit(code);
    }
    if std::env::args().nth(1).as_deref() == Some(browser_bridge::NATIVE_HOST_ARG) {
        std::process::exit(browser_bridge::run_native_host());
    }
    // Started from a terminal (`make dev`), leave it: an interactive login
    // shell agl runs to read PATH would otherwise take the terminal's
    // foreground and keep it, so Ctrl-C stops reaching the terminal. Done
    // here, before any thread exists, so children still start with
    // posix_spawn: forking this multithreaded app crashes the child on macOS.
    // From Finder there is no terminal, and this changes nothing.
    #[cfg(unix)]
    // SAFETY: setsid only changes this process's session; no threads yet.
    unsafe {
        libc::setsid();
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("--version" | "-V")) {
        println!("codey {}", env!("CARGO_PKG_VERSION"));
        std::process::exit(0);
    }
    if matches!(args.first().map(String::as_str), Some("help" | "--help" | "-h")) {
        println!("codey {}\n\n{}", env!("CARGO_PKG_VERSION"), thread_cli::USAGE);
        std::process::exit(0);
    }
    // `codey devices|send|fetch`: an agent reaching the other devices.
    if args.first().is_some_and(|a| device_cli::is_command(a)) {
        std::process::exit(device_cli::run_cli(&args));
    }
    // `codey threads|run|…`: threads here or on another device.
    if args.first().is_some_and(|a| thread_cli::is_command(a)) {
        std::process::exit(thread_cli::run(&args));
    }
    // `codey tasks …`: scheduled tasks here or on another device.
    if args.first().is_some_and(|a| task_cli::is_command(a)) {
        std::process::exit(task_cli::run(&args));
    }
    // `codey term …`: persistent terminal multiplexer control for agents and scripts.
    if args.first().is_some_and(|a| term_cli::is_command(a)) {
        std::process::exit(term_cli::run(&args));
    }
    // `codey peers | ask …`: bot-to-bot / agent-to-agent private messaging.
    if args.first().is_some_and(|a| peer_cli::is_command(a)) {
        std::process::exit(peer_cli::run(&args));
    }
    // `codey cli [status|install|uninstall]`: register or inspect global CLI on PATH.
    if args.first().is_some_and(|a| cli_cmd::is_command(a)) {
        std::process::exit(cli_cmd::run(&args));
    }
    // `codey browser …`: Chrome extension + headless Chromium browser automation.
    if args.first().is_some_and(|a| browser_cli::is_command(a)) {
        std::process::exit(browser_cli::run(&args));
    }
    // `codey computer …`: macOS Computer Use CLI.
    if args.first().is_some_and(|a| computer_cli::is_command(a)) {
        std::process::exit(computer_cli::run(&args));
    }
    // `codey mcp`: those commands as tools, for another agent.
    if args.first().map(String::as_str) == Some("mcp") {
        std::process::exit(mcp::run(&args[1..]));
    }
    // `codey service install|…`: `codey serve` at boot.
    if args.first().map(String::as_str) == Some("service") {
        std::process::exit(service::run(&args));
    }
    // `codey serve`: the engine without a window.
    if args.first().map(String::as_str) == Some("serve") {
        std::process::exit(serve::run());
    }
    // `codey pty-daemon`: standalone persistent terminal multiplexer daemon.
    if args.first().map(String::as_str) == Some("pty-daemon") {
        std::process::exit(pty_host::run_daemon());
    }
    if args.first().map(String::as_str) == Some("link") {
        std::process::exit(remote::serve_cli(&args));
    }
    if args.first().map(String::as_str) == Some("login") {
        std::process::exit(remote::login_cli(&args));
    }
    if args.first().map(String::as_str) == Some("update") {
        std::process::exit(server_updater::cli(&args));
    }
    #[cfg(feature = "app")]
    run_app();
    // Built without windows: a command it does not know.
    #[cfg(not(feature = "app"))]
    {
        eprintln!("codey {} (no windows in this build)\n\n{}", env!("CARGO_PKG_VERSION"), thread_cli::USAGE);
        std::process::exit(if args.is_empty() { 0 } else { 2 });
    }
}

/// Startup can fail before there is a workspace window to host a prompt.
#[cfg(feature = "app")]
fn desktop_startup_error(detail: String) -> ! {
    eprintln!("codey: {detail}");
    gpui_kit::application().run(move |cx| {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(size(px(480.), px(280.)), cx)),
            ..Default::default()
        };
        if let Err(err) = cx.open_window(options, move |window, cx| {
            window.set_window_title("Codey");
            window.on_next_frame(move |window, cx| {
                let answer = window.prompt(PromptLevel::Critical, "Codey", Some(&detail), &[PromptButton::ok("OK")], cx);
                cx.spawn(async move |_| {
                    let _ = answer.await;
                    std::process::exit(1);
                }).detach();
            });
            cx.new(|_| Empty)
        }) {
            eprintln!("codey: could not show the startup error: {err:#}");
            std::process::exit(1);
        }
        cx.on_window_closed(|_, _| std::process::exit(1)).detach();
        cx.activate(true);
    });
    std::process::exit(1)
}

/// The app: windows over the engine.
#[cfg(feature = "app")]
fn run_app() {
    serve::raise_nofile_limit();
    // Only the background service owns the database writer, agent sessions
    // and device listeners. A second desktop launch reopens the first GUI.
    let window_lock = match device_cli::acquire_or_reopen_window() {
        Ok(device_cli::WindowStartup::Acquired(lock)) => lock,
        Ok(device_cli::WindowStartup::Reopened) => return,
        Err(err) => desktop_startup_error(format!("{err:#}")),
    };
    // Publish `window.json` as soon as we own `window.lock`, before attaching
    // to the background service, so a second launch immediately wakes this
    // instance instead of racing the lock.
    let mut desktop_listener = device_cli::start_desktop_listener();
    let attach_and_snapshot = || -> anyhow::Result<desktop_core::Snapshot> {
        desktop_core::attach()?;
        let value = device_cli::desktop_call("snapshot", serde_json::json!({"deltas":true}))?;
        Ok(serde_json::from_value::<desktop_core::Snapshot>(value)?)
    };
    let initial = match attach_and_snapshot().or_else(|first_err| {
        eprintln!("codey: initial snapshot failed ({first_err:#}); retrying attach");
        std::thread::sleep(std::time::Duration::from_millis(200));
        attach_and_snapshot()
    }) {
        Ok(snapshot) => snapshot,
        Err(err) => {
            device_cli::stop_desktop_listener();
            drop(window_lock);
            desktop_startup_error(format!("Could not open Codey.\n\n{err:#}"))
        }
    };
    // If `codey service stop` asked the window to close while attaching, exit
    // cleanly without flashing a window.
    if let Some((_, windows)) = desktop_listener.as_mut() {
        while let Ok(action) = windows.try_recv() {
            if matches!(action, device_cli::WindowAction::Close) {
                device_cli::stop_desktop_listener();
                drop(window_lock);
                return;
            }
        }
    }
    let initial_root = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .and_then(|path| path.canonicalize().ok())
        .filter(|path| path.is_dir());

    // The interface language, before anything is drawn.
    i18n::apply(i18n::preference_from_setting(
        db::Db::open(&paths::database()).ok().and_then(|db| db.setting::<Option<String>>("language")).flatten(),
    ));

    let app = gpui_kit::application();
    #[cfg(target_os = "macos")]
    app.on_reopen(|cx| {
        if cx.windows().is_empty() {
            background::show(cx);
        }
    });

    app
        .with_assets(style::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            motion::init(cx);
            style::init_window_themes(cx);
            hub_view::init(initial, cx);

            terminal::init(cx);
            model_picker::init(cx);
            // Last: it keeps the bindings above and adds the rebindable ones.
            keymap::init(cx);

            device_cli::attach(cx, desktop_listener, background::show);

            cx.on_action(|_: &Quit, cx| background::quit(cx));
            cx.on_action(|_: &QuitCompletely, cx| background::quit_completely(cx));
            cx.on_app_quit(|_| {
                // The windows closing now are the ones to open next time.
                tray::stop();
                device_cli::stop_desktop_listener();
                hub::quitting();
                async {}
            })
            .detach();
            #[cfg(target_os = "macos")]
            if let Err(err) = autostart::migrate_legacy_entry() {
                eprintln!("codey: could not migrate the login item: {err:#}");
            }
            if updater::start(cx) {
                cx.set_global(UpdaterRunning);
                cx.on_action(|_: &CheckForUpdates, cx| updater::check(cx));
            }
            tray::start(cx);
            set_app_menus(cx);

            // The service remains available when the desktop closes. When the
            // menu bar icon is active in background mode, keep the desktop
            // alive without a window so the tray stays accessible.
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    if tray::keeps_app_alive() {
                        tray::refresh(cx);
                    } else {
                        background::quit(cx);
                    }
                }
            })
            .detach();

            cx.on_action(|_: &NewWindow, cx| workspace::open_new_window(cx));
            cx.on_action(|_: &Minimize, cx| {
                if let Some(window) = cx.active_window() {
                    window.update(cx, |_, window, _| window.minimize_window()).ok();
                }
            });

            // The windows open when Codey quit, each on its workspace; the
            // folder asked for opens in the first.
            let restore = hub::hub(cx).read(cx).shared().borrow().windows_to_restore();
            let mut restore = restore.into_iter();
            workspace::open_main_window(initial_root.clone(), restore.next(), cx);
            for id in restore {
                workspace::open_main_window(None, Some(id), cx);
            }
            cx.activate(true);
            std::thread::spawn(cli_install::sync_global_integrations);
            #[cfg(target_os = "macos")]
            macos_install::prompt_if_needed(cx);
        });
    device_cli::stop_desktop_listener();
    drop(window_lock);
}
