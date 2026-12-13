//! Terminal mouse selection, scrolling, keyboard/IME input handling, clipboard paste,
//! and VT keystroke byte encoding.

use super::*;

impl TerminalView {
    fn viewport_cell(&self, position: Point<Pixels>) -> (usize, usize) {
        let local = position - self.bounds.origin;
        let cell_w = f32::from(self.size.cell_width).max(1.0);
        let cell_h = f32::from(self.size.cell_height).max(1.0);
        let col = ((f32::from(local.x).max(0.) / cell_w) as usize)
            .min(self.size.columns.saturating_sub(1));
        let row = ((f32::from(local.y).max(0.) / cell_h) as usize)
            .min(self.size.lines.saturating_sub(1));
        (col, row)
    }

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

    fn link_at_position(&self, position: Point<Pixels>) -> Option<TerminalLinkMatch> {
        if !self.bounds_measured || !self.bounds.contains(&position) {
            return None;
        }
        let (col, row) = self.viewport_cell(position);
        let term = self.term.lock();
        let offset = term.grid().display_offset() as i32;
        let point = GridPoint::new(Line(row as i32 - offset), Column(col));
        detect_link_in_term(&term, self.size, point)
    }

    pub(super) fn refresh_hovered_link_if_needed(&mut self) {
        if let Some(pos) = self.last_hover_position
            && (self.hovered_link.is_some() || self.link_modifier_down)
        {
            self.last_hover_cell = Some(self.viewport_cell(pos));
            self.hovered_link = self.link_at_position(pos);
        } else if self.last_hover_position.is_none() {
            self.last_hover_cell = None;
            self.hovered_link = None;
        }
    }

    fn update_hovered_link(&mut self, position: Point<Pixels>, modifiers: &Modifiers) -> bool {
        let mod_active = link_modifier_active(modifiers);
        let mod_changed = self.link_modifier_down != mod_active;
        self.link_modifier_down = mod_active;

        if !self.bounds_measured || !self.bounds.contains(&position) {
            let had_link = self.hovered_link.is_some();
            self.last_hover_position = None;
            self.last_hover_cell = None;
            self.hovered_link = None;
            return had_link || mod_changed;
        }

        self.last_hover_position = Some(position);
        let cell = self.viewport_cell(position);
        if self.last_hover_cell == Some(cell) {
            return mod_changed && self.hovered_link.is_some();
        }
        self.last_hover_cell = Some(cell);
        let next = self.link_at_position(position);
        let changed = self.hovered_link != next;
        self.hovered_link = next;
        changed || (mod_changed && self.hovered_link.is_some())
    }

    pub(super) fn on_hover(&mut self, hovered: &bool, _: &mut Window, cx: &mut Context<Self>) {
        if !hovered {
            let had = self.hovered_link.is_some();
            self.last_hover_position = None;
            self.last_hover_cell = None;
            self.hovered_link = None;
            if had {
                cx.notify();
            }
        }
    }

    pub(super) fn on_modifiers_changed(&mut self, event: &ModifiersChangedEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mod_active = link_modifier_active(&event.modifiers);
        if self.link_modifier_down != mod_active {
            self.link_modifier_down = mod_active;
            if let Some(pos) = self.last_hover_position {
                self.last_hover_cell = Some(self.viewport_cell(pos));
                self.hovered_link = self.link_at_position(pos);
            }
            if self.hovered_link.is_some() {
                cx.notify();
            }
        }
    }

