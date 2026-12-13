//! `codey mcp`: Codey as an MCP server on stdin/stdout, for an agent
//! (Claude Code, Codex, ChatGPT…) to manage scheduled tasks, threads, and
//! AGC-powered agent-to-agent private peer delegation (`list_peers`, `ask_peer`).
//!
//! With `--tasks-only [--with-peers] [--thread <id>] [--from <agent>]`, exposes
//! session-scoped scheduled-task and peer-messaging tools (automatically
//! injected into Codey's local Claude and Codex sessions).

use std::io::{BufRead as _, Write as _};

use anyhow::{Result, anyhow};
use serde_json::{Value, json};

use crate::{
    browser_cli, computer_cli, task_cli,
    thread_cli::{self, Start},
};

const PROTOCOL: &str = "2025-06-18";
/// How long a tool waits for a reply before handing back the thread's id.
const WAIT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Options {
    tasks_only: bool,
    with_peers: bool,
    with_browser: bool,
    with_computer: bool,
    thread: Option<u64>,
    access: Option<String>,
    from_agent: Option<String>,
    depth: u32,
    call_chain: Vec<String>,
}

struct ToolOutput {
    text: String,
    images: Vec<(String, String)>,
}

impl ToolOutput {
    fn text(text: String) -> Self {
        Self { text, images: Vec::new() }
    }

    fn into_content(self) -> Vec<Value> {
        let mut blocks = vec![json!({ "type": "text", "text": self.text })];
        for (mime, data) in self.images {
            blocks.push(json!({ "type": "image", "mimeType": mime, "data": data }));
        }
        blocks
    }
}

fn parse_options(args: &[String]) -> Options {
    let mut opts = Options {
        tasks_only: false,
        with_peers: false,
        with_browser: false,
        with_computer: false,
        thread: std::env::var("CODEY_THREAD").ok().and_then(|v| v.parse().ok()),
        access: std::env::var("CODEY_ACCESS").ok().filter(|v| !v.trim().is_empty()),
        from_agent: std::env::var("AGC_FROM_AGENT").ok().filter(|v| !v.trim().is_empty()),
        depth: std::env::var("AGC_DELEGATION_DEPTH").ok().and_then(|v| v.parse().ok()).unwrap_or(0),
        call_chain: std::env::var("AGC_CALL_CHAIN")
            .ok()
            .map(|v| v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect())
            .unwrap_or_default(),
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--tasks-only" {
            opts.tasks_only = true;
        } else if arg == "--with-peers" {
            opts.with_peers = true;
        } else if arg == "--with-browser" {
            opts.with_browser = true;
        } else if arg == "--with-computer" {
            opts.with_computer = true;
        } else if arg == "--thread" {
            if let Some(v) = it.next().and_then(|v| v.parse().ok()) {
                opts.thread = Some(v);
            }
        } else if let Some(v) = arg.strip_prefix("--thread=") {
            if let Ok(v) = v.parse() {
                opts.thread = Some(v);
            }
        } else if arg == "--access" {
            if let Some(v) = it.next().filter(|v| !v.trim().is_empty()) {
                opts.access = Some(v.clone());
            }
        } else if let Some(v) = arg.strip_prefix("--access=") {
            if !v.trim().is_empty() {
                opts.access = Some(v.to_string());
            }
        } else if arg == "--from" {
            if let Some(v) = it.next().filter(|v| !v.trim().is_empty()) {
                opts.from_agent = Some(v.clone());
            }
        } else if let Some(v) = arg.strip_prefix("--from=")
            && !v.trim().is_empty() {
                opts.from_agent = Some(v.to_string());
            }
    }
    opts
}

pub use codey_core::agent_cli::{build_session_extra_args, session_extra_args, supports_auto_inject};

/// Serve until stdin closes; the exit code.
pub fn run(args: &[String]) -> i32 {
    let opts = parse_options(args);
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            let _ = writeln!(stdout, "{}", json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "parse error" } }));
            continue;
        };
        // Notifications are not answered.
        let Some(id) = request.get("id").cloned() else { continue };
        let reply = match answer(request["method"].as_str().unwrap_or(""), &request["params"], &opts) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(err) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("{err:#}") } }),
        };
        if writeln!(stdout, "{reply}").and_then(|()| stdout.flush()).is_err() {
            break;
        }
    }
    0
}

fn answer(method: &str, params: &Value, opts: &Options) -> Result<Value> {
    match method {
        "initialize" => {
            let tz = crate::tasks::local_timezone();
            let (name, instructions) = if opts.tasks_only && opts.with_peers {
                (
                    "codey-tasks",
                    format!(
                        "Manage Codey scheduled tasks and privately collaborate with other local agents or bots via AGC. \
                         Use `list_peers` to see available agents (such as codex, claude) and bots, and `ask_peer` to privately \
                         delegate a focused query or subtask (e.g. drawing a diagram, specialist review) to another agent and get its reply back. \
                         Use create_scheduled_task, list_scheduled_tasks, update_scheduled_task, and delete_scheduled_task for schedules \
                         (local timezone: {tz}, minimum repeat interval: 5m)."
                    ),
                )
            } else if opts.tasks_only {
                (
                    "codey-tasks",
                    format!(
                        "Manage Codey scheduled tasks (reminders, recurring checks, one-time scheduled runs). \
                         Use create_scheduled_task, list_scheduled_tasks, update_scheduled_task, and delete_scheduled_task. \
                         Tasks created here default to triggering in the current chat/thread. \
                         This device's local timezone is {tz}. Minimum repeat interval is 5m."
                    ),
                )
            } else {
                (
                    "codey",
                    format!(
                        "Codey runs coding agents, AGC peer delegation, and scheduled tasks on the user's devices. \
                         Use `list_peers` and `ask_peer` to privately consult or delegate subtasks to another agent or bot (e.g. codex, claude). \
                         Start a thread on a device with start_thread (it waits for the agent's reply), continue it with send_message, and \
                         read it with get_thread. Manage reminders and scheduled tasks with create_scheduled_task, \
                         list_scheduled_tasks, update_scheduled_task, and delete_scheduled_task (local timezone: {tz}). \
                         Leave `device` out for this machine; list_devices names the others."
                    ),
                )
            };
            Ok(json!({
                "protocolVersion": match params["protocolVersion"].as_str() { Some(version @ ("2024-11-05" | "2025-03-26" | "2025-06-18")) => version, _ => PROTOCOL },
                "capabilities": { "tools": {} },
                "serverInfo": { "name": name, "version": env!("CARGO_PKG_VERSION") },
                "instructions": instructions,
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools(opts) })),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            let args = &params["arguments"];
            // A tool that fails says so in its result, for the agent to read.
            Ok(match call_tool(name, args, opts) {
                Ok(out) => json!({ "content": out.into_content() }),
                Err(err) => json!({ "content": [{ "type": "text", "text": format!("{err:#}") }], "isError": true }),
            })
        }
        other => Err(anyhow!("unknown method {other}")),
    }
}

