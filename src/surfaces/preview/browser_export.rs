//! Standalone HTML export for external browser previews, OS browser lookup, and CSV/TSV parsing.

use super::*;

pub(super) fn write_svg_preview_html(
    machine: Option<&str>,
    path: &Path,
    svg: &str,
    dark: bool,
) -> std::io::Result<PathBuf> {
    let bg = if dark { "#18181b" } else { "#f4f4f5" };
    let html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><style>\
         html,body{{margin:0;padding:24px;min-height:100vh;box-sizing:border-box;\
         display:flex;align-items:center;justify-content:center;background:{bg};}}\
         svg{{max-width:100%;max-height:calc(100vh - 48px);height:auto;}}\
         </style></head><body>{svg}</body></html>"
    );
    let out = cache_key(machine, path, "svg-preview.html");
    std::fs::write(&out, html.as_bytes())?;
    Ok(out)
}

pub(super) fn write_markdown_browser_html(path: &Path, text: &str, dark: bool) -> std::io::Result<PathBuf> {
    let body = markdown::to_html_with_options(text, &markdown::Options::gfm())
        .unwrap_or_else(|_| format!("<pre>{}</pre>", escape_html(text)));
    let title = escape_html(
        &path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Preview".to_string()),
    );
    let (bg, fg, muted, border, code_bg) = if dark {
        ("#141416", "#e4e4e7", "#a1a1aa", "#27272a", "#1f1f23")
    } else {
        ("#ffffff", "#18181b", "#71717a", "#e4e4e7", "#f4f4f5")
    };
    let html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title><style>\
         body{{margin:0;padding:40px 24px;background:{bg};color:{fg};font:15px/1.7 -apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif;}}\
         main{{max-width:780px;margin:0 auto;}}\
         h1,h2,h3,h4{{line-height:1.3;margin-top:1.5em;}}\
         a{{color:#6366f1;}}\
         pre{{background:{code_bg};border:1px solid {border};border-radius:8px;padding:14px;overflow-x:auto;}}\
         code{{background:{code_bg};padding:2px 5px;border-radius:4px;font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:0.9em;}}\
         pre code{{background:none;padding:0;}}\
         blockquote{{margin:1em 0;padding:0 1em;border-left:3px solid {border};color:{muted};}}\
         table{{border-collapse:collapse;width:100%;margin:1em 0;}}\
         th,td{{border:1px solid {border};padding:8px 12px;text-align:left;}}\
         th{{background:{code_bg};}}\
         img{{max-width:100%;border-radius:8px;}}\
         </style></head><body><main>{body}</main></body></html>"
    );
    let out = cache_key(None, path, "md-browser.html");
    std::fs::write(&out, html.as_bytes())?;
    Ok(out)
}

pub(super) fn write_csv_browser_html(path: &Path, rows: &[Vec<String>], dark: bool) -> std::io::Result<PathBuf> {
    let title = escape_html(
        &path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Table".to_string()),
    );
    let (bg, fg, border, head_bg, stripe) = if dark {
        ("#141416", "#e4e4e7", "#27272a", "#1f1f23", "#18181b")
    } else {
        ("#ffffff", "#18181b", "#e4e4e7", "#f4f4f5", "#fafafa")
    };
    let mut table = String::from("<table>");
    if let Some((header, body)) = rows.split_first() {
        table.push_str("<thead><tr>");
        for cell in header {
            table.push_str("<th>");
            table.push_str(&escape_html(cell));
            table.push_str("</th>");
        }
        table.push_str("</tr></thead><tbody>");
        for row in body {
            table.push_str("<tr>");
            for cell in row {
                table.push_str("<td>");
                table.push_str(&escape_html(cell));
                table.push_str("</td>");
            }
            table.push_str("</tr>");
        }
        table.push_str("</tbody>");
    }
    table.push_str("</table>");
    let html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title><style>\
         body{{margin:0;padding:24px;background:{bg};color:{fg};font:13px/1.5 -apple-system,BlinkMacSystemFont,sans-serif;}}\
         table{{border-collapse:collapse;width:100%;}}\
         th,td{{border:1px solid {border};padding:6px 10px;text-align:left;}}\
         th{{background:{head_bg};position:sticky;top:0;}}\
         tr:nth-child(even) td{{background:{stripe};}}\
         </style></head><body>{table}</body></html>"
    );
    let out = cache_key(None, path, "csv-browser.html");
    std::fs::write(&out, html.as_bytes())?;
    Ok(out)
}

pub(super) fn write_text_browser_html(path: &Path, text: &str, dark: bool) -> std::io::Result<PathBuf> {
    let title = escape_html(
        &path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Source".to_string()),
    );
    let (bg, fg) = if dark { ("#141416", "#e4e4e7") } else { ("#ffffff", "#18181b") };
    let escaped = escape_html(text);
    let html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title><style>\
         body{{margin:0;padding:24px;background:{bg};color:{fg};}}\
         pre{{margin:0;font:13px/1.6 ui-monospace,SFMono-Regular,Menlo,monospace;white-space:pre-wrap;word-break:break-word;}}\
         </style></head><body><pre>{escaped}</pre></body></html>"
    );
    let out = cache_key(None, path, "text-browser.html");
    std::fs::write(&out, html.as_bytes())?;
    Ok(out)
}

