//! settings.json (colors, font sizes) and opening files dropped on the window.

use super::*;
use crate::user_settings;
use crate::T;

impl State {
    /// Apply settings.json; `report` shows parse errors (on save), startup stays quiet.
    pub(super) fn apply_user_settings(&mut self, report: bool) {
        let s = match user_settings::load() {
            Ok(s) => s,
            Err(e) => {
                if report {
                    self.toast(2, format!("Unable to parse settings.json: {e}"));
                }
                return;
            }
        };
        let app = self.ui();
        let t = app.global::<T>();
        // reset to the defaults first, so removed keys go back to Dark Modern
        let def = |h: &str| user_settings::parse_color(h).unwrap();
        t.set_ui_font("Segoe UI".into());
        t.set_editor_font("Consolas".into());
        t.set_mono_font("Consolas".into());
        t.set_titlebar_bg(def("#181818"));
        t.set_titlebar_fg(def("#cccccc"));
        t.set_activity_bg(def("#181818"));
        t.set_activity_fg(def("#d7d7d7"));
        t.set_activity_inactive_fg(def("#868686"));
        t.set_activity_border(def("#0078d4"));
        t.set_sidebar_bg(def("#181818"));
        t.set_statusbar_bg(def("#181818"));
        t.set_statusbar_fg(def("#cccccc"));
        t.set_statusbar_remote_bg(def("#0078d4"));
        t.set_statusbar_remote_fg(def("#ffffff"));
        t.set_bg_editor(def("#1f1f1f"));
        for (k, c) in &s.colors {
            let c = *c;
            match k.as_str() {
                "titleBar.activeBackground" => t.set_titlebar_bg(c),
                "titleBar.activeForeground" => t.set_titlebar_fg(c),
                "activityBar.background" => t.set_activity_bg(c),
                "activityBar.foreground" => t.set_activity_fg(c),
                "activityBar.inactiveForeground" => t.set_activity_inactive_fg(c),
                "activityBar.activeBorder" => t.set_activity_border(c),
                "sideBar.background" => t.set_sidebar_bg(c),
                "statusBar.background" => t.set_statusbar_bg(c),
                "statusBar.foreground" => t.set_statusbar_fg(c),
                "statusBarItem.remoteBackground" => t.set_statusbar_remote_bg(c),
                "statusBarItem.remoteForeground" => t.set_statusbar_remote_fg(c),
                "editor.background" => t.set_bg_editor(c),
                _ => {}
            }
        }
        if let Some(f) = s.ui_font {
            t.set_ui_font(f.as_str().into());
        }
        if let Some(f) = s.editor_font {
            t.set_editor_font(f.as_str().into());
        }
        if let Some(f) = s.terminal_font {
            t.set_mono_font(f.as_str().into());
        }
        if let Some(f) = s.editor_font_size {
            self.font_size = f;
            app.set_editor_font_size(f);
        }
        if let Some(f) = s.terminal_font_size {
            app.set_term_font_size(f);
        }
    }

    /// Ctrl+, : open settings.json (created with a commented template the first time).
    pub fn open_user_settings(&mut self) {
        let Some(p) = user_settings::path() else { return };
        if !p.exists() {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            if let Err(e) = std::fs::write(&p, user_settings::TEMPLATE) {
                self.toast(2, format!("Unable to create settings.json: {e}"));
                return;
            }
        }
        self.open_local(&p);
        self.focus_ed();
    }

    /// Called after a local file was saved.
    pub(super) fn after_local_save(&mut self, p: &Path) {
        if user_settings::path().is_some_and(|s| s == p) {
            self.apply_user_settings(true);
        }
    }

    pub fn drag_begin(&mut self) {
        self.drop_zone = -1;
        self.drop_active = false;
        let app = self.ui();
        app.set_drop_active(false);
        app.set_drop_empty(self.tabs.is_empty());
        self.set_group_drop(0, 0, "");
        self.set_group_drop(1, 0, "");
    }

    /// Set a group's drop highlight (0 none, 1 whole group, 2 right third) and refresh only on change.
    fn set_group_drop(&mut self, g: usize, kind: i32, label: &str) {
        let gr = &mut self.groups[g];
        if gr.drop_kind == kind && gr.drop_label == label {
            return;
        }
        gr.drop_kind = kind;
        gr.drop_label = label.to_string();
        self.push_group(g);
    }

