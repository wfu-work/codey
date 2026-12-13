//! Headless CLI subcommands (`threads`, `tasks`, `term`, `peers`, `bots`, `groups`)
//! and stdio MCP server (`codey mcp`) layered on `codey-core`.

pub use codey_i18n as i18n;
pub use codey_common::{
    bot_avatars, chat_tabs, command, ids, paths, power, script_connect, themes,
};
pub use codey_core::{
    agent_cli, agl_bridge, bots, browser_host, cli_install, db, desktop_core, desktop_devices,
    device_cli, exec, git, hub, live, peer, project_logo, pty_host, remote, rt,
    serve, server_updater, service, services, ssh, sync, tasks, terminal_model,
    threads, usage,
};

pub mod cli_cmd;
pub mod mcp;
pub mod peer_cli;
pub mod task_cli;
pub mod term_cli;
pub mod thread_cli;