fn task_tools(include_device: bool) -> Vec<Value> {
    let device = json!({ "type": "string", "description": "The device to use, by name (see list_devices); leave out for this machine." });
    let schedule_kind = json!({
        "type": "string",
        "enum": ["every", "cron", "at"],
        "description": "Schedule type: 'every' for a fixed interval (e.g. '5m', '30m', '2h'; minimum '5m'), 'cron' for a 5-field cron expression (e.g. '0 9 * * 1-5'), or 'at' for a one-time run."
    });
    let schedule_expr = json!({
        "type": "string",
        "description": "Schedule expression matching schedule_kind: Go duration for 'every' ('5m', '1h30m'), 5-field cron for 'cron' ('0 9 * * *'), or RFC 3339 / local 'YYYY-MM-DD HH:MM' for 'at'."
    });
    let timezone = json!({
        "type": "string",
        "description": "Optional IANA timezone for 'cron' schedules (e.g. 'Asia/Shanghai'). Defaults to this device's local timezone."
    });

    let mut list_props = json!({
        "all": { "type": "boolean", "description": "If true, list all scheduled tasks on this device instead of only tasks bound to the current chat/thread." }
    });
    let mut create_props = json!({
        "title": { "type": "string", "description": "Short human-readable task title (e.g. '喝水提醒' or 'Daily standup summary')." },
        "prompt": { "type": "string", "description": "The prompt sent to the agent each time the schedule fires. Write what should happen at trigger time (e.g. '提醒用户喝水'), not the user's request to create the task." },
        "schedule_kind": schedule_kind,
        "schedule_expr": schedule_expr,
        "timezone": timezone,
        "enabled": { "type": "boolean", "description": "Whether the task is active immediately. Default true." },
        "fresh": { "type": "boolean", "description": "Start a fresh session/topic on each run instead of continuing prior context. Default false." }
    });
    let mut update_props = json!({
        "id": { "type": "string", "description": "The scheduled task's id (from list_scheduled_tasks or create_scheduled_task)." },
        "title": { "type": "string", "description": "New task title." },
        "prompt": { "type": "string", "description": "New prompt sent when the schedule triggers." },
        "schedule_kind": schedule_kind,
        "schedule_expr": schedule_expr,
        "timezone": timezone,
        "enabled": { "type": "boolean", "description": "Enable (true) or pause (false) the task." },
        "fresh": { "type": "boolean", "description": "Whether each run starts a fresh session/topic." }
    });
    let mut delete_props = json!({
        "id": { "type": "string", "description": "The scheduled task's id to delete." }
    });

    if include_device {
        list_props["device"] = device.clone();
        create_props["device"] = device.clone();
        create_props["project"] = json!({ "type": "string", "description": "Working folder when creating a standalone task (no bound thread)." });
        create_props["agent"] = json!({ "type": "string", "description": "Agent id (claude, codex, …) for standalone tasks." });
        create_props["model"] = json!({ "type": "string" });
        create_props["access"] = json!({ "type": "string", "enum": ["full", "edit", "ask", "read_only"] });
        update_props["device"] = device.clone();
        delete_props["device"] = device;
    }

    vec![
        json!({
            "name": "list_scheduled_tasks",
            "description": "List Codey scheduled tasks (id, title, prompt, schedule, next run time, status).",
            "annotations": { "readOnlyHint": true },
            "inputSchema": { "type": "object", "properties": list_props },
        }),
        json!({
            "name": "create_scheduled_task",
            "description": "Create a Codey scheduled task that automatically triggers on a schedule (interval, cron, or one-time). Defaults to triggering in the current chat/bot/thread.",
            "inputSchema": {
                "type": "object",
                "required": ["title", "prompt", "schedule_kind", "schedule_expr"],
                "properties": create_props,
            },
        }),
        json!({
            "name": "update_scheduled_task",
            "description": "Update an existing Codey scheduled task by id (change title, prompt, schedule, or pause/resume with enabled).",
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": update_props,
            },
        }),
        json!({
            "name": "delete_scheduled_task",
            "description": "Delete a Codey scheduled task permanently by id.",
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": delete_props,
            },
        }),
    ]
}

fn peer_tools() -> Vec<Value> {
    let access_enum = json!({
        "type": "string",
        "enum": ["full", "edit", "ask", "read_only"],
        "description": "Permission mode for the bot's agent session (default 'edit')."
    });
    vec![
        json!({
            "name": "list_peers",
            "description": "List available local agents (e.g. claude, codex, antigravity) and Codey bots that you can privately consult or delegate tasks to via `ask_peer`.",
            "annotations": { "readOnlyHint": true },
            "inputSchema": { "type": "object", "properties": {} },
        }),
        json!({
            "name": "ask_peer",
            "description": "Privately send a query or subtask to another bot (by name/id) or local agent and wait for its reply. When the target is a bot, delivers directly into that bot's private chat and renders an interactive card here.",
            "inputSchema": {
                "type": "object",
                "required": ["target", "query"],
                "properties": {
                    "target": { "type": "string", "description": "Target bot name/id or agent id (see `list_peers`)." },
                    "query": { "type": "string", "description": "The specific question or subtask to send to the target peer." },
                    "context": { "type": "string", "description": "Optional background context to share with the target peer." },
                    "project": { "type": "string", "description": "Optional working folder path for raw agent targets." },
                    "wait": { "type": "boolean", "description": "Wait for the peer's reply and return it directly. Default true." }
                }
            },
        }),
        json!({
            "name": "create_bot",
            "description": "Create a new Codey bot with a name, description, optional standing instructions, and agent backend.",
            "inputSchema": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "description": "Display name of the new bot (e.g. '小美' or 'UI Designer')." },
                    "description": { "type": "string", "description": "One-line summary of what this bot is for." },
                    "instructions": { "type": "string", "description": "Standing system instructions / persona for this bot." },
                    "agent": { "type": "string", "description": "Agent backend id (e.g. 'codex', 'claude', 'antigravity'). Omit to auto-pick an available local agent." },
                    "model": { "type": "string", "description": "Optional model id." },
                    "access": access_enum,
                    "avatar": { "type": "string", "description": "Optional emoji or mascot avatar. Omit to auto-pick a mascot." }
                }
            },
        }),
        json!({
            "name": "update_bot",
            "description": "Edit an existing Codey bot's name, description, instructions, agent, model, access, or avatar.",
            "inputSchema": {
                "type": "object",
                "required": ["bot"],
                "properties": {
                    "bot": { "type": "string", "description": "Target bot's id or current name (see `list_peers`)." },
                    "name": { "type": "string", "description": "New display name." },
                    "description": { "type": "string", "description": "New one-line description." },
                    "instructions": { "type": "string", "description": "New standing instructions / persona." },
                    "agent": { "type": "string", "description": "New agent backend id." },
                    "model": { "type": "string", "description": "New model id." },
                    "access": access_enum,
                    "avatar": { "type": "string", "description": "New emoji or mascot avatar." }
                }
            },
        }),
        json!({
            "name": "delete_bot",
            "description": "Permanently delete a Codey bot by id or name. Only call when the user explicitly asks to delete a bot.",
            "inputSchema": {
                "type": "object",
                "required": ["bot"],
                "properties": {
                    "bot": { "type": "string", "description": "Target bot's id or name." }
                }
            },
        }),
        json!({
            "name": "list_groups",
            "description": "List all Codey bot group chats (id, name, description, members, lead, rules).",
            "annotations": { "readOnlyHint": true },
            "inputSchema": { "type": "object", "properties": {} },
        }),
        json!({
            "name": "create_group",
            "description": "Create a new multi-bot group chat with 2 to 6 bots.",
            "inputSchema": {
                "type": "object",
                "required": ["name", "bots"],
                "properties": {
                    "name": { "type": "string", "description": "Group chat name." },
                    "bots": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "List of 2–6 bot names or ids to include."
                    },
                    "description": { "type": "string", "description": "One-line summary of the group." },
                    "rules": { "type": "string", "description": "Optional group collaboration rules." },
                    "lead": { "type": "string", "description": "Optional lead bot name or id (defaults to the first bot)." }
                }
            },
        }),
        json!({
            "name": "add_bot_to_group",
            "description": "Add an existing bot into a group chat. If `group` is omitted while inside a group chat, adds the bot to the current group.",
            "inputSchema": {
                "type": "object",
                "required": ["bot"],
                "properties": {
                    "bot": { "type": "string", "description": "Bot name or id to add." },
                    "group": { "type": "string", "description": "Group name or id. Omit to target the current group chat." }
                }
            },
        }),
        json!({
            "name": "remove_bot_from_group",
            "description": "Remove a bot from a group chat (a group must keep at least 2 bots). Omit `group` to target the current group chat.",
            "inputSchema": {
                "type": "object",
                "required": ["bot"],
                "properties": {
                    "bot": { "type": "string", "description": "Bot name or id to remove." },
                    "group": { "type": "string", "description": "Group name or id. Omit to target the current group chat." }
                }
            },
        }),
        json!({
            "name": "update_group",
            "description": "Update a group chat's name, description, rules, or designated lead bot. Omit `group` to target the current group chat.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "group": { "type": "string", "description": "Group name or id. Omit to target the current group chat." },
                    "name": { "type": "string", "description": "New group name." },
                    "description": { "type": "string", "description": "New group description." },
                    "rules": { "type": "string", "description": "New group rules." },
                    "lead": { "type": "string", "description": "New lead bot name or id (must be a member of the group)." }
                }
            },
        }),
    ]
}

