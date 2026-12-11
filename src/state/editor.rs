//! Multi-caret editor: rendering model, pointer selection, input and keybindings.

use super::*;
use crate::doc::{Kind, Part};
use crate::text_ops::{Edit, Sel};

impl State {
    // ------------------------------------------------------------------ selection helpers

    pub(crate) fn widget_sel(&self) -> Sel {
        self.active_tab().map(|t| t.doc.sel()).unwrap_or_default()
    }

    pub(crate) fn scroll_y(&self) -> f32 {
        self.groups[self.cur].scroll_y
    }

    pub(crate) fn set_scroll_y(&mut self, y: f32) {
        self.groups[self.cur].scroll_y = y;
        let app = self.ui();
        app.invoke_set_scroll(self.cur as i32, self.groups[self.cur].scroll_x, y);
    }

    pub(crate) fn active_doc(&self) -> Option<(usize, &crate::doc::Doc)> {
        let i = self.active?;
        Some((i, &self.tabs[i].doc))
    }

    /// Replace all selections with one (used by pointer and search reveals).
    /// Rebuild the visible lines, selection rectangles and carets of group `g`.
    pub(crate) fn refresh_editor_view(&mut self, g: usize) {
        let Some(i) = self.active_in(g) else {
            self.groups[g].hl.set_vec(Vec::new());
            self.groups[g].sel_m.set_vec(Vec::new());
            self.groups[g].caret_m.set_vec(Vec::new());
            self.groups[g].max_cols = 1;
            self.groups[g].line_count = 1;
            self.groups[g].show_caret_line = true;
            self.push_group(g);
            return;
        };
        let t = &self.tabs[i];
        if t.preview.is_some() || !t.doc.message.is_empty() {
            self.groups[g].hl.set_vec(Vec::new());
            self.groups[g].sel_m.set_vec(Vec::new());
            self.groups[g].caret_m.set_vec(Vec::new());
            self.groups[g].show_caret_line = false;
            self.push_group(g);
            return;
        }
        let d = &t.doc;
        let tab = d.tab_size;
        let text = d.text.as_str();
        let line_count = text.bytes().filter(|&b| b == b'\n').count() + 1;
        self.groups[g].line_count = line_count;
        let mut max_cols = 1;
        for line in text.split('\n') {
            max_cols = max_cols.max(ops::visual_width(line, tab));
        }
        self.groups[g].max_cols = max_cols;

        // visible lines with syntax colors, tabs expanded to cells
        let first = self.groups[g].view_first.saturating_sub(2);
        let last = self.groups[g].view_first + self.groups[g].view_rows + 2;
        let mut ls = ops::line_offset(text, first);
        let mut idx = ops::line_index(text, ls);
        let mut lines = Vec::new();
        while idx <= last && idx < line_count {
            let le = ops::line_end(text, ls);
            let runs = crate::syntax::line_runs(text, ls, le, &d.spans);
            let mut col = 0;
            let mut spans = Vec::new();
            for (t, c) in runs {
                let (s, next) = expand_tabs(t, tab, col);
                col = next;
                spans.push(HlSpan { text: s.into(), color: lang::color(c) });
            }
            lines.push(HlLine { line: idx as i32, spans: ModelRc::from(Rc::new(VecModel::from(spans))) });
            if le >= text.len() {
                break;
            }
            ls = le + 1;
            idx += 1;
        }
        self.groups[g].hl.set_vec(lines);

        // selections and carets
        let mut sels = Vec::new();
        let mut carets = Vec::new();
        let mut cursor_line = 0;
        let mut show_caret_line = true;
        let mut primary_col = 0;
        for (n, s) in d.sels.iter().enumerate() {
            let primary = n + 1 == d.sels.len();
            let (a, b) = (s.start(), s.end());
            let cur = s.cursor;
            let cl = ops::line_index(text, cur);
            let cls = ops::line_start(text, cur);
            let cc = ops::visual_width(&text[cls..cur], tab);
            carets.push(Caret { line: cl as i32, col: cc as i32 });
            if primary {
                cursor_line = cl;
                primary_col = cc;
            }
            if !s.is_empty() {
                show_caret_line = false;
                let sl = ops::line_index(text, a);
                let el = ops::line_index(text, b);
                for ln in sl..=el {
                    let ls = ops::line_offset(text, ln);
                    let le = ops::line_end(text, ls);
                    let from = if ln == sl { a } else { ls };
                    let to = if ln == el { b } else { le };
                    if from == to && ln != sl {
                        continue;
                    }
                    let c0 = ops::visual_width(&text[ls..from], tab);
                    let c1 = ops::visual_width(&text[ls..to], tab);
                    let width = if c1 > c0 { c1 - c0 } else { 1 };
                    sels.push(HlSel { line: ln as i32, col: c0 as i32, width: width as i32 });
                }
            }
        }
        self.groups[g].cursor_line = cursor_line;
        self.groups[g].show_caret_line = show_caret_line;
        self.groups[g].ime_line = cursor_line;
        self.groups[g].ime_col = primary_col;
        if self.groups[g].preedit.is_empty() {
            self.groups[g].preedit_line = cursor_line;
            self.groups[g].preedit_col = primary_col;
        }
        self.groups[g].sel_m.set_vec(sels);
        self.groups[g].caret_m.set_vec(carets);
        self.push_group(g);
    }

