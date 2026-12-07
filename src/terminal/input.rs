//! Terminal mouse selection, scrolling, keyboard/IME input handling, clipboard paste,
//! and VT keystroke byte encoding.

use super::*;

impl TerminalView {
    fn grid_point(&self, position: Point<Pixels>) -> (GridPoint, Side) {
        let local = position - self.bounds.origin;
        let x = f32::from(local.x).max(0.) / f32::from(self.size.cell_width);
        let row = (local.y.max(px(0.)) / self.size.cell_height) as usize;
        let col = (x as usize).min(self.size.columns.saturating_sub(1));
        let side = if x.fract() < 0.5 { Side::Left } else { Side::Right };
        let offset = self.term.lock().grid().display_offset() as i32;
        let line = row.min(self.size.lines.saturating_sub(1)) as i32 - offset;
        (GridPoint::new(Line(line), Column(col)), side)
    }

    pub(super) fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        let (point, side) = self.grid_point(event.position);
        let kind = match event.click_count {
            2 => SelectionType::Semantic,
            3 => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        self.term.lock().selection = Some(Selection::new(kind, point, side));
        self.selecting = true;
        cx.notify();
    }

    pub(super) fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selecting || event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let (point, side) = self.grid_point(event.position);
        if let Some(selection) = self.term.lock().selection.as_mut() {
            selection.update(point, side);
        }
        cx.notify();
    }

    pub(super) fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.selecting = false;
        let mut term = self.term.lock();
        if term.selection.as_ref().is_some_and(|s| s.is_empty()) {
            term.selection = None;
        }
        cx.notify();
    }

    pub(super) fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(self.size.cell_height);
        let lines = (delta.y / self.size.cell_height).round() as i32;
        if lines == 0 {
            return;
        }
        let mut term = self.term.lock();
        if term.mode().contains(TermMode::ALT_SCREEN) {
            // Full-screen programs like `less` scroll with the arrow keys.
            let key: &[u8] = if lines > 0 { b"\x1b[A" } else { b"\x1b[B" };
            let bytes = key.repeat(lines.unsigned_abs() as usize);
            drop(term);
            self.write(bytes);
        } else {
            term.scroll_display(Scroll::Delta(lines));
        }
        cx.notify();
    }

    pub(super) fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.marked_text.is_empty() && !event.keystroke.modifiers.platform {
            return;
        }
        let mode = *self.term.lock().mode();
        if let Some(bytes) = keystroke_to_bytes(&event.keystroke, mode) {
            self.input(bytes);
            cx.stop_propagation();
            cx.notify();
        }
    }

    pub(super) fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.term.lock().selection_to_string() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub(super) fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        self.paste_clipboard_item(&item, cx);
    }

    fn paste_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        let payload = if bracketed {
            format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', ""))
        } else {
            text.replace("\r\n", "\r").replace('\n', "\r")
        };
        self.input(payload.into_bytes());
    }

    fn paste_clipboard_item(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) {
        // Check for pasted images first (ignore any accompanying text flavor so
        // copying an image from Preview/WeChat/browsers does not paste a duplicate name).
        let images: Vec<Image> = item
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                ClipboardEntry::Image(img) => Some(img.clone()),
                _ => None,
            })
            .collect();
        if !images.is_empty() {
            let machine = self.machine.clone();
            cx.spawn(async move |this, cx| {
                let saved: Vec<PathBuf> = cx
                    .background_executor()
                    .spawn(async move {
                        images
                            .iter()
                            .filter_map(crate::threads::save_pasted_image)
                            .collect()
                    })
                    .await;
                if saved.is_empty() {
                    return;
                }
                deliver_pasted_paths(this, machine, saved, cx).await;
            })
            .detach();
            return;
        }

        // Next, files/images copied in Finder: deliver their full paths (uploading
        // them first if this terminal is on a remote device or SSH server).
        let external_paths: Vec<PathBuf> = item
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                ClipboardEntry::ExternalPaths(paths) => Some(paths.paths().iter().cloned()),
                _ => None,
            })
            .flatten()
            .collect();
        if !external_paths.is_empty() {
            self.paste_paths(external_paths, cx);
            return;
        }

        if let Some(text) = item.text() {
            self.paste_text(&text);
            cx.notify();
        }
    }

    fn paste_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let Some(machine) = self.machine.clone() else {
            let formatted = format_pasted_paths(&paths);
            self.paste_text(&formatted);
            cx.notify();
            return;
        };
        cx.spawn(async move |this, cx| {
            deliver_pasted_paths(this, Some(machine), paths, cx).await;
        })
        .detach();
    }

    pub(super) fn on_drop_paths(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        self.paste_paths(paths.paths().to_vec(), cx);
    }

    pub(super) fn cursor_grid_position(&self) -> (usize, usize) {
        let term = self.term.lock();
        let content = term.renderable_content();
        let offset = content.display_offset as i32;
        let row = (content.cursor.point.line.0 + offset)
            .clamp(0, self.size.lines.saturating_sub(1) as i32) as usize;
        let col = content.cursor.point.column.0.min(self.size.columns.saturating_sub(1));
        (row, col)
    }

    pub(super) fn clear(&mut self, _: &Clear, _: &mut Window, _: &mut Context<Self>) {
        // Form feed makes the shell redraw its prompt on a cleared screen.
        self.input(b"\x0c".as_slice());
    }

    pub(super) fn send_tab(&mut self, _: &SendTab, _: &mut Window, _: &mut Context<Self>) {
        self.input(b"\t".as_slice());
    }

    pub(super) fn send_shift_tab(&mut self, _: &SendShiftTab, _: &mut Window, _: &mut Context<Self>) {
        self.input(b"\x1b[Z".as_slice());
    }

    pub(super) fn visible_cells(&self, font: &Font, cx: &App) -> (Vec<VisibleCell>, Option<(usize, usize, CursorShape)>) {
        let term = self.term.lock();
        let content = term.renderable_content();
        let colors = content.colors;
        let offset = content.display_offset as i32;
        let selection = content.selection;
        let theme_fg = cx.theme().foreground;
        let selection_bg = cx.theme().selection;

        let mut cells = Vec::new();
        for indexed in content.display_iter {
            let row = indexed.point.line.0 + offset;
            if row < 0 || row as usize >= self.size.lines {
                continue;
            }
            let cell = indexed.cell;
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }

            let mut fg = resolve_color(cell.fg, colors, true);
            let mut bg = match cell.bg {
                AnsiColor::Named(NamedColor::Background) => None,
                color => Some(resolve_color(color, colors, false)),
            };
            if cell.flags.contains(Flags::INVERSE) {
                let old_bg = bg.unwrap_or_else(|| resolve_color(cell.bg, colors, false));
                bg = Some(fg);
                fg = old_bg;
            }
            if cell.flags.contains(Flags::DIM) {
                fg = fg.opacity(0.66);
            }
            if fg == rgb_to_hsla(default_rgb(NamedColor::Foreground as usize)) {
                fg = theme_fg;
            }
            if selection.is_some_and(|s| s.contains(indexed.point)) {
                bg = Some(selection_bg);
            }

            let mut run_font = font.clone();
            if cell.flags.contains(Flags::BOLD) {
                run_font.weight = FontWeight::BOLD;
            }
            if cell.flags.contains(Flags::ITALIC) {
                run_font.style = FontStyle::Italic;
            }
            let underline = cell
                .flags
                .intersects(Flags::ALL_UNDERLINES)
                .then(|| UnderlineStyle {
                    thickness: px(1.),
                    color: Some(fg),
                    wavy: cell.flags.contains(Flags::UNDERCURL),
                });

            let ch = if cell.flags.contains(Flags::HIDDEN) || cell.c == '\0' {
                ' '
            } else {
                cell.c
            };
            let strike = cell.flags.contains(Flags::STRIKEOUT);
            if ch == ' ' && bg.is_none() && underline.is_none() && !strike && cell.zerowidth().is_none() {
                continue;
            }
            let mut text = String::new();
            text.push(ch);
            if let Some(zerowidth) = cell.zerowidth() {
                text.extend(zerowidth);
            }
            let run = TextRun {
                len: text.len(),
                font: run_font,
                color: fg,
                background_color: bg,
                underline,
                strikethrough: strike.then(|| {
                    StrikethroughStyle {
                        thickness: px(1.),
                        color: Some(fg),
                    }
                }),
            };
            cells.push(VisibleCell {
                row: row as usize,
                column: indexed.point.column.0,
                width_in_cells: if cell.flags.contains(Flags::WIDE_CHAR) { 2. } else { 1. },
                text: text.into(),
                run,
            });
        }

        let cursor = (content.cursor.shape != CursorShape::Hidden && !self.exited)
            .then(|| {
                let row = content.cursor.point.line.0 + offset;
                (row >= 0 && (row as usize) < self.size.lines).then_some({
                    (row as usize, content.cursor.point.column.0, content.cursor.shape)
                })
            })
            .flatten();

        (cells, cursor)
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        adjusted_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let start = utf16_to_utf8_offset(&self.marked_text, range_utf16.start);
        let end = utf16_to_utf8_offset(&self.marked_text, range_utf16.end).max(start);
        adjusted_range.replace(
            utf8_to_utf16_offset(&self.marked_text, start)
                ..utf8_to_utf16_offset(&self.marked_text, end),
        );
        Some(self.marked_text[start..end].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let range = if self.marked_text.is_empty() {
            0..0
        } else {
            let len = self.marked_text.encode_utf16().count();
            self.marked_selected_range
                .clone()
                .map(|r| r.start.min(len)..r.end.min(len))
                .unwrap_or(len..len)
        };
        Some(UTF16Selection { range, reversed: false })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        (!self.marked_text.is_empty()).then(|| 0..self.marked_text.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.marked_text.is_empty() || self.marked_selected_range.is_some() {
            self.marked_text.clear();
            self.marked_selected_range = None;
            cx.notify();
        }
    }

    fn paste(&mut self, item: ClipboardItem, _window: &mut Window, cx: &mut Context<Self>) {
        self.paste_clipboard_item(&item, cx);
    }

    fn replace_text_in_range(
        &mut self,
        _range_utf16: Option<std::ops::Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text.clear();
        self.marked_selected_range = None;
        if !text.is_empty() {
            self.input(text.as_bytes().to_vec());
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
        new_selected_range: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = new_text.to_string();
        self.marked_selected_range = new_selected_range;
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: std::ops::Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (row, col) = self.cursor_grid_position();
        Some(Bounds::new(
            element_bounds.origin
                + point(
                    self.size.cell_width * col as f32,
                    self.size.cell_height * row as f32,
                ),
            size(self.size.cell_width, self.size.cell_height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

pub(super) fn utf16_to_utf8_offset(text: &str, offset_utf16: usize) -> usize {
    let mut utf16 = 0;
    for (idx, ch) in text.char_indices() {
        if utf16 >= offset_utf16 {
            return idx;
        }
        utf16 += ch.len_utf16();
    }
    text.len()
}

pub(super) fn utf8_to_utf16_offset(text: &str, offset_utf8: usize) -> usize {
    text[..offset_utf8.min(text.len())].encode_utf16().count()
}

pub(super) fn format_pasted_paths(paths: &[PathBuf]) -> String {
    let formatted: Vec<String> = paths
        .iter()
        .map(|path| {
            let raw = path.to_string_lossy();
            #[cfg(windows)]
            {
                if raw.contains(char::is_whitespace) {
                    format!("\"{raw}\"")
                } else {
                    raw.into_owned()
                }
            }
            #[cfg(not(windows))]
            {
                let mut out = String::with_capacity(raw.len());
                for ch in raw.chars() {
                    if matches!(
                        ch,
                        ' ' | '\t' | '\\' | '\'' | '"' | '(' | ')' | '[' | ']' | '&' | ';' | '$' | '`' | '|' | '<' | '>' | '*' | '?' | '!' | '#' | '~'
                    ) {
                        out.push('\\');
                    }
                    out.push(ch);
                }
                out
            }
        })
        .collect();
    format!("{} ", formatted.join(" "))
}

async fn upload_pasted_file(machine: &str, path: &std::path::Path) -> anyhow::Result<PathBuf> {
    use base64::Engine as _;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "paste.png".to_string());
    let read_path = path.to_path_buf();
    let bytes = tokio::task::spawn_blocking(move || std::fs::read(&read_path))
        .await
        .context("upload reader task panicked")?
        .with_context(|| path.display().to_string())?;
    let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let via_sync = crate::agl_bridge::backend_for(Some(machine), crate::sync::SERVICE)
        .call("files.put", serde_json::json!({ "name": name, "data": data }))
        .await;
    if let Ok(reply) = via_sync
        && let Some(remote) = reply["path"].as_str().filter(|p| !p.is_empty()) {
            return Ok(PathBuf::from(remote));
        }
    if crate::ssh::is_ssh(machine) {
        return crate::ssh::upload(machine, path).await;
    }
    anyhow::bail!("failed to upload pasted file to {machine}")
}

async fn deliver_pasted_paths(
    this: WeakEntity<TerminalView>,
    machine: Option<String>,
    local_paths: Vec<PathBuf>,
    cx: &mut AsyncApp,
) {
    let final_paths = match machine {
        None => local_paths,
        Some(machine) => {
            let uploaded: Vec<PathBuf> = crate::agl_bridge::spawn(async move {
                let mut out = Vec::with_capacity(local_paths.len());
                for path in &local_paths {
                    if let Ok(remote) = upload_pasted_file(&machine, path).await {
                        out.push(remote);
                    }
                }
                Ok(out)
            })
            .await
            .unwrap_or_default();
            if uploaded.is_empty() {
                return;
            }
            uploaded
        }
    };
    let formatted = format_pasted_paths(&final_paths);
    let _ = this.update(cx, |this, cx| {
        this.paste_text(&formatted);
        cx.notify();
    });
}

pub(super) fn keystroke_to_bytes(keystroke: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let mods = &keystroke.modifiers;
    if mods.platform || mods.function && keystroke.key.len() == 1 {
        // Leave cmd shortcuts to the app.
        return None;
    }
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    let modifier_param = 1
        + (mods.shift as u8)
        + (mods.alt as u8) * 2
        + (mods.control as u8) * 4;

    let csi = |final_byte: char, app: bool| -> Vec<u8> {
        if modifier_param > 1 {
            format!("\x1b[1;{modifier_param}{final_byte}").into_bytes()
        } else if app {
            format!("\x1bO{final_byte}").into_bytes()
        } else {
            format!("\x1b[{final_byte}").into_bytes()
        }
    };
    let tilde = |code: u8| -> Vec<u8> {
        if modifier_param > 1 {
            format!("\x1b[{code};{modifier_param}~").into_bytes()
        } else {
            format!("\x1b[{code}~").into_bytes()
        }
    };

    let bytes = match keystroke.key.as_str() {
        "enter" => {
            if mods.alt {
                b"\x1b\r".to_vec()
            } else {
                b"\r".to_vec()
            }
        }
        "backspace" => {
            if mods.control {
                b"\x08".to_vec()
            } else if mods.alt {
                b"\x1b\x7f".to_vec()
            } else {
                b"\x7f".to_vec()
            }
        }
        "tab" if mods.shift => b"\x1b[Z".to_vec(),
        "tab" => b"\t".to_vec(),
        "escape" => b"\x1b".to_vec(),
        "up" => csi('A', app_cursor),
        "down" => csi('B', app_cursor),
        "right" => csi('C', app_cursor),
        "left" => csi('D', app_cursor),
        "home" => csi('H', app_cursor),
        "end" => csi('F', app_cursor),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" => csi('P', true),
        "f2" => csi('Q', true),
        "f3" => csi('R', true),
        "f4" => csi('S', true),
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        "space" if mods.control => vec![0],
        key if mods.control => {
            let ch = key.chars().next()?;
            if key.chars().count() != 1 {
                return None;
            }
            let byte = match ch.to_ascii_lowercase() {
                c @ 'a'..='z' => c as u8 - b'a' + 1,
                '@' | '2' => 0,
                '[' | '3' => 0x1b,
                '\\' | '4' => 0x1c,
                ']' | '5' => 0x1d,
                '^' | '6' => 0x1e,
                '_' | '-' | '7' => 0x1f,
                '8' => 0x7f,
                _ => return None,
            };
            if mods.alt {
                vec![0x1b, byte]
            } else {
                vec![byte]
            }
        }
        key => {
            if mods.alt {
                // Treat option as meta, like most terminals configured for shells.
                let base = if key == "space" { " " } else { key };
                let mut bytes = vec![0x1b];
                bytes.extend_from_slice(base.as_bytes());
                bytes
            } else {
                // Plain printable keys go through GPUI's EntityInputHandler so
                // CJK IME composition, full-width punctuation, and dead keys work.
                return None;
            }
        }
    };
    Some(bytes)
}
