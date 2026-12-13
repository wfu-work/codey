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
    let policy = crate::automation::policy();
    // Codex already loads its native bundled browser & computer-use plugins, so
    // auto-inject Codey's browser/computer MCP tools into Claude sessions while
    // keeping the CLI available to all agents.
    let with_browser = protocol == agl::agents::Protocol::Claude
        && (policy.browser_use_enabled || policy.headless_browser_enabled);
    let with_computer = protocol == agl::agents::Protocol::Claude
        && crate::computer_use::supported()
        && policy.computer_use_enabled;
    Some(build_session_extra_args_with_automation(
        protocol,
        &exe,
        home.as_deref(),
        thread_id,
        access,
        from_agent,
        with_browser,
        with_computer,
    ))
}

pub fn build_session_extra_args(
    protocol: agl::agents::Protocol,
    exe: &str,
    codey_home: Option<&str>,
    thread_id: u64,
    access: &str,
    from_agent: Option<&str>,
) -> Vec<String> {
    build_session_extra_args_with_automation(
        protocol,
        exe,
        codey_home,
        thread_id,
        access,
        from_agent,
        false,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_session_extra_args_with_automation(
    protocol: agl::agents::Protocol,
    exe: &str,
    codey_home: Option<&str>,
    thread_id: u64,
    access: &str,
    from_agent: Option<&str>,
    with_browser: bool,
    with_computer: bool,
) -> Vec<String> {
    let mut mcp_args = vec![
        "mcp".to_string(),
        "--tasks-only".to_string(),
        "--with-peers".to_string(),
        "--thread".to_string(),
        thread_id.to_string(),
    ];
    if with_browser {
        mcp_args.push("--with-browser".to_string());
    }
    if with_computer {
        mcp_args.push("--with-computer".to_string());
    }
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

/// Unified Browser Use & Computer Use briefing injected into local agent
/// sessions when at least one automation capability is enabled.
pub fn automation_briefing(thread_id: u64, is_claude: bool, is_codex: bool) -> Option<String> {
    let policy = crate::automation::policy();
    let browser_on = policy.browser_use_enabled || policy.headless_browser_enabled;
    let computer_on = crate::computer_use::supported() && policy.computer_use_enabled;
    if !browser_on && !computer_on {
        return None;
    }
    let exe = std::env::current_exe()
        .map(|p| shell_quote_task(&p.to_string_lossy()))
        .unwrap_or_else(|_| "codey".to_string());
    let env_prefix = std::env::var_os("CODEY_HOME")
        .map(|h| format!("CODEY_HOME={} ", shell_quote_task(&h.to_string_lossy())))
        .unwrap_or_default();
    let cmd = format!("{env_prefix}{exe}");

    if is_codex {
        let mut caps = Vec::new();
        if browser_on {
            caps.push(format!("`{cmd} browser ...`"));
        }
        if computer_on {
            caps.push(format!("`{cmd} computer ...`"));
        }
        return Some(format!(
            "<codey-automation>\n\
             Prefer your native browser/computer-use tools first. If unavailable or targeting a remote `--device`, Codey's built-in automation CLI is also enabled: {}.\n\
             </codey-automation>\n\n",
            caps.join(" and ")
        ));
    }

    if is_claude {
        let mut lines = vec![
            "<codey-automation>".to_string(),
            "Codey built-in automation MCP tools are enabled and ready (no need to call `status`/`permissions` first):".to_string(),
        ];
        if browser_on {
            let mode_desc = match (policy.browser_use_enabled, policy.headless_browser_enabled) {
                (true, true) => "Chrome extension (`user`) with headless Chromium fallback",
                (true, false) => "user Chrome extension (`user`)",
                (false, true) => "headless Chromium (`headless`)",
                (false, false) => "",
            };
            lines.push(format!(
                "- Browser (`codey_browser`, {mode_desc}): call `open`, `read`, `snapshot`, `click`, `type`, `key`, `scroll`, `wait`, or batch multiple actions in ONE call with `action: \"steps\"` and `steps: [...]`. `tab_id` defaults to the active/latest tab."
            ));
        }
        if computer_on {
            lines.push(
                "- macOS Computer Use (`codey_computer`): call `open`/`state`/`apps` then `click`/`type`/`key`/`scroll`, or batch multiple actions in ONE call with `action: \"steps\"` and `steps: [...]`. Target app windows are brought to the foreground automatically."
                    .to_string(),
            );
        }
        lines.push("</codey-automation>\n\n".to_string());
        return Some(lines.join("\n"));
    }

    let mut lines = vec![
        "<codey-automation>".to_string(),
        "Codey built-in automation is ENABLED and ready on this device. Go straight to the action — do NOT waste turns running `--help`, `browser status`, or `computer permissions` first.".to_string(),
        "IMPORTANT (sandboxed shells): `codey` talks to the local Codey daemon over loopback TCP and reads `$CODEY_HOME`. If your shell tool runs commands in a sandbox by default, run `codey` with sandbox bypass directly on the first attempt instead of failing and retrying. Omit `--json` for compact UI trees, and prefer `steps` to batch multiple actions in ONE command.".to_string(),
    ];
    if browser_on {
        let mode_desc = match (policy.browser_use_enabled, policy.headless_browser_enabled) {
            (true, true) => "user Chrome extension when connected, else headless Chromium",
            (true, false) => "user Chrome extension (logged-in Chrome tabs)",
            (false, true) => "headless Chromium",
            (false, false) => "",
        };
        lines.push(format!("Browser Use ({mode_desc}; `--tab` defaults to the active/latest tab):"));
        lines.push(format!("- Open / read / snapshot: {cmd} browser open <url> --session thread:{thread_id} | {cmd} browser read --session thread:{thread_id} | {cmd} browser snapshot [--screenshot] --session thread:{thread_id}"));
        lines.push(format!("- Interact: {cmd} browser click --element <n> --session thread:{thread_id} | {cmd} browser type --element <n> --text \"<text>\" [--submit] --session thread:{thread_id} | {cmd} browser key --key <key> --session thread:{thread_id} | {cmd} browser scroll --direction down --amount 600 --session thread:{thread_id}"));
        lines.push(format!("- Batch (preferred): {cmd} browser steps --session thread:{thread_id} --steps '[{{\"action\":\"open\",\"url\":\"https://...\"}},{{\"action\":\"wait\",\"ms\":1500}},{{\"action\":\"read\"}}]'"));
    }
    if computer_on {
        lines.push("macOS Computer Use (interactive commands automatically bring the target app window to the foreground):".to_string());
        lines.push(format!("- Open / inspect: {cmd} computer open --app \"<AppName>\" --session thread:{thread_id} | {cmd} computer state --app \"<AppName>\" [--no-screenshot] --session thread:{thread_id} | {cmd} computer apps --session thread:{thread_id}"));
        lines.push(format!("- Interact: {cmd} computer click --app \"<AppName>\" (--element <n> | --x <px> --y <px>) [--double] --session thread:{thread_id} | {cmd} computer type --app \"<AppName>\" --text \"<text>\" [--element <n>] [--clear] [--submit] --session thread:{thread_id} | {cmd} computer key --app \"<AppName>\" --key \"<combo>\" --session thread:{thread_id}"));
        lines.push(format!("- Batch (preferred; supports click/type/key/scroll/wait): {cmd} computer steps --app \"<AppName>\" --session thread:{thread_id} --steps '[{{\"action\":\"click\",\"x\":380,\"y\":49}},{{\"action\":\"type\",\"text\":\"...\",\"submit\":true}},{{\"action\":\"wait\",\"ms\":1200}}]'"));
    }
    lines.push("</codey-automation>\n\n".to_string());
    Some(lines.join("\n"))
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
