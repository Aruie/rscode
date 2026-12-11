//! User settings in VS Code's format: `%APPDATA%\rcode\settings.json` (JSON with comments).
//! Only a few keys are read; unknown keys are ignored like VS Code does.

use slint::Color;
use std::path::PathBuf;

pub fn path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("rcode").join("settings.json"))
}

pub const TEMPLATE: &str = r##"// rcode user settings (VS Code format). Saved changes apply right away.
{
    // "ui.fontFamily": "Segoe UI",
    // "editor.fontFamily": "Consolas",
    // "editor.fontSize": 14,
    // "terminal.integrated.fontFamily": "Consolas",
    // "terminal.integrated.fontSize": 14,
    "workbench.colorCustomizations": {
        // "titleBar.activeBackground": "#1f3a5f",
        // "titleBar.activeForeground": "#ffffff",
        // "activityBar.background": "#1f3a5f",
        // "activityBar.foreground": "#ffffff",
        // "activityBar.inactiveForeground": "#9fb4cc",
        // "activityBar.activeBorder": "#ffffff",
        // "sideBar.background": "#181818",
        // "statusBar.background": "#1f3a5f",
        // "statusBar.foreground": "#ffffff",
        // "statusBarItem.remoteBackground": "#0078d4",
        // "statusBarItem.remoteForeground": "#ffffff",
        // "editor.background": "#1f1f1f"
    }
}
"##;

/// Remove // and /* */ comments and trailing commas so serde_json can read JSONC.
pub fn strip_jsonc(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut in_str = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c as char);
            if c == b'\\' && i + 1 < b.len() {
                out.push(b[i + 1] as char);
                i += 2;
                continue;
            }
            if c == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'"' => {
                in_str = true;
                out.push('"');
                i += 1;
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
            }
            b',' => {
                // drop a comma followed only by whitespace and a closing bracket
                let rest = src[i + 1..].trim_start();
                if !(rest.starts_with('}') || rest.starts_with(']')) {
                    out.push(',');
                }
                i += 1;
            }
            _ => {
                // keep multi-byte characters intact
                let ch = src[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

pub fn parse_color(s: &str) -> Option<Color> {
    let h = s.trim().strip_prefix('#')?;
    let v = |a: &str| u8::from_str_radix(a, 16).ok();
    let d = |c: char| u8::from_str_radix(&c.to_string(), 16).ok().map(|x| x * 17);
    let cs: Vec<char> = h.chars().collect();
    match cs.len() {
        3 | 4 => {
            let a = if cs.len() == 4 { d(cs[3])? } else { 255 };
            Some(Color::from_argb_u8(a, d(cs[0])?, d(cs[1])?, d(cs[2])?))
        }
        6 | 8 => {
            let a = if cs.len() == 8 { v(&h[6..8])? } else { 255 };
            Some(Color::from_argb_u8(a, v(&h[0..2])?, v(&h[2..4])?, v(&h[4..6])?))
        }
        _ => None,
    }
}

#[derive(Default, Debug)]
pub struct UserSettings {
    pub ui_font: Option<String>,
    pub editor_font: Option<String>,
    pub editor_font_size: Option<f32>,
    pub terminal_font: Option<String>,
    pub terminal_font_size: Option<f32>,
    /// (VS Code color id, color)
    pub colors: Vec<(String, Color)>,
}

pub fn parse(text: &str) -> Result<UserSettings, String> {
    let v: serde_json::Value = serde_json::from_str(&strip_jsonc(text)).map_err(|e| e.to_string())?;
    let mut s = UserSettings::default();
    let num = |k: &str| v.get(k).and_then(|x| x.as_f64()).map(|x| (x as f32).clamp(6.0, 40.0));
    let text = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    s.ui_font = text("ui.fontFamily");
    s.editor_font = text("editor.fontFamily");
    s.terminal_font = text("terminal.integrated.fontFamily");
    s.editor_font_size = num("editor.fontSize");
    s.terminal_font_size = num("terminal.integrated.fontSize");
    if let Some(obj) = v.get("workbench.colorCustomizations").and_then(|c| c.as_object()) {
        for (k, val) in obj {
            if let Some(c) = val.as_str().and_then(parse_color) {
                s.colors.push((k.clone(), c));
            }
        }
    }
    Ok(s)
}

pub fn load() -> Result<UserSettings, String> {
    let Some(p) = path() else { return Ok(UserSettings::default()) };
    match std::fs::read_to_string(&p) {
        Ok(t) => parse(&t),
        Err(_) => Ok(UserSettings::default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_jsonc() {
        let t = r##"// c
        {
            "editor.fontSize": 16, /* block */
            "workbench.colorCustomizations": {
                "titleBar.activeBackground": "#102030",
                "url": "http://x//y",
                "statusBar.background": "#abc",
            },
        }"##;
        let s = parse(t).unwrap();
        assert_eq!(s.editor_font_size, Some(16.0));
        assert_eq!(s.colors.len(), 2);
        let get = |k: &str| s.colors.iter().find(|c| c.0 == k).map(|c| c.1);
        assert_eq!(get("titleBar.activeBackground"), Some(Color::from_rgb_u8(0x10, 0x20, 0x30)));
        assert_eq!(get("statusBar.background"), Some(Color::from_rgb_u8(0xaa, 0xbb, 0xcc)));
        assert!(parse(TEMPLATE).is_ok());
    }
}