fn browser_tools() -> Vec<Value> {
    let device = json!({ "type": "string", "description": "Target device name; leave out for this machine." });
    vec![json!({
        "name": "codey_browser",
        "description": "Control a browser on this machine or a remote Codey device (uses the user's real Chrome via Codey Browser Extension when connected, or falls back to headless Chromium CDP). Returns numbered element snapshots [n] and inline screenshots.",
        "inputSchema": {
            "type": "object",
            "required": ["action"],
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["status", "tabs", "open", "navigate", "snapshot", "read", "click", "type", "key", "scroll", "select", "wait", "screenshot", "eval", "steps", "close", "stop", "install_host", "allow_site", "revoke_site"],
                    "description": "Browser operation to perform."
                },
                "device": device,
                "mode": { "type": "string", "enum": ["auto", "user", "headless"], "description": "Default 'auto' (user extension if connected, else headless Chromium)." },
                "tab_id": { "type": "integer", "description": "Target tab id from tabs/open." },
                "url": { "type": "string", "description": "URL for open/navigate, or origin for allow_site/revoke_site." },
                "element": { "type": "integer", "description": "Numbered element [n] from snapshot for click/type/select." },
                "x": { "type": "number", "description": "Pixel X coordinate for click." },
                "y": { "type": "number", "description": "Pixel Y coordinate for click." },
                "text": { "type": "string", "description": "Text to type, or text to wait for." },
                "key": { "type": "string", "description": "Key name for key action (e.g. 'Enter', 'Escape', 'Tab')." },
                "value": { "type": "string", "description": "Option value/label for select." },
                "direction": { "type": "string", "enum": ["up", "down"], "description": "Scroll direction." },
                "amount": { "type": "number", "description": "Scroll pixels." },
                "offset": { "type": "integer", "description": "Character offset for read." },
                "ms": { "type": "integer", "description": "Wait duration in milliseconds." },
                "expression": { "type": "string", "description": "JavaScript expression for eval (headless mode)." },
                "steps": { "type": "array", "items": { "type": "object" }, "description": "Batch steps for steps action." },
                "screenshot": { "type": "boolean", "description": "Attach an inline screenshot alongside the snapshot." },
                "clear": { "type": "boolean", "description": "Clear input field before typing." },
                "submit": { "type": "boolean", "description": "Press Enter after typing." },
                "extension_ids": { "type": "array", "items": { "type": "string" }, "description": "Extra Chrome extension IDs for install_host." }
            }
        }
    })]
}

fn computer_tools() -> Vec<Value> {
    let device = json!({ "type": "string", "description": "Target macOS device name; leave out for this machine." });
    vec![json!({
        "name": "codey_computer",
        "description": "macOS Computer Use: inspect running apps, read window accessibility trees [n] with inline screenshots, and click/type/key/scroll/drag/set_value/steps in apps (backed by agl __computer with per-app approvals).",
        "inputSchema": {
            "type": "object",
            "required": ["action"],
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["permissions", "apps", "state", "open", "click", "type", "key", "scroll", "drag", "set_value", "ax_action", "steps", "stop", "reset", "enable", "disable", "allow_app", "revoke_app"],
                    "description": "Computer Use operation to perform."
                },
                "device": device,
                "request": { "type": "boolean", "description": "For permissions: prompt macOS Accessibility / Screen Recording dialog." },
                "app": { "type": "string", "description": "Target app name or bundle_id (from apps)." },
                "window": { "description": "Optional window id or title." },
                "element": { "type": "integer", "description": "Element [n] from state." },
                "x": { "type": "number" },
                "y": { "type": "number" },
                "from_x": { "type": "number" },
                "from_y": { "type": "number" },
                "to_x": { "type": "number" },
                "to_y": { "type": "number" },
                "text": { "type": "string" },
                "key": { "type": "string" },
                "value": { "type": "string" },
                "ax_action": { "type": "string", "description": "Accessibility action name for ax_action." },
                "state_id": { "type": "string", "description": "State token from previous state/action for stale-state safety." },
                "direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
                "amount": { "type": "number" },
                "steps": { "type": "array", "items": { "type": "object" }, "description": "Batch steps for steps action (supports click, type, key, scroll, set_value, action, wait)." },
                "double": { "type": "boolean", "description": "Double-click (sets count=2)." },
                "count": { "type": "integer", "description": "Click count (1-3)." },
                "button": { "type": "string", "enum": ["left", "right", "middle"] },
                "foreground": { "type": "boolean" },
                "screenshot": { "type": "boolean", "description": "Set false to skip screenshot capture and return only the accessibility tree." },
                "clear": { "type": "boolean", "description": "Select all and clear existing text before typing." },
                "submit": { "type": "boolean" }
            }
        }
    })]
}

fn tools(opts: &Options) -> Value {
    if opts.tasks_only {
        let mut list = task_tools(false);
        if opts.with_peers {
            list.extend(peer_tools());
        }
        if opts.with_browser {
            list.extend(browser_tools());
        }
        if opts.with_computer {
            list.extend(computer_tools());
        }
        filter_read_only_tools(&mut list, opts);
        return Value::Array(list);
    }
    let device = json!({ "type": "string", "description": "The device to use, by name (see list_devices); leave out for this machine." });
    let thread = json!({ "type": "integer", "description": "The thread's id (see list_threads)." });
    let wait = json!({ "type": "boolean", "description": "Wait for the agent's reply (up to 10 minutes) and return it. Default true." });
    let mut all = vec![
        json!({
            "name": "list_devices",
            "description": "The user's devices Codey can run agents on, and whether each can be reached now.",
            "inputSchema": { "type": "object", "properties": {} },
        }),
        json!({
            "name": "list_threads",
            "description": "The threads on a device: id, title, project, agent, and state (running, queued, background, idle).",
            "inputSchema": { "type": "object", "properties": {
                "device": device,
                "all": { "type": "boolean", "description": "Include archived threads." },
            } },
        }),
        json!({
            "name": "start_thread",
            "description": "Start a thread: a coding agent on the device works on the prompt in the project folder.",
            "inputSchema": { "type": "object", "required": ["prompt"], "properties": {
                "prompt": { "type": "string" },
                "device": device,
                "project": { "type": "string", "description": "The folder it works in, on that device. Default: a folder of its own." },
                "agent": { "type": "string", "description": "claude, codex, … Default claude." },
                "model": { "type": "string" },
                "access": { "type": "string", "enum": ["full", "edit", "ask", "read_only"], "description": "What it may do without asking. Default full." },
                "wait": wait,
            } },
        }),
        json!({
            "name": "send_message",
            "description": "Send a message to a thread, queued behind its running turn if any.",
            "inputSchema": { "type": "object", "required": ["thread_id", "message"], "properties": {
                "thread_id": thread,
                "message": { "type": "string" },
                "device": device,
                "wait": wait,
            } },
        }),
        json!({
            "name": "get_thread",
            "description": "A thread's transcript and state.",
            "inputSchema": { "type": "object", "required": ["thread_id"], "properties": { "thread_id": thread, "device": device } },
        }),
        json!({
            "name": "wait_for_turn",
            "description": "Wait up to 10 minutes for a previously submitted turn, identified by the thread and turn IDs returned when wait was false.",
            "inputSchema": { "type":"object", "required":["thread_id","turn_id"], "properties":{
                "thread_id": thread,"turn_id":{"type":"string"},"device":device
            } },
        }),
        json!({
            "name": "stop_thread",
            "description": "Stop a thread's running turn.",
            "inputSchema": { "type": "object", "required": ["thread_id"], "properties": { "thread_id": thread, "device": device } },
        }),
        json!({
            "name": "list_workspaces",
            "description": "A device's workspaces and their project folders.",
            "inputSchema": { "type": "object", "properties": { "device": device } },
        }),
    ];
    all.extend(task_tools(true));
    all.extend(peer_tools());
    all.extend(browser_tools());
    all.extend(computer_tools());
    filter_read_only_tools(&mut all, opts);
    Value::Array(all)
}