    pub(crate) fn refresh_carets(&mut self, g: usize) {
        self.refresh_editor_view(g);
        self.refresh_status();
    }

    /// Keep the primary caret visible after it moved.
    pub(crate) fn scroll_to_caret(&mut self) {
        let g = self.cur;
        let app = self.ui();
        let lh = app.invoke_editor_line_h(g as i32);
        let cw = app.invoke_editor_cell_w(g as i32);
        if lh <= 0.0 || cw <= 0.0 {
            return;
        }
        let Some((_, d)) = self.active_doc() else { return };
        if !d.message.is_empty() {
            return;
        }
        let sel = d.sel();
        let tab = d.tab_size;
        let line = ops::line_index(&d.text, sel.cursor);
        let ls = ops::line_start(&d.text, sel.cursor);
        let col = ops::visual_width(&d.text[ls..sel.cursor], tab);
        let gutter = self.groups[g].line_count.to_string().len().max(5) as f32 * cw + 34.0;
        let x = gutter + col as f32 * cw;
        let y = line as f32 * lh;
        let vw = app.invoke_editor_visible_width(g as i32);
        let vh = app.invoke_editor_visible_height(g as i32);
        let mut sx = self.groups[g].scroll_x;
        let mut sy = self.groups[g].scroll_y;
        if y + sy < 0.0 {
            sy = -y;
        } else if y + lh + sy > vh {
            sy = vh - y - lh;
        }
        if x + sx < gutter {
            sx = gutter - x + 20.0;
        } else if x + cw + sx > vw {
            sx = vw - x - cw - 20.0;
        }
        self.groups[g].scroll_x = sx;
        self.groups[g].scroll_y = sy;
        app.invoke_set_scroll(g as i32, sx, sy);
    }

    // ------------------------------------------------------------------ input

    pub(crate) fn editor_input(&mut self, text: &str) {
        let Some(i) = self.active else { return };
        if self.tabs[i].doc.read_only || text.is_empty() {
            return;
        }
        self.tabs[i].doc.insert_text(text);
        self.after_text_change();
        self.scroll_to_caret();
    }

    pub(crate) fn editor_preedit(&mut self, g: usize, text: &str) {
        self.groups[g].preedit = text.to_string();
        if text.is_empty() {
            if let Some(i) = self.active_in(g) {
                let d = &self.tabs[i].doc;
                let p = d.sel().cursor;
                self.groups[g].preedit_line = ops::line_index(&d.text, p);
                let ls = ops::line_start(&d.text, p);
                self.groups[g].preedit_col = ops::visual_width(&d.text[ls..p], d.tab_size);
            }
        }
        self.push_group(g);
    }

