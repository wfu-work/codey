//! Headless core engine, database, networking, device sync, PTY/browser hosts,
//! bots, scheduled tasks, and usage analytics for Codey.
//!
//! Intentionally free of any GPUI / WebView / desktop GUI dependencies.

pub use codey_i18n as i18n;
pub use codey_common::{
    bot_avatars, chat_tabs, command, ids, paths, power, script_connect, themes,
};
#[cfg(target_os = "macos")]
pub use codey_common::macos_volume;

pub mod agent_cli;
pub mod agl_bridge;
pub mod automation;
pub mod bots;
pub mod browser_bridge;
pub mod browser_host;
pub mod browser_use;
pub mod cli_install;
pub mod computer_use;
pub mod db;
pub mod desktop_core;
pub mod desktop_devices;
pub mod device_cli;
pub mod exec;
pub mod fs_ops;
pub mod git;
pub mod hub;
pub mod im_bridge;
pub mod imc;
pub mod live;
pub mod peer;
pub mod project_logo;
pub mod pty_host;
pub mod remote;
pub mod rt;
pub mod serve;
pub mod server_updater;
pub mod service;
pub mod services;
pub mod ssh;
pub mod sync;
pub mod tasks;
pub mod terminal_model;
pub mod threads;
pub mod turn_cards;
pub mod ui_cards;
pub mod usage;