/// Tools that only inspect state remain available to a read-only agent.
/// Mutating tools are filtered from discovery and rejected again in
/// `call_tool`, since MCP clients can call a name without listing it first.
fn read_only_tool(name: &str) -> bool {
    matches!(
        name,
        "list_devices"
            | "list_threads"
            | "get_thread"
            | "wait_for_turn"
            | "list_workspaces"
            | "list_scheduled_tasks"
            | "list_peers"
            | "list_groups"
    )
}

fn filter_read_only_tools(tools: &mut Vec<Value>, opts: &Options) {
    if opts.access.as_deref().is_some_and(crate::threads::access_is_read_only) {
        tools.retain(|tool| tool["name"].as_str().is_some_and(read_only_tool));
    }
}

fn mutating_tool(name: &str) -> bool {
    !read_only_tool(name)
}

/// Enforce the capability at the MCP boundary and against the thread stored
/// by the local service. The command-line access value controls discovery,
/// while the service-side lookup prevents a child process from claiming a
/// stronger mode than the thread actually has.
fn ensure_mutation_allowed(name: &str, device: Option<&str>, args: &Value, opts: &Options) -> Result<()> {
    if !mutating_tool(name) {
        return Ok(());
    }
    if opts.access.as_deref().is_some_and(crate::threads::access_is_read_only) {
        return Err(anyhow!("this MCP session is read only"));
    }
    let thread = opts
        .thread
        .or_else(|| args["thread_id"].as_u64())
        .or_else(|| args["thread"].as_u64());
    let Some(thread) = thread else {
        return Ok(());
    };
    let reply = crate::device_cli::call(device, "threads.access", json!({ "id": thread }))?;
    if reply["access"].as_str().is_some_and(crate::threads::access_is_read_only) {
        return Err(anyhow!("this thread is read only"));
    }
    Ok(())
}

fn extract_tool_output_with_images(mut value: Value) -> ToolOutput {
    let mut images = Vec::new();
    if let Some(obj) = value.as_object_mut()
        && let Some(arr) = obj.remove("images").and_then(|v| v.as_array().cloned())
    {
        for img in arr {
            let mime = img["mime_type"]
                .as_str()
                .or_else(|| img["mimeType"].as_str())
                .unwrap_or("image/png")
                .to_string();
            if let Some(data) = img["data"].as_str().filter(|s| !s.is_empty()) {
                images.push((mime, data.to_string()));
            }
        }
    }
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
    ToolOutput { text, images }
}

fn call_tool(name: &str, args: &Value, opts: &Options) -> Result<ToolOutput> {
    let device = if opts.tasks_only { None } else { args["device"].as_str().filter(|d| !d.is_empty()) };
    ensure_mutation_allowed(name, device, args, opts)?;
    match name {
        "codey_browser" if !opts.tasks_only || opts.with_browser => {
            let action = args["action"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("action is required"))?;
            let session = opts
                .thread
                .map(|t| format!("thread:{t}"))
                .unwrap_or_else(|| "mcp".to_string());
            let mode = args["mode"].as_str();
            let reply = match action {
                "status" => browser_cli::status(device)?,
                "stop" => browser_cli::stop(device, Some(&session))?,
                "install_host" => {
                    let ids: Vec<String> = args["extension_ids"]
                        .as_array()
                        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                        .unwrap_or_default();
                    browser_cli::install_host(device, ids)?
                }
                "allow_site" => {
                    let url = args["url"].as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| anyhow!("url is required"))?;
                    browser_cli::config(device, json!({ "allow_site": url }))?
                }
                "revoke_site" => {
                    let url = args["url"].as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| anyhow!("url is required"))?;
                    browser_cli::config(device, json!({ "revoke_site": url }))?
                }
                other => {
                    let mut p = args.as_object().cloned().unwrap_or_default();
                    p.remove("action");
                    p.remove("device");
                    p.remove("mode");
                    browser_cli::call_action(device, other, Value::Object(p), mode, Some(&session), true)?
                }
            };
            return Ok(extract_tool_output_with_images(reply));
        }
        "codey_computer" if !opts.tasks_only || opts.with_computer => {
            let action = args["action"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("action is required"))?;
            let session = opts
                .thread
                .map(|t| format!("thread:{t}"))
                .unwrap_or_else(|| "mcp".to_string());
            let reply = match action {
                "permissions" => computer_cli::permissions(device, args["request"].as_bool().unwrap_or(false))?,
                "stop" => computer_cli::stop(device, Some(&session))?,
                "reset" => computer_cli::reset(device, Some(&session))?,
                "enable" => computer_cli::config(device, json!({ "computer_use_enabled": true }))?,
                "disable" => computer_cli::config(device, json!({ "computer_use_enabled": false }))?,
                "allow_app" => {
                    let app = args["app"].as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| anyhow!("app is required"))?;
                    computer_cli::config(device, json!({ "allow_app": app }))?
                }
                "revoke_app" => {
                    let app = args["app"].as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| anyhow!("app is required"))?;
                    computer_cli::config(device, json!({ "revoke_app": app }))?
                }
                other => {
                    let mapped = if other == "ax_action" { "action" } else { other };
                    let mut p = args.as_object().cloned().unwrap_or_default();
                    p.remove("action");
                    p.remove("device");
                    if let Some(ax) = p.remove("ax_action") {
                        p.insert("action".into(), ax);
                    }
                    computer_cli::call_action(device, mapped, Value::Object(p), Some(&session), true)?
                }
            };
            return Ok(extract_tool_output_with_images(reply));
        }
        _ => {}
    }
    call_text_tool(name, device, args, opts).map(ToolOutput::text)
}