    pub(crate) fn editor_pointer(&mut self, g: usize, kind: i32, x: f32, y: f32, shift: bool, alt: bool, _ctrl: bool) {
        self.use_group(g);
        let app = self.ui();
        let lh = app.invoke_editor_line_h(g as i32);
        let cw = app.invoke_editor_cell_w(g as i32);
        if lh <= 0.0 || cw <= 0.0 {
            return;
        }
        let Some(i) = self.active else { return };
        if self.tabs[i].preview.is_some() || !self.tabs[i].doc.message.is_empty() {
            return;
        }
        let d = &self.tabs[i].doc;
        let line_count = self.groups[g].line_count.max(1);
        let line = ((y / lh).floor() as isize).clamp(0, line_count as isize - 1) as usize;
        let gutter = self.groups[g].line_count.to_string().len().max(5) as f32 * cw + 34.0;
        if x < gutter {
            if kind == 0 {
                self.gutter_clicked(line as i32, shift);
            }
            return;
        }
        let col = ((x - gutter) / cw).floor().max(0.0) as usize;
        let tab = d.tab_size;
        let ls = ops::line_offset(&d.text, line);
        let le = ops::line_end(&d.text, ls);
        let byte = ls + ops::offset_at_cell(&d.text[ls..le], col, tab);
        match kind {
            0 => {
                let mut sels = d.sels.clone();
                if alt {
                    sels.push(Sel::caret(byte));
                    self.drag_active = false;
                } else {
                    if shift {
                        let mut p = sels.last().copied().unwrap_or_default();
                        p.cursor = byte;
                        *sels.last_mut().unwrap() = p;
                    } else {
                        sels = vec![Sel::caret(byte)];
                    }
                    self.drag_active = true;
                    self.drag_anchor = byte;
                    self.drag_sels = sels.clone();
                }
                self.tabs[i].doc.set_sels(sels);
            }
            1 => {
                if !self.drag_active {
                    return;
                }
                let mut sels = self.drag_sels.clone();
                if let Some(last) = sels.last_mut() {
                    *last = Sel::new(self.drag_anchor, byte);
                }
                self.tabs[i].doc.set_sels(sels);
            }
            2 => self.drag_active = false,
            3 => {
                let (a, b) = ops::word_at(&d.text, byte);
                if a < b {
                    let mut sels = d.sels.clone();
                    if let Some(last) = sels.last_mut() {
                        *last = Sel::new(a, b);
                    } else {
                        sels.push(Sel::new(a, b));
                    }
                    self.tabs[i].doc.set_sels(sels);
                }
            }
            _ => {}
        }
        self.refresh_carets(g);
        self.scroll_to_caret();
        self.refresh_status();
    }

    // ------------------------------------------------------------------ edits

    pub(crate) fn apply_multi_edits(&mut self, edits: Vec<Edit>) {
        let Some(i) = self.active else { return };
        let (parts, after) = ops::edits_to_parts(&self.tabs[i].doc.text, &edits);
        let parts = parts.into_iter().map(|(s, r, ins)| Part::new(s, r, ins)).collect();
        self.tabs[i].doc.apply_multi(parts, after, Kind::Other, false);
        self.after_text_change();
        self.scroll_to_caret();
    }

    pub(crate) fn delete_at_carets(&mut self, forward: bool) {
        let Some(i) = self.active else { return };
        let d = &self.tabs[i].doc;
        let mut edits = Vec::new();
        for s in &d.sels {
            if !s.is_empty() {
                edits.push(Edit { start: s.start(), end: s.end(), insert: String::new(), sel: Sel::caret(s.start()) });
                continue;
            }
            let p = s.cursor;
            if forward {
                if let Some(c) = d.text[p..].chars().next() {
                    edits.push(Edit { start: p, end: p + c.len_utf8(), insert: String::new(), sel: Sel::caret(p) });
                }
            } else if let Some(c) = d.text[..p].chars().next_back() {
                edits.push(Edit { start: p - c.len_utf8(), end: p, insert: String::new(), sel: Sel::caret(p - c.len_utf8()) });
            }
        }
        if !edits.is_empty() {
            self.apply_multi_edits(edits);
        }
    }

