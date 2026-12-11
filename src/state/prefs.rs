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

    /// A file or folder dropped onto the window. Folders open as the workspace; files open only
    /// when they are text (binary files are ignored).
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
        self.open_local(&p);
        self.focus_ed();
    }
}