fn call_text_tool(name: &str, device: Option<&str>, args: &Value, opts: &Options) -> Result<String> {
    match name {
        "list_scheduled_tasks" => {
            let all = args["all"].as_bool().unwrap_or(false);
            let reply = task_cli::list(device, opts.thread, all)?;
            return Ok(serde_json::to_string_pretty(&reply)?);
        }
        "create_scheduled_task" => {
            let mut params = args.as_object().cloned().unwrap_or_default();
            params.remove("device");
            if let Some(tid) = opts.thread {
                params.entry("thread".to_string()).or_insert_with(|| json!(tid));
            }
            let reply = task_cli::create(device, Value::Object(params))?;
            return Ok(serde_json::to_string_pretty(&reply)?);
        }
        "update_scheduled_task" => {
            let mut params = args.as_object().cloned().unwrap_or_default();
            params.remove("device");
            if let Some(tid) = opts.thread {
                params.entry("thread".to_string()).or_insert_with(|| json!(tid));
            }
            let reply = task_cli::update(device, Value::Object(params))?;
            return Ok(serde_json::to_string_pretty(&reply)?);
        }
        "delete_scheduled_task" => {
            let id = args["id"]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| anyhow!("id is required"))?;
            let reply = task_cli::delete(device, id, opts.thread)?;
            return Ok(serde_json::to_string_pretty(&reply)?);
        }
        "list_peers" if !opts.tasks_only || opts.with_peers => {
            return list_peers_tool(device);
        }
        "ask_peer" if !opts.tasks_only || opts.with_peers => {
            return ask_peer_tool(device, args, opts);
        }
        "create_bot" if !opts.tasks_only || opts.with_peers => {
            return create_bot_tool(device, args);
        }
        "update_bot" if !opts.tasks_only || opts.with_peers => {
            return update_bot_tool(device, args);
        }
        "delete_bot" if !opts.tasks_only || opts.with_peers => {
            return delete_bot_tool(device, args);
        }
        "list_groups" if !opts.tasks_only || opts.with_peers => {
            return list_groups_tool(device);
        }
        "create_group" if !opts.tasks_only || opts.with_peers => {
            return create_group_tool(device, args);
        }
        "add_bot_to_group" if !opts.tasks_only || opts.with_peers => {
            return mutate_group_member_tool(device, args, opts.thread, true);
        }
        "remove_bot_from_group" if !opts.tasks_only || opts.with_peers => {
            return mutate_group_member_tool(device, args, opts.thread, false);
        }
        "update_group" if !opts.tasks_only || opts.with_peers => {
            return update_group_tool(device, args, opts.thread);
        }
        _ if opts.tasks_only => return Err(anyhow!("unknown tool {name}")),
        _ => {}
    }

    let id = || args["thread_id"].as_u64().ok_or_else(|| anyhow!("thread_id is required"));
    let wait = args["wait"].as_bool().unwrap_or(true);
    let follow = |id: u64, turn_id: &str| -> Result<String> {
        if !wait {
            return Ok(serde_json::to_string(&json!({"thread_id":id,"turn_id":turn_id}))?);
        }
        Ok(match thread_cli::wait_for(device, id, turn_id, Some(WAIT))? {
            Some(ended) => match ended.error {
                None => format!("Thread {id} replied:\n\n{}", ended.reply),
                Some(error) => format!("Thread {id} ended with an error: {error}\n\n{}", ended.reply),
            },
            None => format!("Thread {id} is still working; read it later with get_thread."),
        })
    };
    match name {
        "list_devices" => crate::device_cli::devices(),
        "list_threads" => Ok(serde_json::to_string_pretty(&thread_cli::list(device, args["all"].as_bool().unwrap_or(false))?)?),
        "list_workspaces" => Ok(serde_json::to_string_pretty(&crate::device_cli::call(device, "workspaces.list", json!({}))?)?),
        "start_thread" => {
            let prompt = args["prompt"].as_str().filter(|p| !p.trim().is_empty()).ok_or_else(|| anyhow!("prompt is required"))?;
            let text = |key: &str| args[key].as_str().filter(|v| !v.is_empty()).map(str::to_string);
            let start = Start {
                project: text("project").map(Into::into),
                agent: text("agent"),
                model: text("model"),
                access: text("access"),
            };
            let (id, turn_id) = thread_cli::start_thread(device, prompt, start)?;
            follow(id, &turn_id)
        }
        "send_message" => {
            let id = id()?;
            let message = args["message"].as_str().filter(|m| !m.trim().is_empty()).ok_or_else(|| anyhow!("message is required"))?;
            let turn_id = thread_cli::say(device, id, message)?;
            follow(id, &turn_id)
        }
        "get_thread" => {
            let update = thread_cli::fetch(device, id()?)?;
            let title = update.meta.as_ref().map(|m| m.title.clone()).unwrap_or_default();
            Ok(format!("# {title}\nstate: {}\n\n{}", thread_cli::state(&update.live), thread_cli::transcript(&update.items)))
        }
        "wait_for_turn" => {
            let id = id()?;
            let turn_id = args["turn_id"].as_str().ok_or_else(|| anyhow!("turn_id is required"))?;
            Ok(match thread_cli::wait_for(device, id, turn_id, Some(WAIT))? {
                Some(ended) => serde_json::to_string(&json!({"thread_id":id,"turn_id":turn_id,"reply":ended.reply,"error":ended.error}))?,
                None => format!("Thread {id} is still working."),
            })
        }
        "stop_thread" => {
            crate::device_cli::call(device, "threads.stop", json!({ "id": id()? }))?;
            Ok("Stopped.".into())
        }
        other => Err(anyhow!("unknown tool {other}")),
    }
}

pub fn list_peers_tool(device: Option<&str>) -> Result<String> {
    let mut peers: Vec<Value> = Vec::new();
    if let Ok(resp) = crate::device_cli::call(device, "bots.list", json!({}))
        && let Some(bots) = resp["bots"].as_array()
    {
        for bot in bots {
            peers.push(json!({
                "kind": "bot",
                "id": bot["id"],
                "name": bot["name"],
                "description": bot["description"],
                "agent": bot["agent"],
                "model": bot["model"],
            }));
        }
    }
    let cfg = agl::config::Config::load().unwrap_or_default();
    for def in agl::agents::registry(&cfg) {
        if codey_core::agl_bridge::is_hidden_builtin_agent(&def.id) {
            continue;
        }
        peers.push(json!({
            "kind": "agent",
            "id": def.id,
            "name": def.name,
            "description": format!("Local coding agent ({})", def.name),
        }));
    }
    Ok(serde_json::to_string_pretty(&json!({ "peers": peers }))?)
}

pub struct AskPeerRequest<'a> {
    pub device: Option<&'a str>,
    pub target: &'a str,
    pub query: &'a str,
    pub context: Option<&'a str>,
    pub project: Option<std::path::PathBuf>,
    pub wait: bool,
    pub source_thread: Option<u64>,
    pub from_agent: Option<&'a str>,
}

pub fn ask_peer_direct(req: AskPeerRequest<'_>) -> Result<String> {
    let AskPeerRequest {
        device,
        target,
        query,
        context,
        project,
        wait,
        source_thread,
        from_agent,
    } = req;
    let opts = Options {
        tasks_only: false,
        with_peers: true,
        with_browser: false,
        with_computer: false,
        thread: source_thread,
        access: None,
        from_agent: from_agent.map(str::to_string),
        depth: std::env::var("AGC_DELEGATION_DEPTH").ok().and_then(|v| v.parse().ok()).unwrap_or(0),
        call_chain: std::env::var("AGC_CALL_CHAIN")
            .ok()
            .map(|v| v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect())
            .unwrap_or_default(),
    };
    let mut args = json!({
        "target": target,
        "query": query,
        "wait": wait,
    });
    if let Some(ctx) = context {
        args["context"] = json!(ctx);
    }
    if let Some(proj) = project {
        args["project"] = json!(proj.to_string_lossy());
    }
    ensure_mutation_allowed("ask_peer", device, &args, &opts)?;
    ask_peer_tool(device, &args, &opts)
}