    pub(super) fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.link_modifier_down = link_modifier_active(&event.modifiers);
        if event.button == MouseButton::Left
            && event.click_count == 1
            && self.link_modifier_down
            && let Some(link) = self.link_at_position(event.position)
        {
            self.focus_handle.focus(window, cx);
            self.hovered_link = Some(link.clone());
            self.pending_link_click = Some((link.url, event.position));
            self.selecting = false;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        self.pending_link_click = None;

        let mode = *self.term.lock().mode();
        if mode.intersects(TermMode::MOUSE_MODE) && !event.modifiers.shift {
            self.focus_handle.focus(window, cx);
            if let Some(btn) = mouse_button_code(event.button) {
                let cell = self.viewport_cell(event.position);
                if let Some(bytes) =
                    encode_mouse_report(mode, btn, cell.0, cell.1, true, &event.modifiers)
                {
                    self.term.lock().selection = None;
                    self.selecting = false;
                    self.mouse_reported_button = Some(event.button);
                    self.last_mouse_cell = Some(cell);
                    self.write(bytes);
                    cx.notify();
                }
            }
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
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
        if self.pending_link_click.is_some() {
            return;
        }
        if self.selecting {
            if event.pressed_button != Some(MouseButton::Left) {
                return;
            }
            let (point, side) = self.grid_point(event.position);
            if let Some(selection) = self.term.lock().selection.as_mut() {
                selection.update(point, side);
            }
            cx.notify();
            return;
        }

        if event.pressed_button.is_none() && self.update_hovered_link(event.position, &event.modifiers) {
            cx.notify();
        }

        let mode = *self.term.lock().mode();
        if !mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
            return;
        }
        if let Some(reported) = self.mouse_reported_button {
            if event.pressed_button == Some(reported)
                && let Some(btn) = mouse_button_code(reported)
            {
                let cell = self.viewport_cell(event.position);
                if self.last_mouse_cell != Some(cell) {
                    self.last_mouse_cell = Some(cell);
                    if let Some(bytes) = encode_mouse_report(
                        mode,
                        btn + 32,
                        cell.0,
                        cell.1,
                        true,
                        &event.modifiers,
                    ) {
                        self.write(bytes);
                    }
                }
            }
        } else if event.pressed_button.is_none()
            && mode.contains(TermMode::MOUSE_MOTION)
            && !event.modifiers.shift
            && self.bounds.contains(&event.position)
        {
            let cell = self.viewport_cell(event.position);
            if self.last_mouse_cell != Some(cell) {
                self.last_mouse_cell = Some(cell);
                if let Some(bytes) =
                    encode_mouse_report(mode, 35, cell.0, cell.1, true, &event.modifiers)
                {
                    self.write(bytes);
                }
            }
        }
    }

    pub(super) fn on_mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.button == MouseButton::Left
            && let Some((url, down_pos)) = self.pending_link_click.take()
        {
            let dx = f32::from(event.position.x - down_pos.x).abs();
            let dy = f32::from(event.position.y - down_pos.y).abs();
            let still_on_link = (dx <= 6.0 && dy <= 6.0)
                || self
                    .link_at_position(event.position)
                    .is_some_and(|link| link.url == url);
            if still_on_link {
                cx.emit(TerminalOpenUrl {
                    machine: self.machine.clone(),
                    url,
                });
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.selecting && event.button == MouseButton::Left {
            self.selecting = false;
            let mut term = self.term.lock();
            if term.selection.as_ref().is_some_and(|s| s.is_empty()) {
                term.selection = None;
            }
            cx.notify();
            return;
        }
        if self.mouse_reported_button == Some(event.button) {
            self.mouse_reported_button = None;
            self.last_mouse_cell = None;
            let mode = *self.term.lock().mode();
            if mode.intersects(TermMode::MOUSE_MODE)
                && let Some(btn) = mouse_button_code(event.button)
            {
                let cell = self.viewport_cell(event.position);
                if let Some(bytes) =
                    encode_mouse_report(mode, btn, cell.0, cell.1, false, &event.modifiers)
                {
                    self.write(bytes);
                }
            }
        }
    }

    pub(super) fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if event.touch_phase == TouchPhase::Started {
            self.scroll_remainder_x = 0.0;
            self.scroll_remainder_y = 0.0;
        }

        let (step_x, step_y) = match event.delta {
            ScrollDelta::Lines(delta) => (delta.x, delta.y),
            ScrollDelta::Pixels(delta) => {
                let cell_w = f32::from(self.size.cell_width).max(1.0);
                let cell_h = f32::from(self.size.cell_height).max(1.0);
                (f32::from(delta.x) / cell_w, f32::from(delta.y) / cell_h)
            }
        };

        // Keep vertical trackpad swipes from emitting accidental horizontal wheel events.
        let (cols, lines) = if step_y.abs() >= step_x.abs() {
            if step_y != 0.0 {
                self.scroll_remainder_x = 0.0;
            }
            (0, accumulate_scroll_steps(&mut self.scroll_remainder_y, step_y))
        } else {
            self.scroll_remainder_y = 0.0;
            (accumulate_scroll_steps(&mut self.scroll_remainder_x, step_x), 0)
        };

        if matches!(event.touch_phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            self.scroll_remainder_x = 0.0;
            self.scroll_remainder_y = 0.0;
        }

        if lines == 0 && cols == 0 {
            return;
        }

        let cell = self.viewport_cell(event.position);
        let mut term = self.term.lock();
        let mode = *term.mode();
        match resolve_scroll_action(mode, lines, cols, cell, &event.modifiers) {
            ScrollAction::Write(bytes) => {
                drop(term);
                self.write(bytes);
            }
            ScrollAction::DisplayDelta(delta) => {
                term.scroll_display(Scroll::Delta(delta));
                drop(term);
                self.last_hover_cell = None;
                self.refresh_hovered_link_if_needed();
                cx.notify();
            }
            ScrollAction::None => {}
        }
    }