    /// Track a file dragged over the window; each editor group draws its own drop target,
    /// so the highlight is exactly the area the file will open in.
    pub fn drag_move(&mut self, x: f32, y: f32) {
        let app = self.ui();
        let scale = app.window().scale_factor();
        let size = app.window().size();
        let (w, h) = (size.width as f32 / scale, size.height as f32 / scale);
        let empty = self.tabs.is_empty();
        // With nothing open the sidebar is hidden and the group fills the window;
        // otherwise the sidebar stays and the groups start to its right.
        let x0 = 48.0
            + if app.get_sidebar_visible() && !empty {
                app.get_sidebar_width()
            } else {
                0.0
            };
        let panel_h = if app.get_panel_visible() && !app.get_panel_maximized() {
            app.get_panel_height()
        } else {
            0.0
        };
        let (y0, y1) = (35.0, h - 22.0 - panel_h);
        if x < x0 || x >= w || y < y0 || y >= y1 || (app.get_panel_maximized() && app.get_panel_visible()) {
            if self.drop_active {
                self.drop_active = false;
                app.set_drop_active(false);
            }
            self.drop_zone = -1;
            self.set_group_drop(0, 0, "");
            self.set_group_drop(1, 0, "");
            return;
        }
        if !self.drop_active {
            self.drop_active = true;
            app.set_drop_active(true);
            app.set_drop_empty(empty);
        }
        let editor_w = (w - x0).max(1.0);
        if empty {
            self.drop_zone = 0;
            self.set_group_drop(0, 1, "Open");
            self.set_group_drop(1, 0, "");
        } else if self.split {
            let w0 = (editor_w * app.get_split_ratio()).max(120.0).min(editor_w - 120.0);
            if x < x0 + w0 {
                self.drop_zone = 0;
                self.set_group_drop(0, 1, "Open in Left Editor Group");
                self.set_group_drop(1, 0, "");
            } else {
                self.drop_zone = 1;
                self.set_group_drop(0, 0, "");
                self.set_group_drop(1, 1, "Open in Right Editor Group");
            }
        } else if x > x0 + editor_w * 2.0 / 3.0 {
            self.drop_zone = 1;
            self.set_group_drop(0, 2, "Open to the Side");
        } else {
            self.drop_zone = 0;
            self.set_group_drop(0, 1, "Open in Editor Group");
        }
        if !self.split {
            self.set_group_drop(1, 0, "");
        }
        app.set_drop_zone(self.drop_zone);
    }

    pub fn drag_leave(&mut self) {
        self.drop_active = false;
        self.ui().set_drop_active(false);
        self.set_group_drop(0, 0, "");
        self.set_group_drop(1, 0, "");
    }

    /// A file or folder dropped onto the window. Text files open as a tab in the group the
    /// pointer was over (or beside it for the right zone), like VS Code's "Drop into Editor".
    pub fn drop_path(&mut self, p: PathBuf) {
        if p.is_dir() {
            self.confirm_then(Then::OpenLocal(p));
            return;
        }
        let is_text = std::fs::File::open(&p)
            .and_then(|mut f| {
                use std::io::Read;
                let mut buf = [0u8; 8192];
                let n = f.read(&mut buf)?;
                Ok(!buf[..n].contains(&0) && std::str::from_utf8(&buf[..n]).map(|_| true).unwrap_or_else(|e| e.valid_up_to() + 4 >= n))
            })
            .unwrap_or(false);
        if !is_text {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            self.toast(1, format!("'{name}' is not a text file and was not opened."));
            return;
        }
        let zone = self.drop_zone;
        if zone == 1 {
            if !self.split {
                // the left group keeps the current editor, the dropped file opens beside it
                if self.group_tabs(self.cur).is_empty() {
                    self.open_local(&p);
                    self.focus_ed();
                    return;
                }
                self.split = true;
            }
            self.use_group(1);
        } else if zone == 0 && self.split {
            self.use_group(0);
        }
        self.open_local(&p);
        self.focus_ed();
    }
}