    pub(crate) fn add_caret_vertical(&mut self, up: bool) {
        let Some(i) = self.active else { return };
        let d = &self.tabs[i].doc;
        let sel = d.sel();
        let tab = d.tab_size;
        let line = ops::line_index(&d.text, sel.cursor);
        let target = if up { line.checked_sub(1) } else if line + 1 < self.groups[self.cur].line_count { Some(line + 1) } else { None };
        let Some(target) = target else { return };
        let ls = ops::line_start(&d.text, sel.cursor);
        let col = ops::visual_width(&d.text[ls..sel.cursor], tab);
        let tls = ops::line_offset(&d.text, target);
        let tle = ops::line_end(&d.text, tls);
        let byte = tls + ops::offset_at_cell(&d.text[tls..tle], col, tab);
        let mut sels = d.sels.clone();
        sels.push(Sel::caret(byte));
        self.tabs[i].doc.set_sels(sels);
        self.refresh_carets(self.cur);
        self.scroll_to_caret();
    }

    pub(crate) fn add_next_occurrence(&mut self, all: bool) {
        let Some(i) = self.active else { return };
        let d = &self.tabs[i].doc;
        let text = &d.text;
        if all {
            let sel = d.sel();
            let needle = if sel.is_empty() {
                let (a, b) = ops::word_at(text, sel.cursor);
                if a == b {
                    return;
                }
                text[a..b].to_string()
            } else {
                text[sel.start()..sel.end()].to_string()
            };
            let sels: Vec<Sel> = ops::find_all(text, &needle, true, false, 100_000)
                .into_iter()
                .map(|(a, b)| Sel::new(a, b))
                .collect();
            if !sels.is_empty() {
                self.tabs[i].doc.set_sels(sels);
            }
        } else if d.sels.iter().any(|s| !s.is_empty()) {
            let sel = d.sel();
            let needle = text[sel.start()..sel.end()].to_string();
            if !needle.is_empty() {
                let matches = ops::find_all(text, &needle, true, false, 100_000);
                let next = matches.iter().find(|m| m.0 >= sel.end()).or(matches.first()).copied();
                if let Some((a, b)) = next {
                    if !d.sels.iter().any(|s| s.start() == a && s.end() == b) {
                        let mut sels = d.sels.clone();
                        sels.push(Sel::new(a, b));
                        self.tabs[i].doc.set_sels(sels);
                    }
                }
            }
        } else {
            // first Ctrl+D: select the word at each caret
            let mut sels = Vec::new();
            for s in &d.sels {
                let (a, b) = ops::word_at(text, s.cursor);
                if a < b {
                    sels.push(Sel::new(a, b));
                } else {
                    sels.push(*s);
                }
            }
            self.tabs[i].doc.set_sels(sels);
        }
        self.refresh_carets(self.cur);
        self.scroll_to_caret();
    }

    // ------------------------------------------------------------------ keys