    pub(super) fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.marked_text.is_empty() && !event.keystroke.modifiers.platform {
            return;
        }
        let mode = *self.term.lock().mode();
        let mods = &event.keystroke.modifiers;
        if !mode.contains(TermMode::ALT_SCREEN)
            && mods.shift
            && !mods.control
            && !mods.alt
            && !mods.platform
        {
            let scroll = match event.keystroke.key.as_str() {
                "pageup" => Some(Scroll::PageUp),
                "pagedown" => Some(Scroll::PageDown),
                "home" => Some(Scroll::Top),
                "end" => Some(Scroll::Bottom),
                _ => None,
            };
            if let Some(scroll) = scroll {
                self.term.lock().scroll_display(scroll);
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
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

    pub(super) fn visible_cells(
        &self,
        font: &Font,
        link_active: bool,
        cx: &App,
    ) -> (Vec<VisibleBgSpan>, Vec<VisibleSegment>, Option<(usize, usize, CursorShape)>) {
        let term = self.term.lock();
        let content = term.renderable_content();
        let colors = content.colors;
        let offset = content.display_offset as i32;
        let selection = content.selection;
        let theme_fg = cx.theme().foreground;
        let selection_bg = cx.theme().selection;
        let link_accent = cx.theme().primary;
        let hovered_link = self.hovered_link.as_ref();

        let font_bold = Font {
            weight: FontWeight::BOLD,
            ..font.clone()
        };
        let font_italic = Font {
            style: FontStyle::Italic,
            ..font.clone()
        };
        let font_bold_italic = Font {
            weight: FontWeight::BOLD,
            style: FontStyle::Italic,
            ..font.clone()
        };

        let mut bg_spans: Vec<VisibleBgSpan> = Vec::new();
        let mut segments: Vec<VisibleSegment> = Vec::with_capacity(self.size.lines.saturating_mul(2));

        // Open narrow-cell batch builder: collapses contiguous single-width cells
        // on the same row (bridging up to 4 spaces) into one `shape_line` call.
        let mut open_row: usize = usize::MAX;
        let mut open_start_col: usize = 0;
        let mut open_next_col: usize = 0;
        let mut pending_spaces: usize = 0;
        let mut open_text = String::new();
        let mut open_runs: SmallVec<[TextRun; 4]> = SmallVec::new();

        let flush_open = |segments: &mut Vec<VisibleSegment>,
                          open_row: &mut usize,
                          open_start_col: usize,
                          open_text: &mut String,
                          open_runs: &mut SmallVec<[TextRun; 4]>,
                          pending_spaces: &mut usize| {
            *pending_spaces = 0;
            if !open_text.is_empty() {
                segments.push(VisibleSegment {
                    row: *open_row,
                    start_col: open_start_col,
                    single_cell_width: None,
                    text: std::mem::take(open_text).into(),
                    runs: std::mem::take(open_runs),
                });
            }
            *open_row = usize::MAX;
        };

        let push_run = |runs: &mut SmallVec<[TextRun; 4]>,
                        len: usize,
                        run_font: &Font,
                        color: Hsla,
                        underline: Option<UnderlineStyle>,
                        strikethrough: Option<StrikethroughStyle>| {
            if let Some(last) = runs.last_mut()
                && last.color == color
                && last.font.weight == run_font.weight
                && last.font.style == run_font.style
                && last.underline == underline
                && last.strikethrough == strikethrough
            {
                last.len += len;
            } else {
                runs.push(TextRun {
                    len,
                    font: run_font.clone(),
                    color,
                    background_color: None,
                    underline,
                    strikethrough,
                });
            }
        };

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

            let row_u = row as usize;
            let col_u = indexed.point.column.0;
            let is_wide = cell.flags.contains(Flags::WIDE_CHAR);
            let width_in_cells = if is_wide { 2. } else { 1. };

            if let Some(background) = bg {
                if let Some(last) = bg_spans.last_mut()
                    && last.row == row_u
                    && last.color == background
                    && (last.start_col as f32 + last.width_in_cells - col_u as f32).abs() < 0.01
                {
                    last.width_in_cells += width_in_cells;
                } else {
                    bg_spans.push(VisibleBgSpan {
                        row: row_u,
                        start_col: col_u,
                        width_in_cells,
                        color: background,
                    });
                }
            }

            let hovered_link_cell = hovered_link.is_some_and(|link| link.contains_cell(row_u, col_u));
            let underline = if hovered_link_cell {
                Some(UnderlineStyle {
                    thickness: px(if link_active { 1.5 } else { 1.0 }),
                    color: Some(if link_active { link_accent } else { fg.opacity(0.85) }),
                    wavy: false,
                })
            } else {
                cell.flags
                    .intersects(Flags::ALL_UNDERLINES)
                    .then(|| UnderlineStyle {
                        thickness: px(1.),
                        color: Some(fg),
                        wavy: cell.flags.contains(Flags::UNDERCURL),
                    })
            };
            let strikethrough = cell.flags.contains(Flags::STRIKEOUT).then(|| StrikethroughStyle {
                thickness: px(1.),
                color: Some(fg),
            });
            let ch = if cell.flags.contains(Flags::HIDDEN) || cell.c == '\0' {
                ' '
            } else {
                cell.c
            };
            let zerowidth = cell.zerowidth();

            // Blank space without decorations: bridge short space runs (<= 4) inside
            // an open segment so words on the same line stay in one `shape_line` call.
            if ch == ' ' && underline.is_none() && strikethrough.is_none() && zerowidth.is_none() {
                if open_row == row_u && col_u == open_next_col + pending_spaces && pending_spaces < 4 {
                    pending_spaces += 1;
                } else if open_row != usize::MAX {
                    flush_open(
                        &mut segments,
                        &mut open_row,
                        open_start_col,
                        &mut open_text,
                        &mut open_runs,
                        &mut pending_spaces,
                    );
                }
                continue;
            }

            let bold = cell.flags.contains(Flags::BOLD);
            let italic = cell.flags.contains(Flags::ITALIC);
            let run_font = match (bold, italic) {
                (false, false) => font,
                (true, false) => &font_bold,
                (false, true) => &font_italic,
                (true, true) => &font_bold_italic,
            };

            // Wide characters (CJK/emoji), combining marks, or non-ASCII symbols outside
            // fixed-cell box/block/braille blocks paint centered in their exact cell box;
            // printable ASCII and box-drawing/braille runs batch into row segments.
            let batchable = !is_wide
                && zerowidth.is_none()
                && (ch.is_ascii()
                    || matches!(ch, '\u{2500}'..='\u{259F}' | '\u{2800}'..='\u{28FF}'));
            if !batchable {
                if open_row != usize::MAX {
                    flush_open(
                        &mut segments,
                        &mut open_row,
                        open_start_col,
                        &mut open_text,
                        &mut open_runs,
                        &mut pending_spaces,
                    );
                }
                let mut text = String::new();
                text.push(ch);
                if let Some(zw) = zerowidth {
                    text.extend(zw);
                }
                let mut runs = SmallVec::new();
                runs.push(TextRun {
                    len: text.len(),
                    font: run_font.clone(),
                    color: fg,
                    background_color: None,
                    underline,
                    strikethrough,
                });
                segments.push(VisibleSegment {
                    row: row_u,
                    start_col: col_u,
                    single_cell_width: Some(width_in_cells),
                    text: text.into(),
                    runs,
                });
                continue;
            }

            if open_row != row_u || col_u != open_next_col + pending_spaces {
                if open_row != usize::MAX {
                    flush_open(
                        &mut segments,
                        &mut open_row,
                        open_start_col,
                        &mut open_text,
                        &mut open_runs,
                        &mut pending_spaces,
                    );
                }
                open_row = row_u;
                open_start_col = col_u;
            } else if pending_spaces > 0 {
                for _ in 0..pending_spaces {
                    open_text.push(' ');
                }
                push_run(&mut open_runs, pending_spaces, font, theme_fg, None, None);
                pending_spaces = 0;
            }

            let start_len = open_text.len();
            open_text.push(ch);
            push_run(
                &mut open_runs,
                open_text.len() - start_len,
                run_font,
                fg,
                underline,
                strikethrough,
            );
            open_next_col = col_u + 1;
        }

        if open_row != usize::MAX {
            flush_open(
                &mut segments,
                &mut open_row,
                open_start_col,
                &mut open_text,
                &mut open_runs,
                &mut pending_spaces,
            );
        }

        let cursor = (content.cursor.shape != CursorShape::Hidden && !self.exited)
            .then(|| {
                let row = content.cursor.point.line.0 + offset;
                (row >= 0 && (row as usize) < self.size.lines).then_some({
                    (row as usize, content.cursor.point.column.0, content.cursor.shape)
                })
            })
            .flatten();

        (bg_spans, segments, cursor)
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

const MAX_SCROLL_EVENTS_PER_TICK: usize = 100;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ScrollAction {
    Write(Vec<u8>),
    DisplayDelta(i32),
    None,
}

fn mouse_button_code(button: MouseButton) -> Option<u8> {
    match button {
        MouseButton::Left => Some(0),
        MouseButton::Middle => Some(1),
        MouseButton::Right => Some(2),
        _ => None,
    }
}

fn mouse_modifier_bits(modifiers: &Modifiers) -> u8 {
    let mut bits = 0u8;
    if modifiers.shift {
        bits |= 4;
    }
    if modifiers.alt {
        bits |= 8;
    }
    if modifiers.control {
        bits |= 16;
    }
    bits
}

pub(super) fn encode_mouse_report(
    mode: TermMode,
    button: u8,
    col: usize,
    row: usize,
    pressed: bool,
    modifiers: &Modifiers,
) -> Option<Vec<u8>> {
    let mods = mouse_modifier_bits(modifiers);
    if mode.contains(TermMode::SGR_MOUSE) {
        let cb = button | mods;
        let cx = col + 1;
        let cy = row + 1;
        let suffix = if pressed { 'M' } else { 'm' };
        return Some(format!("\x1b[<{cb};{cx};{cy}{suffix}").into_bytes());
    }

    let cb = (if pressed { button } else { 3 }) | mods;

    if mode.contains(TermMode::UTF8_MOUSE) {
        if col >= 2015 || row >= 2015 {
            return None;
        }
        let mut out = Vec::with_capacity(9);
        out.extend_from_slice(b"\x1b[M");
        let push_utf8_coord = |out: &mut Vec<u8>, v: u32| {
            let ch = char::from_u32(v).unwrap_or(' ');
            let mut buf = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        };
        push_utf8_coord(&mut out, cb as u32 + 32);
        push_utf8_coord(&mut out, col as u32 + 33);
        push_utf8_coord(&mut out, row as u32 + 33);
        return Some(out);
    }

    if col >= 223 || row >= 223 {
        return None;
    }
    Some(vec![
        0x1b,
        b'[',
        b'M',
        cb.saturating_add(32),
        (col as u8) + 33,
        (row as u8) + 33,
    ])
}

pub(super) fn accumulate_scroll_steps(remainder: &mut f32, step: f32) -> i32 {
    if step == 0.0 || !step.is_finite() {
        return 0;
    }
    if *remainder != 0.0 && remainder.signum() != step.signum() {
        *remainder = 0.0;
    }
    *remainder += step;
    let whole = remainder.trunc() as i32;
    *remainder -= whole as f32;
    whole
}

pub(super) fn resolve_scroll_action(
    mode: TermMode,
    lines: i32,
    cols: i32,
    cell: (usize, usize),
    modifiers: &Modifiers,
) -> ScrollAction {
    // Programs that opted into mouse reporting (Codex, Claude Code fullscreen,
    // OpenCode, Gemini CLI, vim, tmux, etc.) expect mouse wheel events rather
    // than synthesized Up/Down arrows (which cycle prompt input history).
    if mode.intersects(TermMode::MOUSE_MODE) && !modifiers.shift {
        let (button, count) = if lines != 0 {
            (if lines > 0 { 64 } else { 65 }, lines.unsigned_abs() as usize)
        } else if cols != 0 {
            (if cols > 0 { 66 } else { 67 }, cols.unsigned_abs() as usize)
        } else {
            return ScrollAction::None;
        };
        if let Some(one) = encode_mouse_report(mode, button, cell.0, cell.1, true, modifiers) {
            let count = count.min(MAX_SCROLL_EVENTS_PER_TICK);
            let mut out = Vec::with_capacity(one.len() * count);
            for _ in 0..count {
                out.extend_from_slice(&one);
            }
            return ScrollAction::Write(out);
        }
        return ScrollAction::None;
    }

    if mode.contains(TermMode::ALT_SCREEN) {
        // Alternate scroll mode (DECSET 1007): translate wheel ticks into arrow
        // keys for pagers like `less` when mouse reporting is off.
        if mode.contains(TermMode::ALTERNATE_SCROLL) && !modifiers.shift && lines != 0 {
            let key: &[u8] = match (lines > 0, mode.contains(TermMode::APP_CURSOR)) {
                (true, true) => b"\x1bOA",
                (true, false) => b"\x1b[A",
                (false, true) => b"\x1bOB",
                (false, false) => b"\x1b[B",
            };
            let count = (lines.unsigned_abs() as usize).min(MAX_SCROLL_EVENTS_PER_TICK);
            return ScrollAction::Write(key.repeat(count));
        }
        return ScrollAction::None;
    }

    if lines != 0 {
        ScrollAction::DisplayDelta(lines)
    } else {
        ScrollAction::None
    }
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

const MAX_LINK_WRAP_LINES: usize = 8;

pub(super) fn link_modifier_active(modifiers: &Modifiers) -> bool {
    #[cfg(target_os = "macos")]
    {
        modifiers.platform && !modifiers.control && !modifiers.alt
    }
    #[cfg(not(target_os = "macos"))]
    {
        modifiers.control && !modifiers.platform && !modifiers.alt
    }
}

struct LogicalCell {
    byte_start: usize,
    byte_end: usize,
    grid_line: i32,
    col: usize,
    width: usize,
}

fn spans_from_cells(
    cells: &[LogicalCell],
    display_offset: i32,
    visible_lines: usize,
) -> Vec<(usize, usize, usize)> {
    let mut spans: Vec<(usize, usize, usize)> = Vec::new();
    for cell in cells {
        let row = cell.grid_line + display_offset;
        if row < 0 || row as usize >= visible_lines {
            continue;
        }
        let row_u = row as usize;
        let start = cell.col;
        let end = cell.col + cell.width;
        if let Some(last) = spans.last_mut()
            && last.0 == row_u
            && last.2 == start
        {
            last.2 = end;
        } else {
            spans.push((row_u, start, end));
        }
    }
    spans
}

fn validate_web_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    match parsed.host()? {
        url::Host::Domain(domain) => {
            if domain.is_empty() {
                return None;
            }
            if !domain.eq_ignore_ascii_case("localhost")
                && !domain.contains('.')
                && parsed.port().is_none()
            {
                return None;
            }
        }
        url::Host::Ipv4(_) | url::Host::Ipv6(_) => {}
    }
    Some(trimmed.to_string())
}

fn is_url_stop_char(ch: char) -> bool {
    ch.is_whitespace()
        || ch.is_control()
        || matches!(
            ch,
            '<' | '>' | '"' | '\'' | '`' | '{' | '}' | '|' | '\\' | '^'
                | '\u{3000}'..='\u{303F}'
                | '\u{FF00}'..='\u{FFEF}'
                | '\u{2500}'..='\u{259F}'
        )
}

fn trim_url_end(raw: &str) -> &str {
    let mut s = raw;
    loop {
        let Some(last) = s.chars().last() else {
            break;
        };
        let strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '`' | '>' => true,
            ')' => {
                let open = s.bytes().filter(|&b| b == b'(').count();
                let close = s.bytes().filter(|&b| b == b')').count();
                close > open
            }
            ']' => {
                let open = s.bytes().filter(|&b| b == b'[').count();
                let close = s.bytes().filter(|&b| b == b']').count();
                close > open
            }
            '}' => {
                let open = s.bytes().filter(|&b| b == b'{').count();
                let close = s.bytes().filter(|&b| b == b'}').count();
                close > open
            }
            _ => false,
        };
        if strip {
            s = &s[..s.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    s
}

pub(super) fn find_url_at_byte(text: &str, target_byte: usize) -> Option<(usize, usize, String)> {
    if target_byte >= text.len() {
        return None;
    }

    // Pass 1: explicit `http://` or `https://` URLs.
    let mut scan = 0usize;
    while scan < text.len() {
        let rest = &text[scan..];
        let Some(rel) = rest
            .as_bytes()
            .windows(7)
            .position(|w| w.eq_ignore_ascii_case(b"http://") || w.eq_ignore_ascii_case(b"https:/"))
        else {
            break;
        };
        let start = scan + rel;
        let tail = &text[start..];
        let scheme_len = if tail.len() >= 8 && tail.as_bytes()[..8].eq_ignore_ascii_case(b"https://") {
            8
        } else if tail.len() >= 7 && tail.as_bytes()[..7].eq_ignore_ascii_case(b"http://") {
            7
        } else {
            scan = start + 1;
            continue;
        };
        if start > 0 {
            let prev = text[..start].chars().last().unwrap_or(' ');
            if prev.is_ascii_alphanumeric() {
                scan = start + scheme_len;
                continue;
            }
        }
        let body_start = start + scheme_len;
        let mut end = text.len();
        for (offset, ch) in text[body_start..].char_indices() {
            if is_url_stop_char(ch) {
                end = body_start + offset;
                break;
            }
        }
        let candidate = trim_url_end(&text[start..end]);
        let trimmed_end = start + candidate.len();
        if trimmed_end > body_start
            && start <= target_byte
            && target_byte < trimmed_end
            && let Some(url) = validate_web_url(candidate)
        {
            return Some((start, trimmed_end, url));
        }
        scan = trimmed_end.max(body_start);
    }

    // Pass 2: scheme-less local dev-server URLs (`localhost:18955`, `127.0.0.1:3000/app`,
    // `0.0.0.0:8000`, `[::1]:5173`, `[::]:3000`).
    const LOCAL_PREFIXES: &[&str] = &["localhost:", "127.0.0.1:", "0.0.0.0:", "[::1]:", "[::]:"];
    for (idx, _) in text.char_indices() {
        let tail = &text[idx..];
        let Some(prefix_len) = LOCAL_PREFIXES.iter().find_map(|p| {
            (tail.len() > p.len() && tail.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes()))
                .then_some(p.len())
        }) else {
            continue;
        };
        if idx > 0 {
            let prev = text[..idx].chars().last().unwrap_or(' ');
            if prev.is_ascii_alphanumeric() || matches!(prev, '_' | '.' | '/' | '@' | ':') {
                continue;
            }
        }
        let after_colon = &tail[prefix_len..];
        let port_digits = after_colon
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if port_digits == 0 || port_digits > 5 {
            continue;
        }
        let Ok(port) = after_colon[..port_digits].parse::<u16>() else {
            continue;
        };
        if port == 0 {
            continue;
        }
        if let Some(next_ch) = after_colon[port_digits..].chars().next()
            && !is_url_stop_char(next_ch)
            && !matches!(
                next_ch,
                '/' | '?' | '#' | ')' | ']' | '}' | '.' | ',' | ';' | ':' | '!' | '\'' | '"'
            )
        {
            continue;
        }
        let mut end = idx + prefix_len + port_digits;
        if let Some(next_ch) = text[end..].chars().next()
            && matches!(next_ch, '/' | '?' | '#')
        {
            let path_start = end;
            end = text.len();
            for (offset, ch) in text[path_start..].char_indices() {
                if is_url_stop_char(ch) {
                    end = path_start + offset;
                    break;
                }
            }
        }
        let candidate = trim_url_end(&text[idx..end]);
        let trimmed_end = idx + candidate.len();
        if idx <= target_byte && target_byte < trimmed_end {
            let with_scheme = format!("http://{candidate}");
            if let Some(url) = validate_web_url(&with_scheme) {
                return Some((idx, trimmed_end, url));
            }
        }
    }

    None
}

pub(super) fn detect_link_in_term<T>(
    term: &Term<T>,
    size: TermSize,
    point: GridPoint,
) -> Option<TerminalLinkMatch> {
    let grid = term.grid();
    let columns = grid.columns();
    if columns == 0 || size.lines == 0 {
        return None;
    }
    let topmost = grid.topmost_line().0;
    let bottommost = grid.bottommost_line().0;
    if point.line.0 < topmost || point.line.0 > bottommost {
        return None;
    }
    let last_col = Column(columns - 1);
    let mut start_line = point.line.0;
    for _ in 0..MAX_LINK_WRAP_LINES {
        if start_line <= topmost {
            break;
        }
        if grid[Line(start_line - 1)][last_col]
            .flags
            .contains(Flags::WRAPLINE)
        {
            start_line -= 1;
        } else {
            break;
        }
    }
    let mut end_line = point.line.0;
    for _ in 0..MAX_LINK_WRAP_LINES {
        if end_line >= bottommost {
            break;
        }
        if grid[Line(end_line)][last_col]
            .flags
            .contains(Flags::WRAPLINE)
        {
            end_line += 1;
        } else {
            break;
        }
    }

    let mut text = String::with_capacity(((end_line - start_line + 1) as usize) * columns);
    let mut cells: Vec<LogicalCell> = Vec::with_capacity(((end_line - start_line + 1) as usize) * columns);
    let mut hovered_idx: Option<usize> = None;

    for line_idx in start_line..=end_line {
        let row = &grid[Line(line_idx)];
        for col in 0..columns {
            let cell = &row[Column(col)];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let width = if cell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
            let ch = if cell.flags.contains(Flags::HIDDEN) || cell.c == '\0' {
                ' '
            } else {
                cell.c
            };
            let byte_start = text.len();
            text.push(ch);
            let byte_end = text.len();
            if line_idx == point.line.0 && point.column.0 >= col && point.column.0 < col + width {
                hovered_idx = Some(cells.len());
            }
            cells.push(LogicalCell {
                byte_start,
                byte_end,
                grid_line: line_idx,
                col,
                width,
            });
        }
    }

    let hovered_idx = hovered_idx?;
    let display_offset = grid.display_offset() as i32;

    // Priority 1: explicit OSC 8 hyperlink attached to the hovered cell.
    let hovered_cell_info = &cells[hovered_idx];
    if let Some(hyperlink) = grid[Line(hovered_cell_info.grid_line)][Column(hovered_cell_info.col)].hyperlink()
        && let Some(url) = validate_web_url(hyperlink.uri())
    {
        let mut lo = hovered_idx;
        while lo > 0 {
            let prev = &cells[lo - 1];
            if grid[Line(prev.grid_line)][Column(prev.col)]
                .hyperlink()
                .is_some_and(|h| h == hyperlink)
            {
                lo -= 1;
            } else {
                break;
            }
        }
        let mut hi = hovered_idx + 1;
        while hi < cells.len() {
            let next = &cells[hi];
            if grid[Line(next.grid_line)][Column(next.col)]
                .hyperlink()
                .is_some_and(|h| h == hyperlink)
            {
                hi += 1;
            } else {
                break;
            }
        }
        let spans = spans_from_cells(&cells[lo..hi], display_offset, size.lines);
        if !spans.is_empty() {
            return Some(TerminalLinkMatch { url, spans });
        }
    }

    // Priority 2: URL text detected on the logical line.
    let target_byte = cells[hovered_idx].byte_start;
    let (url_start, url_end, url) = find_url_at_byte(&text, target_byte)?;
    let matched: Vec<LogicalCell> = cells
        .into_iter()
        .filter(|c| c.byte_start < url_end && c.byte_end > url_start)
        .collect();
    let spans = spans_from_cells(&matched, display_offset, size.lines);
    if spans.is_empty() {
        return None;
    }
    Some(TerminalLinkMatch { url, spans })
}
