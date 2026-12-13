//! Tool-call normalization and display description helpers.

use super::*;

pub(super) fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// Heuristic for raw shell commands placed directly in an ACP tool call title
/// (e.g. `rg -n "secondary" src/style.rs`) when structured input is absent.
pub fn looks_like_shell_command(text: &str) -> bool {
    let first_line = text.lines().next().unwrap_or("").trim();
    if first_line.is_empty() || !first_line.contains(char::is_whitespace) {
        return false;
    }
    let seg = first_line
        .split("&&")
        .next()
        .unwrap_or(first_line)
        .split(&['|', ';'][..])
        .next()
        .unwrap_or(first_line)
        .trim();
    let mut tokens = seg.split_whitespace();
    let mut cmd = tokens.next().unwrap_or("");
    while cmd.contains('=') && !cmd.starts_with('-') {
        cmd = tokens.next().unwrap_or("");
    }
    let bin = std::path::Path::new(cmd)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(cmd);
    matches!(
        bin,
        "rg" | "git" | "cargo" | "npm" | "npx" | "pnpm" | "yarn" | "bun"
            | "python" | "python3" | "pip" | "uv" | "node" | "deno" | "go"
            | "rustc" | "rustup" | "make" | "cmake" | "sh" | "bash" | "zsh"
            | "ls" | "cat" | "head" | "tail" | "wc" | "find" | "grep" | "egrep"
            | "sed" | "awk" | "cut" | "sort" | "uniq" | "tr" | "xargs" | "echo"
            | "printf" | "pwd" | "cd" | "mkdir" | "rm" | "cp" | "mv" | "touch"
            | "chmod" | "chown" | "ln" | "stat" | "file" | "which" | "env"
            | "ps" | "kill" | "lsof" | "curl" | "wget" | "ssh" | "scp" | "tar"
            | "zip" | "unzip" | "diff" | "patch" | "jq" | "sqlite3" | "xcrun"
            | "xcodebuild" | "swift" | "brew" | "docker" | "kubectl" | "gh"
            | "codey"
    )
}

