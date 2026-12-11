//! Terminal panel: one local shell (Ctrl+`), drawn from the emulator's visible screen.

use super::*;
use crate::terminal::{self, Terminal};
use crate::{TermRow, TermRun};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
pub(crate) struct TermState {
    pub term: Option<Terminal>,
    pub visible: bool,
    pub maximized: bool,
    /// (id, sender feeding shell output into the terminal) when it's a remote shell
    pub remote: Option<(u64, std::sync::mpsc::Sender<terminal::Msg>)>,
    next_id: u64,
    /// next `term-text` comes from a paste
    pasting: bool,
    pending: Option<Arc<AtomicBool>>,
    redraw: slint::Timer,
    rows: Rc<VecModel<TermRow>>,
}

impl State {
    pub(super) fn init_terminal(&mut self) {
        self.ui().set_term_rows(ModelRc::from(self.terminal.rows.clone()));
    }

    pub(super) fn term_focused(&self) -> bool {
        self.terminal.visible && self.ui().get_term_focused()
    }

    fn term_cwd(&self) -> Option<PathBuf> {
        match &self.ws {
            Ws::Local(p) => Some(p.clone()),
            _ => None,
        }
    }

    fn term_start(&mut self) {
        let app = self.ui();
        let size = terminal::Size { cols: app.invoke_term_size_cols().max(10) as usize, rows: app.invoke_term_size_rows().max(2) as usize };
        // in an SSH window the terminal is a shell on the remote host, like VS Code's remote terminal
        if self.remote.connected {
            if let Some(tx) = self.remote.tx.clone() {
                self.terminal.next_id += 1;
                let id = self.terminal.next_id;
                let alias = self.remote.host.as_ref().map(|h| h.alias.clone()).unwrap_or_else(|| "ssh".into());
                let title = format!("{alias} (ssh)");
                let (t, out) = Terminal::remote(id, tx.clone(), size, title.clone());
                app.set_term_title(title.into());
                self.terminal.term = Some(t);
                self.terminal.remote = Some((id, out));
                let _ = tx.send(Req::Shell { id, cols: size.cols as u16, rows: size.rows as u16 });
                return;
            }
        }
        let flag = Arc::new(AtomicBool::new(false));
        let f2 = flag.clone();
        let notify = move || {
            // coalesce: one wake-up per batch of output
            if !f2.swap(true, Ordering::AcqRel) {
                let _ = slint::invoke_from_event_loop(|| {
                    with_state(|s| s.term_output());
                });
            }
        };
        match Terminal::spawn(self.term_cwd().as_deref(), size, notify) {
            Ok(t) => {
                app.set_term_title(t.title.as_str().into());
                self.terminal.term = Some(t);
                self.terminal.pending = Some(flag);
            }
            Err(e) => {
                self.toast(2, format!("The terminal process failed to launch: {e}"));
            }
        }
    }

    fn show_panel(&mut self, show: bool) {
        self.terminal.visible = show;
        self.ui().set_panel_visible(show);
        if !show {
            self.terminal.maximized = false;
            self.ui().set_panel_maximized(false);
        }
    }

    /// Ctrl+` : show and focus the terminal, or hide the panel if the terminal has focus.
    /// Shell output from the SSH connection.
    pub(super) fn term_shell_data(&mut self, id: u64, data: Vec<u8>) {
        if self.terminal.remote.as_ref().is_some_and(|(rid, _)| *rid == id) {
            if let Some((_, tx)) = &self.terminal.remote {
                let _ = tx.send(terminal::Msg::Data(data));
            }
            self.term_output();
        }
    }

    pub(super) fn term_shell_exit(&mut self, id: u64, error: Option<String>) {
        if self.terminal.remote.as_ref().is_some_and(|(rid, _)| *rid == id) {
            if let Some(e) = error {
                self.toast(2, format!("The terminal shell failed: {e}"));
            }
            if let Some((_, tx)) = &self.terminal.remote {
                let _ = tx.send(terminal::Msg::Exit);
            }
            self.term_output();
        }
    }

    /// The SSH connection went away: close a terminal running on it.
    pub(super) fn term_remote_closed(&mut self) {
        if self.terminal.remote.is_some() {
            self.term_kill();
            self.show_panel(false);
        }
    }

    pub fn term_toggle(&mut self) {
        if self.term_focused() {
            self.show_panel(false);
            if self.active.is_some() {
                self.focus_ed();
            } else {
                self.ui().invoke_focus_root();
            }
            return;
        }
        self.show_panel(true);
        if self.terminal.term.is_none() {
            // the panel needs one layout pass before its size is known
            later(|| {
                with_state(|s| {
                    s.term_start();
                    s.term_redraw();
                    s.ui().invoke_focus_terminal();
                });
            });
        } else {
            self.ui().invoke_focus_terminal();
        }
    }

    /// Ctrl+J
    pub fn panel_toggle(&mut self) {
        if self.terminal.visible {
            self.show_panel(false);
            if self.active.is_some() {
                self.focus_ed();
            }
        } else {
            self.term_toggle();
        }
    }

    pub fn term_new(&mut self) {
        self.term_kill();
        self.term_toggle();
    }

