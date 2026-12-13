//! Session CLI/MCP launch arguments and agent briefings used by `hub` without
//! depending on the full `codey-cli` command implementations.

use serde_json::json;

/// Whether `protocol` supports automatic session MCP injection via CLI `extra_args`.
pub fn supports_auto_inject(protocol: agl::agents::Protocol) -> bool {
    matches!(protocol, agl::agents::Protocol::Claude | agl::agents::Protocol::Codex)
}

/// Extra CLI arguments that attach the built-in `codey_tasks` MCP server
/// (scheduled tasks + AGC peer direct-messaging tools, bound to `thread_id`)
/// to a local Claude or Codex session.
pub fn session_extra_args(
    protocol: agl::agents::Protocol,
    thread_id: u64,
    access: &str,
    from_agent: Option<&str>,
) -> Option<Vec<String>> {
    if !supports_auto_inject(protocol) {
        return None;
    }
    let exe = std::env::current_exe().ok()?.to_string_lossy().into_owned();
    let home = std::env::var_os("CODEY_HOME").map(|v| v.to_string_lossy().into_owned());
    Some(build_session_extra_args(protocol, &exe, home.as_deref(), thread_id, access, from_agent))
}

pub fn build_session_extra_args(
    protocol: agl::agents::Protocol,
    exe: &str,
    codey_home: Option<&str>,
    thread_id: u64,
    access: &str,
    from_agent: Option<&str>,
) -> Vec<String> {
    let mut mcp_args = vec![
        "mcp".to_string(),
        "--tasks-only".to_string(),
        "--with-peers".to_string(),
        "--thread".to_string(),
        thread_id.to_string(),
    ];
    if let Some(from) = from_agent.filter(|s| !s.trim().is_empty()) {
        mcp_args.push("--from".to_string());
        mcp_args.push(from.to_string());
    }
    mcp_args.push("--access".to_string());
    mcp_args.push(access.to_string());
    match protocol {
        agl::agents::Protocol::Claude => {
            let mut server = json!({
                "command": exe,
                "args": mcp_args,
            });
            if let Some(home) = codey_home {
                server["env"] = json!({ "CODEY_HOME": home });
            }
            let config = json!({ "mcpServers": { "codey_tasks": server } });
            let mut args = vec!["--mcp-config".to_string(), config.to_string()];
            match access {
                "edit" => {
                    args.push("--allowedTools".to_string());
                    args.push("mcp__codey_tasks__*".to_string());
                }
                crate::threads::ACCESS_READ_ONLY => {
                    args.push("--allowedTools".to_string());
                    args.push("mcp__codey_tasks__list_scheduled_tasks,mcp__codey_tasks__list_peers,mcp__codey_tasks__list_groups".to_string());
                }
                _ => {}
            }
            args
        }
        agl::agents::Protocol::Codex => {
            let mut args = vec![
                "-c".to_string(),
                format!("mcp_servers.codey_tasks.command={}", serde_json::to_string(exe).unwrap_or_default()),
                "-c".to_string(),
                format!("mcp_servers.codey_tasks.args={}", serde_json::to_string(&mcp_args).unwrap_or_default()),
            ];
            if let Some(home) = codey_home {
                args.push("-c".to_string());
                args.push(format!(
                    "mcp_servers.codey_tasks.env.CODEY_HOME={}",
                    serde_json::to_string(home).unwrap_or_default()
                ));
            }
            args
        }
        _ => Vec::new(),
    }
}

pub fn tasks_briefing(thread_id: u64, has_mcp: bool) -> Option<String> {
    let tz = crate::tasks::local_timezone();
    if has_mcp {
        return Some(format!(
            "<codey-tasks>\n\
             Codey has built-in scheduled task tools via the `codey_tasks` MCP server: \
             `list_scheduled_tasks`, `create_scheduled_task`, `update_scheduled_task`, `delete_scheduled_task`. \
             Use them directly for reminders, recurring checks, or scheduled runs (do not inspect Codey files or use system cron). \
             This device's timezone is {tz}. Minimum repeat interval is 5m.\n\
             </codey-tasks>\n\n"
        ));
    }
    let exe = std::env::current_exe().ok()?;
    let exe = shell_quote_task(&exe.to_string_lossy());
    Some(format!(
        "<codey-tasks>\n\
         Codey has built-in scheduled tasks (reminders, recurring checks, scheduled runs). \
         Use these commands directly (do not inspect Codey files or use system cron; timezone is {tz}; minimum repeat interval is 5m):\n\
         - {exe} tasks list --thread {thread_id} --json\n\
         - {exe} tasks create --thread {thread_id} --title \"<title>\" --prompt \"<what to do when triggered>\" (--every 5m | --cron \"0 9 * * *\" | --at \"YYYY-MM-DD HH:MM\") --json\n\
         - {exe} tasks update <id> --thread {thread_id} [--title ...] [--prompt ...] [--every|--cron|--at ...] [--enable|--disable] --json\n\
         - {exe} tasks delete <id> --thread {thread_id} --json\n\
         </codey-tasks>\n\n"
    ))
}