/// A short title, detail and file path for a tool call from its name and input.
pub fn describe_tool(name: &str, input: &Value) -> (String, Option<String>, Option<PathBuf>) {
    if is_cua(name, input) {
        let code = input["code"].as_str().unwrap_or_default();
        let kind = if code.contains("Browser") || code.contains("browser") || code.contains("Tab") {
            "Browser"
        } else {
            "Computer"
        };
        let detail = str_field(input, "title")
            .map(String::from)
            .or_else(|| code.lines().next().map(String::from));
        return (kind.to_string(), detail, None);
    }
    let bare_name = name.rsplit("__").next().unwrap_or(name);
    if bare_name == "codey_browser" || bare_name.starts_with("browser_") {
        let action = str_field(input, "action")
            .unwrap_or_else(|| bare_name.strip_prefix("browser_").unwrap_or("browser"));
        let target = str_field(input, "url")
            .or_else(|| str_field(input, "text"))
            .or_else(|| str_field(input, "key"))
            .map(|s| format!("{action} {s}"))
            .unwrap_or_else(|| action.to_string());
        return ("Browser".to_string(), Some(target), None);
    }
    if bare_name == "codey_computer" || bare_name.starts_with("computer_") {
        let action = str_field(input, "action")
            .unwrap_or_else(|| bare_name.strip_prefix("computer_").unwrap_or("computer"));
        let target = str_field(input, "app")
            .map(|app| format!("{action} {app}"))
            .unwrap_or_else(|| action.to_string());
        return ("Computer".to_string(), Some(target), None);
    }
    let mut path = [
        "file_path",
        "path",
        "filePath",
        "Path",
        "absolute_path",
        "AbsolutePath",
        "notebook_path",
        "target_file",
        "TargetFile",
    ]
    .iter()
    .find_map(|key| str_field(input, key))
    .or_else(|| {
        input
            .get("locations")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|loc| str_field(loc, "path"))
    })
    .map(PathBuf::from);
    let mut detail = [
        "command",
        "cmd",
        "CommandLine",
        "Command",
        "pattern",
        "Pattern",
        "query",
        "Query",
        "url",
        "Url",
        "URL",
        "description",
        "Description",
        "prompt",
        "Prompt",
        "toolSummary",
    ]
    .iter()
    .find_map(|key| match input.get(*key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        // Codex sends commands as argv.
        Some(Value::Array(parts)) => {
            let joined = parts
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ");
            (!joined.trim().is_empty()).then_some(joined)
        }
        _ => None,
    })
    .map(|d| {
        d.strip_prefix("/bin/zsh -lc ")
            .or_else(|| d.strip_prefix("/bin/bash -lc "))
            .or_else(|| d.strip_prefix("bash -lc "))
            .or_else(|| d.strip_prefix("zsh -lc "))
            .unwrap_or(&d)
            .trim_matches(['\'', '"'])
            .to_string()
    })
    .or_else(|| path.as_ref().map(|p| p.display().to_string()));

    let has_command = ["command", "cmd", "CommandLine", "Command"]
        .iter()
        .any(|key| input.get(*key).is_some());
    let has_edit_input = [
        "Replacement",
        "Edits",
        "Content",
        "Target",
        "old_string",
        "new_string",
        "content",
        "changes",
        "Overwrite",
        "Append",
    ]
    .iter()
    .any(|key| input.get(*key).is_some());
    let acp_kind = str_field(input, "kind");

    // Antigravity and other ACP agents often put "File <path>" (or "Read/Edit/Write <path>")
    // directly into the tool title.
    if let Some(rest) = name.strip_prefix("File ").map(str::trim).filter(|s| !s.is_empty() && !s.contains('\n')) {
        if path.is_none() {
            path = Some(PathBuf::from(rest));
        }
        if detail.is_none() {
            detail = Some(rest.to_string());
        }
        let title = if has_edit_input || acp_kind == Some("edit") {
            "Edit"
        } else if path.as_deref().is_some_and(is_image_path) {
            "View image"
        } else {
            "Read"
        };
        return (title.to_string(), detail, path);
    }
    for prefix in ["Read ", "Edit ", "Write "] {
        if let Some(rest) = name.strip_prefix(prefix).map(str::trim).filter(|s| !s.is_empty() && !s.contains('\n')) {
            if path.is_none() {
                path = Some(PathBuf::from(rest));
            }
            if detail.is_none() {
                detail = Some(rest.to_string());
            }
            break;
        }
    }

    let lower = name.to_lowercase();
    let title = if lower.contains("bash")
        || lower.contains("shell")
        || lower.contains("command")
        || lower.contains("exec")
        || has_command
    {
        if detail.is_none() && !matches!(lower.as_str(), "bash" | "shell" | "command" | "exec" | "execute") {
            detail = Some(name.to_string());
        }
        "Run"
    } else if lower.contains("edit")
        || lower.contains("write")
        || lower.contains("replace")
        || lower.contains("patch")
        || lower.contains("file_change")
    {
        "Edit"
    } else if lower.contains("image_gen") || lower.contains("imagegen") {
        "Generate image"
    } else if lower.contains("imageview") || lower.contains("view_image") {
        "View image"
    } else if lower.contains("read") || lower == "view" {
        if path.as_deref().is_some_and(is_image_path) {
            "View image"
        } else {
            "Read"
        }
    } else if lower.contains("fetch") || lower.contains("web") {
        "Web"
    } else if lower.contains("grep") || lower.contains("glob") || lower.contains("search") {
        "Search"
    } else if lower.contains("todo") || lower.contains("update_steps") {
        "Update todos"
    } else if acp_kind == Some("execute") {
        if detail.is_none() && lower != "execute" {
            detail = Some(name.to_string());
        }
        "Run"
    } else if matches!(acp_kind, Some("edit" | "delete" | "move")) || (has_edit_input && path.is_some()) {
        "Edit"
    } else if acp_kind == Some("read") {
        if path.as_deref().is_some_and(is_image_path) {
            "View image"
        } else {
            "Read"
        }
    } else if acp_kind == Some("search") {
        "Search"
    } else if acp_kind == Some("fetch") {
        "Web"
    } else if detail.is_none() && looks_like_shell_command(name) {
        detail = Some(name.to_string());
        "Run"
    } else {
        name
    };
    (title.to_string(), detail, path)
}