fn ask_peer_tool(device: Option<&str>, args: &Value, opts: &Options) -> Result<String> {
    let target = args["target"]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow!("target is required"))?;
    let query = args["query"]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow!("query is required"))?;
    let context = args["context"].as_str().map(str::trim).filter(|v| !v.is_empty());
    let wait = args["wait"].as_bool().unwrap_or(true);
    let project_override = args["project"].as_str().filter(|v| !v.trim().is_empty()).map(std::path::PathBuf::from);

    let from_agent = opts.from_agent.clone().unwrap_or_else(|| "agent".to_string());
    let clean_target = target.trim_start_matches('@');

    // Match against Codey bots first, then local built-in agl agents.
    let mut matched_bot_id: Option<String> = None;
    let mut matched_bot_avatar: Option<String> = None;
    let mut resolved_id = clean_target.to_string();
    let mut resolved_name = clean_target.to_string();
    let agent_id: Option<String>;
    let mut model: Option<String> = None;
    let mut access: Option<String> = None;
    let mut project = project_override;

    if let Ok(resp) = crate::device_cli::call(device, "bots.list", json!({}))
        && let Some(bots) = resp["bots"].as_array()
        && let Some(bot) = bots.iter().find(|b| {
            b["id"].as_str().is_some_and(|id| id == clean_target)
                || b["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(clean_target))
        })
    {
        if let Some(id) = bot["id"].as_str() {
            resolved_id = id.to_string();
            matched_bot_id = Some(id.to_string());
        }
        if let Some(name) = bot["name"].as_str() {
            resolved_name = name.to_string();
        }
        matched_bot_avatar = bot["avatar"].as_str().map(str::to_string);
        agent_id = bot["agent"].as_str().filter(|s| !s.is_empty()).map(str::to_string);
        model = bot["model"].as_str().filter(|s| !s.is_empty()).map(str::to_string);
        access = bot["access"].as_str().filter(|s| !s.is_empty()).map(str::to_string);
        if project.is_none() {
            project = bot["folder"].as_str().filter(|s| !s.is_empty()).map(std::path::PathBuf::from);
        }
    } else if let Some(def) = agl::agents::registry(&agl::config::Config::load().unwrap_or_default())
        .into_iter()
        .find(|d| d.id.eq_ignore_ascii_case(clean_target) || d.name.eq_ignore_ascii_case(clean_target))
    {
        resolved_id = def.id;
        resolved_name = def.name;
        agent_id = Some(resolved_id.clone());
    } else {
        agent_id = Some(clean_target.to_string());
    }

    // Enforce AGC cycle & depth protection before dispatching the peer message.
    let guard = agc_core::DirectGuard::default();
    let direct_req = agc_core::DirectRequest {
        from_agent: from_agent.clone(),
        to_agent: resolved_id.clone(),
        query: query.to_string(),
        context: context.map(str::to_string),
        room_id: opts.thread.map(|t| t.to_string()),
        depth: opts.depth,
        call_chain: opts.call_chain.clone(),
    };
    let (_next_depth, _next_chain) = guard.check(&direct_req, &resolved_id)?;

    let exchange_id = agc_core::new_id("dm");
    let record_exchange = |exchange: &crate::bots::PeerExchange| {
        if let Some(source_thread) = opts.thread {
            let _ = crate::device_cli::call(
                device,
                "bots.record_peer_exchange",
                json!({
                    "source_thread": source_thread,
                    "exchange": exchange,
                }),
            );
        }
    };

    // Prefer delivering directly into the target Bot's 1-on-1 chat so the exchange
    // is visible (with unread badge) on BOTH sides — just like DouChat.
    let (target_chat_id, wait_thread_id, turn_id) = if let Some(bot_id) = matched_bot_id.as_deref() {
        let resp = crate::device_cli::call(
            device,
            "bots.peer_message",
            json!({
                "bot_id": bot_id,
                "from_name": from_agent,
                "query": query,
                "context": context,
            }),
        )?;
        let chat_id = resp["chat_id"].as_u64().ok_or_else(|| anyhow!("bots.peer_message missing chat_id"))?;
        let member_thread_id = resp["member_thread_id"]
            .as_u64()
            .ok_or_else(|| anyhow!("bots.peer_message missing member_thread_id"))?;
        let turn_id = resp["turn_id"]
            .as_str()
            .ok_or_else(|| anyhow!("bots.peer_message missing turn_id"))?
            .to_string();
        if let Some(name) = resp["to_name"].as_str() {
            resolved_name = name.to_string();
        }
        if let Some(avatar) = resp["to_avatar"].as_str() {
            matched_bot_avatar = Some(avatar.to_string());
        }
        (Some(chat_id), member_thread_id, turn_id)
    } else {
        let preview: String = query.lines().next().unwrap_or(query).chars().take(64).collect();
        let prompt = format!(
            "[Peer: {from_agent} -> {resolved_name}] {preview}\n\n{}",
            agc_core::build_direct_prompt(&from_agent, &resolved_name, query, context, None)
        );
        let start = Start {
            project,
            agent: agent_id,
            model,
            access: access.or_else(|| Some("edit".to_string())),
        };
        let (id, turn_id) = thread_cli::start_thread(device, &prompt, start)?;
        (None, id, turn_id)
    };

    let mut exchange = crate::bots::PeerExchange {
        id: exchange_id,
        from_name: from_agent,
        to_bot_id: matched_bot_id,
        to_name: resolved_name.clone(),
        to_avatar: matched_bot_avatar,
        query: query.to_string(),
        reply: None,
        error: None,
        target_chat_id,
        at: crate::threads::now_secs(),
    };
    record_exchange(&exchange);

    if !wait {
        return Ok(serde_json::to_string(&json!({
            "target": resolved_name,
            "chat_id": target_chat_id,
            "thread_id": wait_thread_id,
            "turn_id": turn_id,
        }))?);
    }

    match thread_cli::wait_for(device, wait_thread_id, &turn_id, Some(WAIT))? {
        Some(ended) => {
            if let Some(error) = ended.error {
                exchange.error = Some(error.clone());
                if !ended.reply.trim().is_empty() {
                    exchange.reply = Some(ended.reply.clone());
                }
                record_exchange(&exchange);
                Ok(format!("Peer {resolved_name} failed: {error}\n\n{}", ended.reply))
            } else {
                exchange.reply = Some(ended.reply.clone());
                record_exchange(&exchange);
                Ok(format!("Peer {resolved_name} replied (and posted to their private chat):\n\n{}", ended.reply))
            }
        }
        None => Ok(format!("Peer {resolved_name} is still working; check their private chat or read thread {wait_thread_id} later.")),
    }
}

fn fetch_bots_and_groups(device: Option<&str>) -> Result<(Vec<crate::bots::Bot>, Vec<crate::bots::Group>)> {
    let resp = crate::device_cli::call(device, "bots.list", json!({}))?;
    let bots: Vec<crate::bots::Bot> = serde_json::from_value(resp["bots"].clone()).unwrap_or_default();
    let groups: Vec<crate::bots::Group> = serde_json::from_value(resp["groups"].clone()).unwrap_or_default();
    Ok((bots, groups))
}

fn find_bot_ref<'a>(bots: &'a [crate::bots::Bot], query: &str) -> Option<&'a crate::bots::Bot> {
    let q = query.trim().trim_start_matches('@');
    bots.iter()
        .find(|b| b.id == q || b.name.eq_ignore_ascii_case(q))
}

fn resolve_target_group(
    device: Option<&str>,
    groups: &[crate::bots::Group],
    query: Option<&str>,
    source_thread: Option<u64>,
) -> Result<crate::bots::Group> {
    if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
        return groups
            .iter()
            .find(|g| g.id == q || g.name.eq_ignore_ascii_case(q))
            .cloned()
            .ok_or_else(|| anyhow!("group not found: {q}"));
    }
    if let Some(tid) = source_thread {
        let resp = crate::device_cli::call(device, "groups.current", json!({ "thread": tid }))?;
        if let Ok(group) = serde_json::from_value::<crate::bots::Group>(resp["group"].clone()) {
            return Ok(group);
        }
    }
    Err(anyhow!("group is required when not running inside a group chat (use list_groups to see group names)"))
}