    pub fn term_kill(&mut self) {
        // dropping the terminal closes the pty, which ends the shell
        self.terminal.term = None;
        self.terminal.remote = None;
        self.terminal.pending = None;
        self.terminal.rows.set_vec(Vec::new());
        self.ui().set_term_cursor_visible(false);
    }

    pub fn panel_action(&mut self, a: &str) {
        match a {
            "new" => self.term_new(),
            "kill" => {
                self.term_kill();
                self.show_panel(false);
                if self.active.is_some() {
                    self.focus_ed();
                }
            }
            "max" => {
                self.terminal.maximized = !self.terminal.maximized;
                self.ui().set_panel_maximized(self.terminal.maximized);
            }
            _ => {
                self.show_panel(false);
                if self.active.is_some() {
                    self.focus_ed();
                }
            }
        }
    }

    pub(super) fn term_output(&mut self) {
        if let Some(f) = &self.terminal.pending {
            f.store(false, Ordering::Release);
        }
        let Some(t) = &mut self.terminal.term else { return };
        let was_exited = t.exited;
        if !t.pump() {
            return;
        }
        if t.exited && !was_exited {
            t.inject("\r\n\x1b[0m\x1b[90mThe terminal process terminated. Press any key to close the terminal.\x1b[0m");
        }
        let title = t.title.clone();
        self.ui().set_term_title(title.into());
        // at most ~60 redraws a second, however fast the shell writes
        if !self.terminal.redraw.running() {
            self.terminal.redraw.start(slint::TimerMode::SingleShot, Duration::from_millis(16), || {
                with_state(|s| s.term_redraw());
            });
        }
    }

    fn term_redraw(&mut self) {
        let Some(t) = &self.terminal.term else { return };
        let (rows, cursor) = t.screen();
        let rows: Vec<TermRow> = rows
            .into_iter()
            .map(|runs| {
                let runs: Vec<TermRun> = runs
                    .into_iter()
                    .map(|r| TermRun {
                        col: r.col as i32,
                        width: r.width as i32,
                        text: r.text.into(),
                        fg: lang::color(r.fg),
                        bg: lang::color(r.bg),
                        has_bg: r.bg != terminal::DEFAULT_BG,
                        bold: r.bold,
                    })
                    .collect();
                TermRow { runs: ModelRc::from(Rc::new(VecModel::from(runs))) }
            })
            .collect();
        self.terminal.rows.set_vec(rows);
        let app = self.ui();
        match cursor {
            Some((r, c)) => {
                app.set_term_cursor_row(r as i32);
                app.set_term_cursor_col(c as i32);
                app.set_term_cursor_visible(true);
            }
            None => app.set_term_cursor_visible(false),
        }
    }

    /// Keys while the terminal has focus. Returns true when handled; plain text is left to the
    /// hidden input so the IME can compose it, and arrives through `term_text`.
    pub fn term_key(&mut self, text: &str, ctrl: bool, shift: bool, alt: bool) -> bool {
        let Some(t) = &mut self.terminal.term else { return false };
        if t.exited {
            if !is_key(text, Key::Control) && !is_key(text, Key::Shift) && !is_key(text, Key::Alt) {
                self.term_kill();
                self.show_panel(false);
                if self.active.is_some() {
                    self.focus_ed();
                }
            }
            return true;
        }
        let k = shortcut_key(text, ctrl, alt);
        let lower = k.to_lowercase();
        // Ctrl+V / Ctrl+Shift+V paste through the hidden input (it can read the clipboard)
        if ctrl && !alt && lower == "v" {
            self.terminal.pasting = true;
            self.ui().invoke_term_paste();
            return true;
        }
        if shift && !ctrl && !alt && (is_key(text, Key::PageUp) || is_key(text, Key::PageDown)) {
            let rows = t.size.rows as i32;
            t.scroll(if is_key(text, Key::PageUp) { rows } else { -rows });
            self.term_redraw();
            return true;
        }
        let plain = !ctrl && !alt && text.chars().count() == 1 && !text.chars().next().unwrap().is_control() && !('\u{f700}'..='\u{f8ff}').contains(&text.chars().next().unwrap());
        if plain {
            return false;
        }
        match terminal::key_bytes(&k, ctrl, shift, alt, t.app_cursor()) {
            Some(b) => {
                t.write(&b);
                true
            }
            None => !is_key(text, Key::Control) && !is_key(text, Key::Shift) && !is_key(text, Key::Alt) && (ctrl || alt),
        }
    }

    pub fn term_text(&mut self, text: &str) {
        let pasting = std::mem::take(&mut self.terminal.pasting);
        let Some(t) = &mut self.terminal.term else { return };
        if pasting {
            t.paste(text);
        } else {
            t.write(text.as_bytes());
        }
    }

    pub fn term_paste_request(&mut self) {
        if self.terminal.term.is_some() {
            self.terminal.pasting = true;
            self.ui().invoke_term_paste();
        }
    }

    pub fn term_resize(&mut self, cols: usize, rows: usize) {
        if let Some(t) = &mut self.terminal.term {
            t.resize(terminal::Size { cols: cols.max(10), rows: rows.max(2) });
            self.term_redraw();
        }
    }

    pub fn term_scroll(&mut self, lines: i32) {
        if let Some(t) = &mut self.terminal.term {
            t.scroll(lines);
            self.term_redraw();
        }
    }
}