pub fn peers_briefing(thread_id: u64, from_name: &str, has_mcp: bool) -> Option<String> {
    if has_mcp {
        return Some("<codey-peers>\n\
             Codey exposes built-in peer messaging and bot/group management MCP tools:\n\
             - Private messages: `list_peers`, `ask_peer` (delivers directly to a bot's private chat and renders an interactive card here; never use `codey say` on bot chats).\n\
             - Manage bots: `create_bot`, `update_bot`, `delete_bot`.\n\
             - Manage groups: `list_groups`, `create_group`, `add_bot_to_group`, `remove_bot_from_group`, `update_group` (omit `group` to target the current group chat).\n\
             </codey-peers>\n\n".to_string());
    }
    let exe = std::env::current_exe().ok()?;
    let exe = shell_quote_peer(&exe.to_string_lossy());
    let env_prefix = std::env::var_os("CODEY_HOME")
        .map(|h| format!("CODEY_HOME={} ", shell_quote_peer(&h.to_string_lossy())))
        .unwrap_or_default();
    let from_q = shell_quote_peer(from_name);
    Some(format!(
        "<codey-peers>\n\
         You have built-in commands for private peer messaging and managing Codey bots and groups:\n\
         - List peers: {env_prefix}{exe} peers\n\
         - Private message a peer bot (renders a DouChat card here and records in their private chat): {env_prefix}{exe} ask \"<bot_name>\" --from {from_q} --thread {thread_id} \"<question>\"\n\
         - List bots: {env_prefix}{exe} bots\n\
         - Create a bot: {env_prefix}{exe} bots create --name \"<name>\" [--description \"...\"] [--instructions \"...\"] [--agent <id>] [--model <id>] [--access full|edit|ask|read_only]\n\
         - Update a bot: {env_prefix}{exe} bots update \"<bot_name>\" [--name ...] [--description ...] [--instructions ...] [--agent ...] [--model ...] [--access ...]\n\
         - Delete a bot: {env_prefix}{exe} bots delete \"<bot_name>\"\n\
         - List groups: {env_prefix}{exe} groups\n\
         - Create a group: {env_prefix}{exe} groups create --name \"<name>\" --bots \"<b1>,<b2>\" [--description ...] [--rules ...] [--lead \"<bot>\"]\n\
         - Add a bot to a group: {env_prefix}{exe} groups add \"<bot_name>\" --thread {thread_id} [--group \"<group_name>\"]\n\
         - Remove a bot from a group: {env_prefix}{exe} groups remove \"<bot_name>\" --thread {thread_id} [--group \"<group_name>\"]\n\
         - Update group settings: {env_prefix}{exe} groups update --thread {thread_id} [--group \"<group_name>\"] [--name ...] [--rules ...] [--lead \"<bot_name>\"]\n\
         Always use these commands (NEVER use `codey say` on bot chats or edit Codey files directly).\n\
         </codey-peers>\n\n"
    ))
}

/// Concise schema briefing for Codey's native inline Generative UI cards
/// (injected ONLY into desktop threads whose UI renders `codey-ui` cards).
pub fn ui_cards_briefing() -> String {
    "<codey-ui>\n\
     This desktop chat natively renders fenced ```codey-ui JSON blocks as interactive cards. Default to normal Markdown for regular text and simple lists/tables; only emit a ```codey-ui block (always with the `codey-ui` fence tag, never `json`) when an interactive component genuinely improves UX:\n\
     - Choice: {\"type\":\"choice\",\"questions\":[{\"prompt\":\"...\",\"multi_select\":false,\"options\":[{\"key\":\"1\",\"text\":\"...\",\"recommended\":true}]}]}\n\
     - Secret (saved locally to .env, never sent to chat): {\"type\":\"secret\",\"title\":\"...\",\"target_env_file\":\".env\",\"fields\":[{\"key\":\"API_KEY\",\"label\":\"...\",\"placeholder\":\"sk-...\"}]}\n\
     - Carousel (horizontal swipe cards): {\"type\":\"carousel\",\"title\":\"...\",\"items\":[{\"author_name\":\"...\",\"author_handle\":\"@...\",\"timestamp\":\"...\",\"body\":\"...\",\"reply\":{\"label\":\"...\",\"body\":\"...\"},\"url\":\"https://...\"}]}\n\
     - Form: {\"type\":\"form\",\"title\":\"...\",\"fields\":[{\"name\":\"...\",\"label\":\"...\",\"kind\":\"text|textarea|password|number|select|toggle\",\"options\":[...],\"required\":true}]}\n\
     - Sortable Table (for large datasets needing sort/CSV export): {\"type\":\"table\",\"title\":\"...\",\"columns\":[\"...\"],\"rows\":[[\"...\"]]}\n\
     - Chart: {\"type\":\"chart\",\"title\":\"...\",\"chart_type\":\"line|area|bar|pie\",\"labels\":[\"...\"],\"series\":[{\"name\":\"...\",\"values\":[1,2]}],\"unit\":\"ms\"}\n\
     - Map: {\"type\":\"map\",\"title\":\"...\",\"markers\":[{\"lat\":39.9,\"lng\":116.4,\"label\":\"...\"}],\"routes\":[[[39.9,116.4],[39.92,116.45]]]}\n\
     - Custom GUI / HTML sandbox (call window.codey.submit(payload) to reply to chat): {\"type\":\"widget\",\"title\":\"...\",\"description\":\"...\",\"html\":\"<div>...</div>\"}\n\
     </codey-ui>\n\n"
        .to_string()
}

fn shell_quote_task(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c)) {
        s.to_string()
    } else if cfg!(windows) {
        format!("& \"{s}\"")
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

fn shell_quote_peer(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c)) {
        s.to_string()
    } else if cfg!(windows) {
        format!("\"{}\"", s.replace('"', r#"\""#))
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}