pub fn create_bot_tool(device: Option<&str>, args: &Value) -> Result<String> {
    let name = args["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("name is required"))?;
    let description = args["description"].as_str().unwrap_or("").trim().to_string();
    let instructions = args["instructions"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let agent = args["agent"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let model = args["model"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let access = args["access"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("edit")
        .to_string();
    let avatar = args["avatar"].as_str().unwrap_or("").trim().to_string();

    let profile = crate::desktop_core::BotProfile {
        name: name.to_string(),
        avatar,
        description,
        instructions,
        agent,
        model,
        effort: None,
        access: Some(access.clone()),
    };
    let resp = crate::device_cli::call(
        device,
        "bots.create",
        json!({
            "profile": profile,
            "preferred_agent": Value::Null,
            "access": access,
            "workspace": Value::Null,
        }),
    )?;
    Ok(serde_json::to_string_pretty(&resp)?)
}

pub fn update_bot_tool(device: Option<&str>, args: &Value) -> Result<String> {
    let query = args["bot"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("bot (name or id) is required"))?;
    let (bots, _) = fetch_bots_and_groups(device)?;
    let existing = find_bot_ref(&bots, query)
        .ok_or_else(|| anyhow!("bot not found: {query}"))?;

    let profile = crate::desktop_core::BotProfile {
        name: args["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| existing.name.clone()),
        avatar: args["avatar"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| existing.avatar.clone()),
        description: args["description"]
            .as_str()
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| existing.description.clone()),
        instructions: args["instructions"].as_str().map(|s| s.trim().to_string()),
        agent: args["agent"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        model: args["model"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        effort: None,
        access: args["access"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    };
    let resp = crate::device_cli::call(
        device,
        "bots.edit_profile",
        json!({
            "id": existing.id,
            "profile": profile,
        }),
    )?;
    Ok(serde_json::to_string_pretty(&resp)?)
}

pub fn delete_bot_tool(device: Option<&str>, args: &Value) -> Result<String> {
    let query = args["bot"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("bot (name or id) is required"))?;
    let (bots, _) = fetch_bots_and_groups(device)?;
    let existing = find_bot_ref(&bots, query)
        .ok_or_else(|| anyhow!("bot not found: {query}"))?;
    let resp = crate::device_cli::call(device, "bots.delete", json!({ "id": existing.id }))?;
    Ok(serde_json::to_string_pretty(&json!({
        "deleted": existing.name,
        "id": existing.id,
        "result": resp,
    }))?)
}

pub fn list_groups_tool(device: Option<&str>) -> Result<String> {
    let (bots, groups) = fetch_bots_and_groups(device)?;
    let views: Vec<Value> = groups
        .iter()
        .map(|g| {
            let members: Vec<Value> = g
                .bots
                .iter()
                .map(|bid| {
                    let name = bots.iter().find(|b| &b.id == bid).map(|b| b.name.as_str()).unwrap_or("(removed)");
                    json!({ "id": bid, "name": name })
                })
                .collect();
            let lead_name = g
                .lead_bot
                .as_deref()
                .and_then(|lid| bots.iter().find(|b| b.id == lid).map(|b| b.name.as_str()));
            json!({
                "id": g.id,
                "name": g.name,
                "description": g.description,
                "rules": g.rules,
                "lead_bot": g.lead_bot,
                "lead_name": lead_name,
                "members": members,
            })
        })
        .collect();
    Ok(serde_json::to_string_pretty(&json!({ "groups": views }))?)
}

pub fn create_group_tool(device: Option<&str>, args: &Value) -> Result<String> {
    let name = args["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("name is required"))?;
    let raw_bots = args["bots"]
        .as_array()
        .ok_or_else(|| anyhow!("bots array (2–6 bot names or ids) is required"))?;
    let (bots, _) = fetch_bots_and_groups(device)?;

    let mut bot_ids: Vec<String> = Vec::new();
    for item in raw_bots {
        let q = item.as_str().ok_or_else(|| anyhow!("each entry in bots must be a string"))?;
        let matched = find_bot_ref(&bots, q).ok_or_else(|| anyhow!("bot not found: {q}"))?;
        if !bot_ids.contains(&matched.id) {
            bot_ids.push(matched.id.clone());
        }
    }
    if !(crate::bots::GROUP_MIN..=crate::bots::GROUP_MAX).contains(&bot_ids.len()) {
        return Err(anyhow!(
            "a group needs {}–{} unique bots (got {})",
            crate::bots::GROUP_MIN,
            crate::bots::GROUP_MAX,
            bot_ids.len()
        ));
    }

    let mut group = crate::bots::Group::new(name.to_string(), bot_ids, None);
    if let Some(desc) = args["description"].as_str() {
        group.description = desc.trim().to_string();
    }
    if let Some(rules) = args["rules"].as_str() {
        group.rules = rules.trim().to_string();
    }
    if let Some(lead_q) = args["lead"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        let lead_bot = find_bot_ref(&bots, lead_q).ok_or_else(|| anyhow!("lead bot not found: {lead_q}"))?;
        if !group.bots.contains(&lead_bot.id) {
            return Err(anyhow!("lead bot '{}' must be a member of the group", lead_bot.name));
        }
        group.lead_bot = Some(lead_bot.id.clone());
    }

    let resp = crate::device_cli::call(
        device,
        "groups.save",
        json!({ "group": group, "workspace": Value::Null }),
    )?;
    Ok(serde_json::to_string_pretty(&resp)?)
}

pub fn mutate_group_member_tool(
    device: Option<&str>,
    args: &Value,
    source_thread: Option<u64>,
    add: bool,
) -> Result<String> {
    let bot_q = args["bot"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("bot (name or id) is required"))?;
    let group_q = args["group"].as_str();
    let (bots, groups) = fetch_bots_and_groups(device)?;
    let target_bot = find_bot_ref(&bots, bot_q).ok_or_else(|| anyhow!("bot not found: {bot_q}"))?;
    let mut group = resolve_target_group(device, &groups, group_q, source_thread)?;

    if add {
        if !group.bots.contains(&target_bot.id) {
            if group.bots.len() >= crate::bots::GROUP_MAX {
                return Err(anyhow!(
                    "group '{}' already has the maximum of {} bots",
                    group.name,
                    crate::bots::GROUP_MAX
                ));
            }
            group.bots.push(target_bot.id.clone());
        }
    } else {
        if !group.bots.contains(&target_bot.id) {
            return Err(anyhow!("bot '{}' is not in group '{}'", target_bot.name, group.name));
        }
        if group.bots.len() <= crate::bots::GROUP_MIN {
            return Err(anyhow!(
                "group '{}' must keep at least {} bots",
                group.name,
                crate::bots::GROUP_MIN
            ));
        }
        group.bots.retain(|id| id != &target_bot.id);
        if group.lead_bot.as_deref() == Some(target_bot.id.as_str()) {
            group.lead_bot = group.bots.first().cloned();
        }
    }

    let resp = crate::device_cli::call(
        device,
        "groups.save",
        json!({ "group": group, "workspace": Value::Null }),
    )?;
    Ok(serde_json::to_string_pretty(&json!({
        "action": if add { "added" } else { "removed" },
        "bot": target_bot.name,
        "group": resp["group"]["name"],
        "chat_id": resp["id"],
        "members": resp["group"]["bots"],
    }))?)
}

pub fn update_group_tool(
    device: Option<&str>,
    args: &Value,
    source_thread: Option<u64>,
) -> Result<String> {
    let group_q = args["group"].as_str();
    let (bots, groups) = fetch_bots_and_groups(device)?;
    let mut group = resolve_target_group(device, &groups, group_q, source_thread)?;

    if let Some(name) = args["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        group.name = name.to_string();
    }
    if let Some(desc) = args["description"].as_str() {
        group.description = desc.trim().to_string();
    }
    if let Some(rules) = args["rules"].as_str() {
        group.rules = rules.trim().to_string();
    }
    if let Some(lead_q) = args["lead"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        let lead_bot = find_bot_ref(&bots, lead_q).ok_or_else(|| anyhow!("lead bot not found: {lead_q}"))?;
        if !group.bots.contains(&lead_bot.id) {
            return Err(anyhow!("lead bot '{}' is not a member of group '{}'", lead_bot.name, group.name));
        }
        group.lead_bot = Some(lead_bot.id.clone());
    }

    let resp = crate::device_cli::call(
        device,
        "groups.save",
        json!({ "group": group, "workspace": Value::Null }),
    )?;
    Ok(serde_json::to_string_pretty(&resp)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mcp_options() {
        let args: Vec<String> = ["--tasks-only", "--with-peers", "--thread", "42", "--access", "read_only", "--from", "claude"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let parsed = parse_options(&args);
        assert!(parsed.tasks_only);
        assert!(parsed.with_peers);
        assert_eq!(parsed.thread, Some(42));
        assert_eq!(parsed.access.as_deref(), Some("read_only"));
        assert_eq!(parsed.from_agent.as_deref(), Some("claude"));

        let eq: Vec<String> = ["--thread=99"].into_iter().map(str::to_string).collect();
        let parsed_eq = parse_options(&eq);
        assert!(!parsed_eq.tasks_only);
        assert!(!parsed_eq.with_peers);
        assert_eq!(parsed_eq.thread, Some(99));
        assert_eq!(parsed_eq.access, None);
    }

    #[test]
    fn tasks_only_exposes_only_scheduled_task_tools() {
        let opts = Options { tasks_only: true, thread: Some(12), ..Default::default() };
        let list = answer("tools/list", &json!({}), &opts).unwrap();
        let names: Vec<&str> = list["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(names, vec![
            "list_scheduled_tasks",
            "create_scheduled_task",
            "update_scheduled_task",
            "delete_scheduled_task",
        ]);
        // Non-task tools are rejected in tasks-only mode.
        let reply = answer("tools/call", &json!({ "name": "start_thread", "arguments": {} }), &opts).unwrap();
        assert_eq!(reply["isError"], true);
    }

    #[test]
    fn tasks_only_with_peers_exposes_peer_delegation_tools() {
        let opts = Options {
            tasks_only: true,
            with_peers: true,
            thread: Some(12),
            from_agent: Some("claude".into()),
            ..Default::default()
        };
        let list = answer("tools/list", &json!({}), &opts).unwrap();
        let names: Vec<&str> = list["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(names.contains(&"list_peers"));
        assert!(names.contains(&"ask_peer"));
        assert!(names.contains(&"create_bot"));
        assert!(names.contains(&"update_bot"));
        assert!(names.contains(&"delete_bot"));
        assert!(names.contains(&"list_groups"));
        assert!(names.contains(&"create_group"));
        assert!(names.contains(&"add_bot_to_group"));
        assert!(names.contains(&"remove_bot_from_group"));
        assert!(names.contains(&"update_group"));
        assert!(names.contains(&"list_scheduled_tasks"));
        // Self-delegation is rejected by AGC DirectGuard.
        let self_call = answer(
            "tools/call",
            &json!({ "name": "ask_peer", "arguments": { "target": "claude", "query": "loop" } }),
            &opts,
        )
        .unwrap();
        assert_eq!(self_call["isError"], true);
    }

    #[test]
    fn read_only_sessions_only_discover_and_accept_read_tools() {
        let opts = Options {
            tasks_only: true,
            with_peers: true,
            thread: Some(12),
            access: Some("read_only".into()),
            ..Default::default()
        };
        let list = answer("tools/list", &json!({}), &opts).unwrap();
        let names: Vec<&str> = list["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(names, vec!["list_scheduled_tasks", "list_peers", "list_groups"]);

        let reply = answer(
            "tools/call",
            &json!({ "name": "ask_peer", "arguments": { "target": "claude", "query": "loop" } }),
            &opts,
        )
        .unwrap();
        assert_eq!(reply["isError"], true);
    }

    #[test]
    fn full_mcp_includes_both_thread_and_task_tools() {
        let opts = Options { tasks_only: false, thread: None, ..Default::default() };
        let list = answer("tools/list", &json!({}), &opts).unwrap();
        let names: Vec<&str> = list["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(names.contains(&"start_thread"));
        assert!(names.contains(&"create_scheduled_task"));
        assert!(names.contains(&"list_scheduled_tasks"));
        assert!(names.contains(&"update_scheduled_task"));
        assert!(names.contains(&"delete_scheduled_task"));
        assert!(names.contains(&"list_peers"));
        assert!(names.contains(&"ask_peer"));
    }

    #[test]
    fn builds_auto_inject_args_for_claude_and_codex() {
        let claude = build_session_extra_args(
            agl::agents::Protocol::Claude,
            "/Applications/Codey.app/Contents/MacOS/codey",
            Some("/tmp/home"),
            42,
            "edit",
            Some("claude"),
        );
        assert_eq!(claude[0], "--mcp-config");
        let cfg: Value = serde_json::from_str(&claude[1]).unwrap();
        assert_eq!(cfg["mcpServers"]["codey_tasks"]["command"], "/Applications/Codey.app/Contents/MacOS/codey");
        assert_eq!(
            cfg["mcpServers"]["codey_tasks"]["args"],
            json!(["mcp", "--tasks-only", "--with-peers", "--thread", "42", "--from", "claude", "--access", "edit"])
        );
        assert_eq!(cfg["mcpServers"]["codey_tasks"]["env"]["CODEY_HOME"], "/tmp/home");
        assert_eq!(&claude[2..], &["--allowedTools", "mcp__codey_tasks__*"]);

        let codex = build_session_extra_args(
            agl::agents::Protocol::Codex,
            "/Applications/Codey.app/Contents/MacOS/codey",
            Some("/tmp/home"),
            42,
            "full",
            Some("codex"),
        );
        assert_eq!(codex[0], "-c");
        assert_eq!(codex[1], r#"mcp_servers.codey_tasks.command="/Applications/Codey.app/Contents/MacOS/codey""#);
        assert_eq!(codex[2], "-c");
        assert_eq!(
            codex[3],
            r#"mcp_servers.codey_tasks.args=["mcp","--tasks-only","--with-peers","--thread","42","--from","codex","--access","full"]"#
        );
        assert_eq!(codex[4], "-c");
        assert_eq!(codex[5], r#"mcp_servers.codey_tasks.env.CODEY_HOME="/tmp/home""#);

        assert!(!supports_auto_inject(agl::agents::Protocol::Acp));
    }

    #[test]
    fn protocol_initialize_ping_unknown_and_full_read_only_guards() {
        let full_opts = Options::default();
        let init = answer("initialize", &json!({}), &full_opts).unwrap();
        assert_eq!(init["protocolVersion"], PROTOCOL);
        assert_eq!(init["serverInfo"]["name"], "codey");

        let scoped_opts = Options {
            tasks_only: true,
            with_peers: true,
            ..Default::default()
        };
        let scoped_init = answer("initialize", &json!({}), &scoped_opts).unwrap();
        assert_eq!(scoped_init["serverInfo"]["name"], "codey-tasks");

        assert_eq!(answer("ping", &json!({}), &full_opts).unwrap(), json!({}));
        assert!(answer("nonexistent/method", &json!({}), &full_opts).is_err());

        // Full mode in read_only hides all mutating tools and rejects direct calls to them.
        let ro_full = Options {
            access: Some("read_only".into()),
            ..Default::default()
        };
        let list = answer("tools/list", &json!({}), &ro_full).unwrap();
        let names: Vec<&str> = list["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for allowed in [
            "list_devices",
            "list_threads",
            "get_thread",
            "wait_for_turn",
            "list_workspaces",
            "list_scheduled_tasks",
            "list_peers",
            "list_groups",
        ] {
            assert!(names.contains(&allowed), "missing read-only tool {allowed}");
        }
        for forbidden in [
            "start_thread",
            "send_message",
            "stop_thread",
            "create_scheduled_task",
            "update_scheduled_task",
            "delete_scheduled_task",
            "ask_peer",
            "create_bot",
            "update_bot",
            "delete_bot",
            "create_group",
            "add_bot_to_group",
            "remove_bot_from_group",
            "update_group",
            "codey_browser",
            "codey_computer",
        ] {
            assert!(!names.contains(&forbidden), "mutating tool {forbidden} leaked in read_only");
            let reply = answer(
                "tools/call",
                &json!({ "name": forbidden, "arguments": {} }),
                &ro_full,
            )
            .unwrap();
            assert_eq!(reply["isError"], true, "{forbidden} must be rejected in read_only");
        }
    }

    #[test]
    fn tasks_only_flags_and_image_blocks_work_for_browser_and_computer() {
        let extracted = extract_tool_output_with_images(json!({
            "tab_id": 1,
            "images": [{ "mime_type": "image/jpeg", "data": "/9j/4AAQ" }]
        }));
        assert_eq!(extracted.images.len(), 1);
        assert_eq!(extracted.images[0].0, "image/jpeg");
        assert!(!extracted.text.contains("/9j/4AAQ"));
        let blocks = extracted.into_content();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["mimeType"], "image/jpeg");
        assert_eq!(blocks[1]["data"], "/9j/4AAQ");

        let args: Vec<String> = [
            "--tasks-only",
            "--with-peers",
            "--with-browser",
            "--with-computer",
            "--thread",
            "7",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let opts = parse_options(&args);
        assert!(opts.with_browser);
        assert!(opts.with_computer);
        let list = answer("tools/list", &json!({}), &opts).unwrap();
        let names: Vec<&str> = list["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(names.contains(&"codey_browser"));
        assert!(names.contains(&"codey_computer"));
    }
}