    pub(crate) fn editor_key_multi(&mut self, text: &str, ctrl: bool, shift: bool, alt: bool) -> bool {
        let Some(i) = self.active else { return false };
        if self.tabs[i].preview.is_some() {
            return false;
        }
        let ro = self.tabs[i].doc.read_only;
        let text: &str = &shortcut_key(text, ctrl, alt);
        let lower = text.to_lowercase();
        let k = lower.as_str();
        let is = |key: slint::platform::Key| is_key(text, key);
        use slint::platform::Key;

        // copy / cut / paste / select all
        if ctrl && !alt && (k == "c" || k == "x") {
            self.copy_or_cut(k == "x");
            return true;
        }
        if ctrl && !alt && k == "v" {
            if !ro {
                self.ui().invoke_editor_paste(self.g());
            }
            return true;
        }
        if ctrl && !alt && k == "a" {
            if let Some(i) = self.active {
                let len = self.tabs[i].doc.text.len();
                self.tabs[i].doc.set_sels(vec![Sel::new(0, len)]);
                self.refresh_carets(self.cur);
            }
            return true;
        }
        if ctrl && !alt && k == "z" && !shift {
            self.undo();
            return true;
        }
        if ctrl && !alt && (k == "y" || (k == "z" && shift)) {
            self.redo();
            return true;
        }
        if !ctrl && !alt && is(Key::Escape) {
            if let Some(i) = self.active {
                let p = self.tabs[i].doc.sel().cursor;
                self.tabs[i].doc.set_sels(vec![Sel::caret(p)]);
                self.refresh_carets(self.cur);
                self.refresh_status();
            }
            return false; // let find/close handlers see Escape too
        }
        if is(Key::Backspace) && !ctrl && !alt && !shift {
            if !ro {
                self.delete_at_carets(false);
            }
            return true;
        }
        if is(Key::Delete) && !ctrl && !alt && !shift {
            if !ro {
                self.delete_at_carets(true);
            }
            return true;
        }
        if is(Key::Return) {
            if ro {
                return true;
            }
            let d = &self.tabs[i].doc;
            let unit = d.indent_unit();
            let edits: Vec<Edit> = d
                .sels
                .iter()
                .map(|s| match (ctrl, shift) {
                    (true, false) => ops::insert_line(&d.text, *s, false),
                    (true, true) => ops::insert_line(&d.text, *s, true),
                    _ if !alt => ops::newline(&d.text, *s, &unit),
                    _ => Edit { start: s.cursor, end: s.cursor, insert: String::new(), sel: *s },
                })
                .collect();
            self.apply_multi_edits(edits);
            return true;
        }
        if (is(Key::Tab) || is(Key::Backtab)) && !ctrl {
            if ro {
                return true;
            }
            let d = &self.tabs[i].doc;
            let back = is(Key::Backtab) || shift;
            let mut edits = Vec::new();
            for s in &d.sels {
                let multi_line = !s.is_empty() && d.text[s.start()..s.end()].contains('\n');
                if back {
                    edits.push(ops::outdent_lines(&d.text, *s, d.tab_size));
                } else if multi_line {
                    edits.push(ops::indent_lines(&d.text, *s, &d.indent_unit()));
                } else {
                    edits.push(ops::tab_insert(&d.text, *s, d.use_tabs, d.tab_size));
                }
            }
            self.apply_multi_edits(edits);
            return true;
        }
        if is(Key::Home) && !alt {
            let d = &self.tabs[i].doc;
            let sels = d
                .sels
                .iter()
                .map(|s| {
                    if ctrl {
                        let p = if shift { s.cursor } else { s.cursor };
                        let _ = p;
                        if shift { Sel::new(s.anchor, 0) } else { Sel::caret(0) }
                    } else {
                        ops::smart_home(&d.text, *s, shift)
                    }
                })
                .collect();
            self.tabs[i].doc.set_sels(sels);
            self.refresh_carets(self.cur);
            self.scroll_to_caret();
            return true;
        }
        if is(Key::End) && !alt {
            let d = &self.tabs[i].doc;
            let sels = d
                .sels
                .iter()
                .map(|s| {
                    if ctrl {
                        let p = d.text.len();
                        if shift { Sel::new(s.anchor, p) } else { Sel::caret(p) }
                    } else {
                        let le = ops::line_end(&d.text, s.cursor);
                        if shift { Sel::new(s.anchor, le) } else { Sel::caret(le) }
                    }
                })
                .collect();
            self.tabs[i].doc.set_sels(sels);
            self.refresh_carets(self.cur);
            self.scroll_to_caret();
            return true;
        }
        if (is(Key::LeftArrow) || is(Key::RightArrow)) && !alt {
            let left = is(Key::LeftArrow);
            let d = &self.tabs[i].doc;
            let sels = d
                .sels
                .iter()
                .map(|s| {
                    if !s.is_empty() && !shift {
                        return Sel::caret(if left { s.start() } else { s.end() });
                    }
                    let p = if ctrl {
                        if left { ops::word_left(&d.text, s.cursor) } else { ops::word_right(&d.text, s.cursor) }
                    } else if left {
                        d.text[..s.cursor].chars().next_back().map(|c| s.cursor - c.len_utf8()).unwrap_or(0)
                    } else {
                        d.text[s.cursor..].chars().next().map(|c| s.cursor + c.len_utf8()).unwrap_or(s.cursor)
                    };
                    if shift { Sel::new(s.anchor, p) } else { Sel::caret(p) }
                })
                .collect();
            self.tabs[i].doc.set_sels(sels);
            self.refresh_carets(self.cur);
            self.scroll_to_caret();
            return true;
        }
        if (is(Key::UpArrow) || is(Key::DownArrow) || is(Key::PageUp) || is(Key::PageDown)) && !alt {
            if ctrl && (is(Key::UpArrow) || is(Key::DownArrow)) {
                let dy = if is(Key::UpArrow) { self.ui().invoke_editor_line_h(self.g()) } else { -self.ui().invoke_editor_line_h(self.g()) };
                self.set_scroll_y((self.scroll_y() + dy).min(0.0));
                return true;
            }
            let up = is(Key::UpArrow) || is(Key::PageUp);
            let rows = if is(Key::PageUp) || is(Key::PageDown) { self.groups[self.cur].view_rows.max(1) as isize } else { 1 };
            let d = &self.tabs[i].doc;
            let tab = d.tab_size;
            let lines = self.groups[self.cur].line_count.max(1) as isize;
            let sels = d
                .sels
                .iter()
                .map(|s| {
                    let line = ops::line_index(&d.text, s.cursor) as isize;
                    let target = (line + if up { -rows } else { rows }).clamp(0, lines - 1) as usize;
                    let ls = ops::line_start(&d.text, s.cursor);
                    let col = ops::visual_width(&d.text[ls..s.cursor], tab);
                    let tls = ops::line_offset(&d.text, target);
                    let tle = ops::line_end(&d.text, tls);
                    let p = tls + ops::offset_at_cell(&d.text[tls..tle], col, tab);
                    if shift { Sel::new(s.anchor, p) } else { Sel::caret(p) }
                })
                .collect();
            self.tabs[i].doc.set_sels(sels);
            self.refresh_carets(self.cur);
            self.scroll_to_caret();
            return true;
        }
        // editing shortcuts
        if !ro && ctrl && !alt {
            let d = &self.tabs[i].doc;
            match (k, shift) {
                ("/", false) | ("7", false) => {
                    let edits = d.sels.iter().filter_map(|s| ops::toggle_line_comment(&d.text, *s, d.comment_token())).collect();
                    self.apply_multi_edits(edits);
                    return true;
                }
                ("]", false) => {
                    let edits = d.sels.iter().map(|s| ops::indent_lines(&d.text, *s, &d.indent_unit())).collect();
                    self.apply_multi_edits(edits);
                    return true;
                }
                ("[", false) => {
                    let edits = d.sels.iter().map(|s| ops::outdent_lines(&d.text, *s, d.tab_size)).collect();
                    self.apply_multi_edits(edits);
                    return true;
                }
                ("k", true) => {
                    let edits = d.sels.iter().map(|s| ops::delete_lines(&d.text, *s)).collect();
                    self.apply_multi_edits(edits);
                    return true;
                }
                ("l", false) => {
                    let sels = d.sels.iter().map(|s| ops::select_line(&d.text, *s)).collect();
                    self.tabs[i].doc.set_sels(sels);
                    self.refresh_carets(self.cur);
                    return true;
                }
                ("d", false) => {
                    self.add_next_occurrence(false);
                    return true;
                }
                _ => {}
            }
        }
        if !ro && alt && !ctrl && (is(Key::UpArrow) || is(Key::DownArrow)) {
            let up = is(Key::UpArrow);
            let d = &self.tabs[i].doc;
            let edits: Vec<Edit> = d
                .sels
                .iter()
                .filter_map(|s| if shift { Some(ops::copy_lines(&d.text, *s, up)) } else { ops::move_lines(&d.text, *s, up) })
                .collect();
            if !edits.is_empty() {
                self.apply_multi_edits(edits);
            }
            return true;
        }
        if !ro && ctrl && !alt && is(Key::Return) {
            let d = &self.tabs[i].doc;
            let edits = d.sels.iter().map(|s| ops::insert_line(&d.text, *s, shift)).collect();
            self.apply_multi_edits(edits);
            return true;
        }
        if ctrl && !alt && shift && k == "l" {
            self.add_next_occurrence(true);
            return true;
        }
        if ctrl && alt && !shift && (is(Key::UpArrow) || is(Key::DownArrow)) {
            self.add_caret_vertical(is(Key::UpArrow));
            return true;
        }
        // plain text: let the hidden input insert it (the input callback applies it to all carets)
        let mut chars = text.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) if !c.is_control() => false,
            _ => false,
        }
    }

    pub(crate) fn copy_or_cut(&mut self, cut: bool) {
        let Some(i) = self.active else { return };
        let d = &self.tabs[i].doc;
        let mut text = String::new();
        for (n, s) in d.sels.iter().enumerate() {
            if n > 0 {
                text.push('\n');
            }
            text.push_str(&d.text[s.start()..s.end()]);
        }
        let has = d.sels.iter().any(|s| !s.is_empty());
        if !has {
            // copy/cut the whole line at each caret
            text.clear();
            for (n, s) in d.sels.iter().enumerate() {
                if n > 0 {
                    text.push('\n');
                }
                let ls = ops::line_start(&d.text, s.cursor);
                let le = (ops::line_end(&d.text, s.cursor) + 1).min(d.text.len());
                text.push_str(&d.text[ls..le]);
            }
        }
        if !text.is_empty() {
            let app = self.ui();
            let g = self.g();
            app.invoke_set_input_text(g, text.into());
            app.invoke_editor_copy(g);
            app.invoke_clear_input(g);
        }
        if cut && !d.read_only {
            let mut edits = Vec::new();
            for s in &d.sels {
                let (a, b) = if s.is_empty() {
                    let ls = ops::line_start(&d.text, s.cursor);
                    let le = (ops::line_end(&d.text, s.cursor) + 1).min(d.text.len());
                    (ls, le)
                } else {
                    (s.start(), s.end())
                };
                edits.push(Edit { start: a, end: b, insert: String::new(), sel: Sel::caret(a) });
            }
            self.apply_multi_edits(edits);
        }
    }
}