pub(super) fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Open a local file in the user's default web browser.
pub(super) fn open_path_in_browser(path: &Path, cx: &mut App) {
    let is_html = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"));
    if is_html {
        cx.open_with_system(path);
        return;
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(bundle_id) = default_macos_browser_bundle_id()
            && crate::command("open").args(["-b", bundle_id]).arg(path).spawn().is_ok() {
                return;
            }
        if let Ok(url) = url::Url::from_file_path(path) {
            cx.open_url(url.as_str());
            return;
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(url) = url::Url::from_file_path(path) {
            if let Some(exe) = default_windows_browser_exe() {
                if crate::command(exe).arg(url.as_str()).spawn().is_ok() {
                    return;
                }
            }
            cx.open_url(url.as_str());
            return;
        }
    }
    cx.open_with_system(path);
}

#[cfg(target_os = "windows")]
fn default_windows_browser_exe() -> Option<&'static PathBuf> {
    static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();
    EXE.get_or_init(|| {
        let user_choice = crate::command("reg")
            .args([
                "query",
                r"HKCU\Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice",
                "/v",
                "ProgId",
            ])
            .output()
            .ok()?;
        if !user_choice.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&user_choice.stdout);
        let prog_id = stdout
            .lines()
            .find_map(|line| {
                let parts: Vec<&str> = line.split_whitespace().collect();
                (parts.first() == Some(&"ProgId") && parts.len() >= 3).then(|| parts[2..].join(" "))
            })?;
        let key = format!(r"HKCR\{prog_id}\shell\open\command");
        let cmd = crate::command("reg").args(["query", &key, "/ve"]).output().ok()?;
        if !cmd.status.success() {
            return None;
        }
        let cmd_out = String::from_utf8_lossy(&cmd.stdout);
        let raw = cmd_out.lines().find_map(|line| {
            let (_, rest) = line.split_once("REG_SZ").or_else(|| line.split_once("REG_EXPAND_SZ"))?;
            Some(rest.trim())
        })?;
        let exe = if let Some(quoted) = raw.strip_prefix('"') {
            quoted.split('"').next()?
        } else {
            raw.split_whitespace().next()?
        };
        let path = PathBuf::from(exe);
        path.is_file().then_some(path)
    })
    .as_ref()
}

#[cfg(target_os = "macos")]
fn default_macos_browser_bundle_id() -> Option<&'static str> {
    static BUNDLE: OnceLock<Option<String>> = OnceLock::new();
    BUNDLE
        .get_or_init(|| {
            let plist = PathBuf::from(std::env::var_os("HOME")?)
                .join("Library/Preferences/com.apple.LaunchServices/com.apple.launchservices.secure.plist");
            let out = crate::command("plutil")
                .args(["-convert", "json", "-o", "-"])
                .arg(&plist)
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let json: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
            let handlers = json.get("LSHandlers")?.as_array()?;
            for scheme in ["https", "http"] {
                if let Some(bundle) = handlers.iter().find_map(|entry| {
                    let s = entry.get("LSHandlerURLScheme")?.as_str()?;
                    if !s.eq_ignore_ascii_case(scheme) {
                        return None;
                    }
                    entry
                        .get("LSHandlerRoleAll")
                        .or_else(|| entry.get("LSHandlerRoleViewer"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                }) {
                    return Some(bundle);
                }
            }
            Some("com.apple.Safari".to_string())
        })
        .as_deref()
}

/// Lightweight RFC-4180-style CSV/TSV parser bounded by `max_rows` and `max_cols`.
pub(crate) fn parse_delimited(text: &str, sep: u8, max_rows: usize, max_cols: usize) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let bytes = text.as_bytes();
    let mut i = 0;

    while i < bytes.len() && rows.len() < max_rows {
        let b = bytes[i];
        if in_quotes {
            if b == b'"' {
                if bytes.get(i + 1) == Some(&b'"') {
                    field.push('"');
                    i += 2;
                } else {
                    in_quotes = false;
                    i += 1;
                }
            } else {
                let ch = text[i..].chars().next().unwrap();
                field.push(ch);
                i += ch.len_utf8();
            }
        } else if b == b'"' && field.is_empty() {
            in_quotes = true;
            i += 1;
        } else if b == sep {
            if row.len() < max_cols {
                row.push(std::mem::take(&mut field));
            } else {
                field.clear();
            }
            i += 1;
        } else if b == b'\r' || b == b'\n' {
            if row.len() < max_cols {
                row.push(std::mem::take(&mut field));
            } else {
                field.clear();
            }
            if !(row.len() == 1 && row[0].is_empty()) {
                rows.push(std::mem::take(&mut row));
            } else {
                row.clear();
            }
            if b == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                i += 2;
            } else {
                i += 1;
            }
        } else {
            let ch = text[i..].chars().next().unwrap();
            field.push(ch);
            i += ch.len_utf8();
        }
    }

    if rows.len() < max_rows && (!field.is_empty() || !row.is_empty()) {
        if row.len() < max_cols {
            row.push(field);
        }
        rows.push(row);
    }
    rows
}