fn expand_tabs(s: &str, tab: usize, mut col: usize) -> (String, usize) {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch == '\t' {
            let n = tab - col % tab;
            out.extend(std::iter::repeat(' ').take(n));
            col += n;
        } else {
            out.push(ch);
            col += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        }
    }
    (out, col)
}

#[cfg(all(test, feature = "screenshot"))]
mod tests {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, PlatformError, WindowAdapter};
    use slint::ComponentHandle;

    struct TestPlatform(Rc<MinimalSoftwareWindow>);
    impl Platform for TestPlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn multi_caret_editing_and_undo() {
        let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let _ = slint::platform::set_platform(Box::new(TestPlatform(win)));
        let app = crate::App::new().unwrap();
        STATE.with(|s| *s.borrow_mut() = Some(State::new(&app)));
        let path = std::env::temp_dir().join(format!("rcode-multi-{}.txt", std::process::id()));
        std::fs::write(&path, "hello world\nhello rust\n").unwrap();
        with_state(|s| {
            s.open_local(&path);
            let i = s.active.unwrap();
            s.tabs[i].doc.set_sels(vec![Sel::caret(0), Sel::caret(6)]);
            s.editor_input("X");
            assert_eq!(s.tabs[i].doc.text, "Xhello Xworld\nhello rust\n");
            assert_eq!(s.tabs[i].doc.sels, vec![Sel::caret(1), Sel::caret(8)]);
            // Ctrl+D selects the word at the primary caret, then the next occurrence
            s.tabs[i].doc.set_sels(vec![Sel::caret(15)]);
            s.editor_key_multi("d", true, false, false);
            assert_eq!(s.tabs[i].doc.sel(), Sel::new(14, 19));
            s.editor_key_multi("d", true, false, false);
            assert_eq!(s.tabs[i].doc.sels.len(), 2);
            let down = slint::SharedString::from(slint::platform::Key::DownArrow).to_string();
            s.editor_key_multi(&down, true, false, true);
            assert_eq!(s.tabs[i].doc.sels.len(), 3);
            // Ctrl+Alt+Down adds a caret on the next line
            s.tabs[i].doc.set_sels(vec![Sel::caret(0)]);
            s.add_caret_vertical(false);
            assert_eq!(s.tabs[i].doc.sels.len(), 2);
            // backspace at the second caret removes the newline
            s.delete_at_carets(false);
            assert!(s.tabs[i].doc.text.starts_with("Xhello Xworldhello rust"));
            s.undo();
            assert_eq!(s.tabs[i].doc.text, "Xhello Xworld\nhello rust\n");
            s.undo();
            assert_eq!(s.tabs[i].doc.text, "hello world\nhello rust\n");
        });
        std::fs::remove_file(&path).ok();
    }
}
