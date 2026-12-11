//! Integrated terminal: a shell on a pseudo terminal (ConPTY on Windows) whose output is parsed by
//! alacritty's terminal emulator. The UI draws only the visible screen rows.

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, NamedColor, Processor, Rgb};
use portable_pty::{CommandBuilder, MasterPty, PtySize};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::rc::Rc;
use std::sync::mpsc;
use tokio::sync::mpsc::UnboundedSender;

use crate::remote::Req;

pub const SCROLLBACK: usize = 5000;

#[derive(Clone, Copy)]
pub struct Size {
    pub cols: usize,
    pub rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// Collects replies the emulator wants written back to the shell (cursor position reports, ...).
#[derive(Clone, Default)]
pub struct Replies(Rc<RefCell<Vec<String>>>, Rc<RefCell<Option<String>>>);

impl EventListener for Replies {
    fn send_event(&self, ev: Event) {
        match ev {
            Event::PtyWrite(s) => self.0.borrow_mut().push(s),
            Event::Title(t) => *self.1.borrow_mut() = Some(t),
            _ => {}
        }
    }
}

pub enum Msg {
    Data(Vec<u8>),
    Exit,
}

enum Sink {
    Local {
        writer: Box<dyn Write + Send>,
        master: Box<dyn MasterPty + Send>,
        _child: Box<dyn portable_pty::Child + Send + Sync>,
    },
    Remote {
        id: u64,
        tx: UnboundedSender<Req>,
    },
}

pub struct Terminal {
    pub term: Term<Replies>,
    parser: Processor,
    replies: Replies,
    sink: Sink,
    pub rx: mpsc::Receiver<Msg>,
    pub size: Size,
    pub title: String,
    pub exited: bool,
}

pub fn default_shell() -> (String, Vec<String>) {
    if cfg!(windows) {
        // like VS Code's default profile on Windows
        ("powershell.exe".into(), vec!["-NoLogo".into()])
    } else {
        (std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into()), vec!["-l".into()])
    }
}

impl Terminal {
    fn new(sink: Sink, rx: mpsc::Receiver<Msg>, size: Size, title: String) -> Terminal {
        let replies = Replies::default();
        let config = Config { scrolling_history: SCROLLBACK, ..Config::default() };
        Terminal {
            term: Term::new(config, &size, replies.clone()),
            parser: Processor::new(),
            replies,
            sink,
            rx,
            size,
            title,
            exited: false,
        }
    }

    /// A shell on the remote host, over the existing SSH connection. The returned sender is how
    /// the UI thread feeds output into the emulator.
    pub fn remote(id: u64, tx: UnboundedSender<Req>, size: Size, title: String) -> (Terminal, mpsc::Sender<Msg>) {
        let (out_tx, rx) = mpsc::channel();
        (Self::new(Sink::Remote { id, tx }, rx, size, title), out_tx)
    }

    /// Start the shell. `notify` is called from the reader thread whenever output arrives.
    pub fn spawn(cwd: Option<&std::path::Path>, size: Size, notify: impl Fn() + Send + 'static) -> Result<Terminal, String> {
        let pty = portable_pty::native_pty_system();
        let pair = pty
            .openpty(PtySize { rows: size.rows as u16, cols: size.cols as u16, pixel_width: 0, pixel_height: 0 })
            .map_err(|e| e.to_string())?;
        let (prog, args) = default_shell();
        let mut cmd = CommandBuilder::new(&prog);
        for a in &args {
            cmd.arg(a);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TERM_PROGRAM", "rcode");
        if let Some(d) = cwd.filter(|d| d.is_dir()) {
            cmd.cwd(d);
        } else if let Some(h) = dirs::home_dir() {
            cmd.cwd(h);
        }
        let child = pair.slave.spawn_command(cmd).map_err(|e| format!("{prog}: {e}"))?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("pty-read".into())
            .spawn(move || {
                let mut buf = vec![0u8; 16 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if tx.send(Msg::Data(buf[..n].to_vec())).is_err() {
                                return;
                            }
                            notify();
                        }
                    }
                }
                let _ = tx.send(Msg::Exit);
                notify();
            })
            .map_err(|e| e.to_string())?;
        let title = std::path::Path::new(&prog).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(prog);
        Ok(Self::new(Sink::Local { writer, master: pair.master, _child: child }, rx, size, title))
    }

    /// Feed pending output into the emulator. Returns true if anything changed.
    pub fn pump(&mut self) -> bool {
        let mut changed = false;
        while let Ok(m) = self.rx.try_recv() {
            changed = true;
            match m {
                Msg::Data(d) => self.parser.advance(&mut self.term, &d),
                Msg::Exit => self.exited = true,
            }
        }
        let replies: Vec<String> = self.replies.0.borrow_mut().drain(..).collect();
        for r in replies {
            self.write(r.as_bytes());
        }
        if let Some(t) = self.replies.1.borrow_mut().take() {
            if !t.trim().is_empty() {
                self.title = t;
            }
        }
        changed
    }

    /// Show text as if the shell had printed it (status messages).
    pub fn inject(&mut self, text: &str) {
        self.parser.advance(&mut self.term, text.as_bytes());
    }

    pub fn write(&mut self, bytes: &[u8]) {
        if self.exited || bytes.is_empty() {
            return;
        }
        self.term.scroll_display(Scroll::Bottom);
        match &mut self.sink {
            Sink::Local { writer, .. } => {
                let _ = writer.write_all(bytes);
                let _ = writer.flush();
            }
            Sink::Remote { id, tx } => {
                let _ = tx.send(Req::ShellInput { id: *id, data: bytes.to_vec() });
            }
        }
    }

    pub fn paste(&mut self, text: &str) {
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if self.term.mode().contains(TermMode::BRACKETED_PASTE) {
            let mut s = String::from("\x1b[200~");
            s.push_str(&text.replace('\x1b', ""));
            s.push_str("\x1b[201~");
            self.write(s.as_bytes());
        } else {
            self.write(text.as_bytes());
        }
    }

    pub fn resize(&mut self, size: Size) {
        if size.cols == self.size.cols && size.rows == self.size.rows {
            return;
        }
        self.size = size;
        self.term.resize(size);
        match &self.sink {
            Sink::Local { master, .. } => {
                let _ = master.resize(PtySize { rows: size.rows as u16, cols: size.cols as u16, pixel_width: 0, pixel_height: 0 });
            }
            Sink::Remote { id, tx } => {
                let _ = tx.send(Req::ShellResize { id: *id, cols: size.cols as u16, rows: size.rows as u16 });
            }
        }
    }

    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
    }

    pub fn app_cursor(&self) -> bool {
        self.term.mode().contains(TermMode::APP_CURSOR)
    }

    /// Visible rows as colored runs, plus the cursor (row, col) if shown.
    pub fn screen(&self) -> (Vec<Vec<Run>>, Option<(usize, usize)>) {
        Self::screen_of(&self.term)
    }

    fn screen_of<T: EventListener>(term: &Term<T>) -> (Vec<Vec<Run>>, Option<(usize, usize)>) {
        let grid = term.grid();
        let off = grid.display_offset() as i32;
        let cols = grid.columns();
        let mut rows = Vec::with_capacity(grid.screen_lines());
        for r in 0..grid.screen_lines() {
            let row = &grid[Line(r as i32 - off)];
            let mut runs: Vec<Run> = Vec::new();
            let mut c = 0;
            while c < cols {
                let cell = &row[Column(c)];
                if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    c += 1;
                    continue;
                }
                let (mut fg, mut bg) = (resolve(cell.fg, true, cell.flags), resolve(cell.bg, false, Flags::empty()));
                if cell.flags.contains(Flags::INVERSE) {
                    std::mem::swap(&mut fg, &mut bg);
                    if bg == DEFAULT_BG {
                        bg = DEFAULT_FG;
                    }
                }
                let wide = cell.flags.contains(Flags::WIDE_CHAR);
                let ch = if cell.flags.contains(Flags::HIDDEN) { ' ' } else { cell.c };
                let bold = cell.flags.contains(Flags::BOLD);
                let w = if wide { 2 } else { 1 };
                match runs.last_mut() {
                    // wide chars get their own run so each one sits exactly on its two cells
                    Some(last) if !wide && !last.wide && last.fg == fg && last.bg == bg && last.bold == bold && last.col + last.width == c => {
                        last.text.push(ch);
                        last.width += 1;
                    }
                    _ => runs.push(Run { col: c, width: w, text: ch.to_string(), fg, bg, bold, wide }),
                }
                c += w;
            }
            // trailing blanks with the default background need no element
            while runs.last().is_some_and(|r| r.bg == DEFAULT_BG && r.text.trim().is_empty()) {
                runs.pop();
            }
            rows.push(runs);
        }
        let content = term.renderable_content();
        let cur = content.cursor.point;
        let vis = cur.line.0 + off;
        let show = term.mode().contains(TermMode::SHOW_CURSOR) && vis >= 0 && (vis as usize) < grid.screen_lines();
        (rows, show.then_some((vis as usize, cur.column.0)))
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if let Sink::Remote { id, tx } = &self.sink {
            let _ = tx.send(Req::ShellClose { id: *id });
        }
    }
}

pub struct Run {
    pub col: usize,
    pub width: usize,
    pub text: String,
    pub fg: u32,
    pub bg: u32,
    pub bold: bool,
    pub wide: bool,
}

pub const DEFAULT_FG: u32 = 0xcccccc;
pub const DEFAULT_BG: u32 = 0x181818;

/// VS Code's default dark terminal palette.
const ANSI: [u32; 16] = [
    0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, 0x666666, 0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db,
    0xe5e5e5,
];

fn indexed(i: u8) -> u32 {
    match i {
        0..=15 => ANSI[i as usize],
        16..=231 => {
            let i = i - 16;
            let v = |x: u8| if x == 0 { 0 } else { 55 + x as u32 * 40 };
            v(i / 36) << 16 | v((i / 6) % 6) << 8 | v(i % 6)
        }
        _ => {
            let g = 8 + (i as u32 - 232) * 10;
            g << 16 | g << 8 | g
        }
    }
}

fn resolve(c: Color, fg: bool, flags: Flags) -> u32 {
    match c {
        Color::Spec(Rgb { r, g, b }) => (r as u32) << 16 | (g as u32) << 8 | b as u32,
        Color::Indexed(i) => {
            // bold text in a base color uses the bright variant, like most terminals
            if fg && flags.contains(Flags::BOLD) && i < 8 { indexed(i + 8) } else { indexed(i) }
        }
        Color::Named(n) => match n {
            NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::DimForeground => DEFAULT_FG,
            NamedColor::Background => DEFAULT_BG,
            NamedColor::Cursor => DEFAULT_FG,
            other => {
                let i = other as usize;
                if i < 16 {
                    let i = if fg && flags.contains(Flags::BOLD) && i < 8 { i + 8 } else { i };
                    ANSI[i]
                } else if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&i) {
                    ANSI[i - NamedColor::DimBlack as usize]
                } else if fg {
                    DEFAULT_FG
                } else {
                    DEFAULT_BG
                }
            }
        },
    }
}

/// Bytes a key press sends to the shell (xterm conventions). `key` is the Slint key text.
pub fn key_bytes(key: &str, ctrl: bool, shift: bool, alt: bool, app_cursor: bool) -> Option<Vec<u8>> {
    use slint::platform::Key;
    let is = |k: Key| key == slint::SharedString::from(k).as_str();
    let m = 1 + (shift as u8) + 2 * (alt as u8) + 4 * (ctrl as u8);
    let csi = |final_: &str, num: &str| -> Vec<u8> {
        if m > 1 {
            format!("\x1b[{};{m}{final_}", if num.is_empty() { "1" } else { num }).into_bytes()
        } else if num.is_empty() {
            if app_cursor && "ABCDHF".contains(final_) { format!("\x1bO{final_}").into_bytes() } else { format!("\x1b[{final_}").into_bytes() }
        } else {
            format!("\x1b[{num}{final_}").into_bytes()
        }
    };
    let tilde = |n: &str| -> Vec<u8> { if m > 1 { format!("\x1b[{n};{m}~").into_bytes() } else { format!("\x1b[{n}~").into_bytes() } };
    let named = [
        (Key::UpArrow, "A"),
        (Key::DownArrow, "B"),
        (Key::RightArrow, "C"),
        (Key::LeftArrow, "D"),
        (Key::Home, "H"),
        (Key::End, "F"),
    ];
    for (k, f) in named {
        if is(k) {
            return Some(csi(f, ""));
        }
    }
    let tildes = [(Key::Insert, "2"), (Key::Delete, "3"), (Key::PageUp, "5"), (Key::PageDown, "6"), (Key::F5, "15"), (Key::F6, "17"), (Key::F7, "18"), (Key::F8, "19"), (Key::F9, "20"), (Key::F10, "21"), (Key::F11, "23"), (Key::F12, "24")];
    for (k, n) in tildes {
        if is(k) {
            return Some(tilde(n));
        }
    }
    for (k, f) in [(Key::F1, "P"), (Key::F2, "Q"), (Key::F3, "R"), (Key::F4, "S")] {
        if is(k) {
            return Some(if m > 1 { format!("\x1b[1;{m}{f}").into_bytes() } else { format!("\x1bO{f}").into_bytes() });
        }
    }
    if is(Key::Return) {
        return Some(if alt { b"\x1b\r".to_vec() } else { b"\r".to_vec() });
    }
    if is(Key::Backspace) {
        return Some(match (ctrl, alt) {
            (true, _) => vec![0x08],
            (_, true) => b"\x1b\x7f".to_vec(),
            _ => vec![0x7f],
        });
    }
    if is(Key::Tab) {
        return Some(if shift { b"\x1b[Z".to_vec() } else { b"\t".to_vec() });
    }
    if is(Key::Backtab) {
        return Some(b"\x1b[Z".to_vec());
    }
    if is(Key::Escape) {
        return Some(b"\x1b".to_vec());
    }
    // modifier keys alone, and other non-printing keys, send nothing
    let mut chars = key.chars();
    let first = chars.next()?;
    if ('\u{f700}'..='\u{f8ff}').contains(&first) || (first.is_control() && first != ' ') {
        return None;
    }
    let single = chars.next().is_none();
    if ctrl && single {
        let c = first.to_ascii_lowercase();
        let b = match c {
            'a'..='z' => Some(c as u8 - b'a' + 1),
            ' ' | '@' | '2' => Some(0),
            '[' | '3' => Some(0x1b),
            '\\' | '4' => Some(0x1c),
            ']' | '5' => Some(0x1d),
            '^' | '6' => Some(0x1e),
            '_' | '-' | '7' | '/' => Some(0x1f),
            _ => None,
        };
        let b = b?;
        return Some(if alt { vec![0x1b, b] } else { vec![b] });
    }
    let mut out = Vec::new();
    if alt {
        out.push(0x1b);
    }
    out.extend_from_slice(key.as_bytes());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        use slint::platform::Key;
        let k = |k: Key| slint::SharedString::from(k).to_string();
        assert_eq!(key_bytes(&k(Key::UpArrow), false, false, false, false).unwrap(), b"\x1b[A");
        assert_eq!(key_bytes(&k(Key::UpArrow), false, false, false, true).unwrap(), b"\x1bOA");
        assert_eq!(key_bytes(&k(Key::RightArrow), true, false, false, false).unwrap(), b"\x1b[1;5C");
        assert_eq!(key_bytes("c", true, false, false, false).unwrap(), vec![3]);
        assert_eq!(key_bytes("한", false, false, false, false).unwrap(), "한".as_bytes());
        assert_eq!(key_bytes(&k(Key::Delete), false, false, false, false).unwrap(), b"\x1b[3~");
        assert!(key_bytes(&k(Key::Shift), false, true, false, false).is_none());
    }

    #[test]
    fn remote_sink_roundtrip() {
        use tokio::sync::mpsc;
        let (req_tx, mut req_rx) = mpsc::unbounded_channel();
        let (mut t, out) = Terminal::remote(7, req_tx, Size { cols: 20, rows: 3 }, "ssh".into());
        out.send(Msg::Data(b"hello".to_vec())).unwrap();
        assert!(t.pump());
        assert_eq!(t.screen().0[0][0].text.trim_end(), "hello");
        t.write(b"ls\r");
        match req_rx.try_recv().unwrap() {
            Req::ShellInput { id, data } => {
                assert_eq!(id, 7);
                assert_eq!(data, b"ls\r");
            }
            _ => panic!("expected input"),
        }
        t.resize(Size { cols: 30, rows: 4 });
        assert!(matches!(req_rx.try_recv().unwrap(), Req::ShellResize { id: 7, cols: 30, rows: 4 }));
        drop(t);
        assert!(matches!(req_rx.try_recv().unwrap(), Req::ShellClose { id: 7 }));
    }

    #[test]
    fn emulates_colors_and_cursor() {
        let mut t = Term::new(Config::default(), &Size { cols: 20, rows: 3 }, Replies::default());
        let mut p: Processor = Processor::new();
        p.advance(&mut t, b"ab\x1b[31mred\x1b[0m\r\n\xed\x95\x9c!");
        let term = Terminal::screen_of(&t);
        assert_eq!(term.0[0].len(), 2);
        assert_eq!((term.0[0][1].text.as_str(), term.0[0][1].fg), ("red", ANSI[1]));
        assert_eq!((term.0[1][0].text.as_str(), term.0[1][0].width), ("한", 2));
        assert_eq!(term.0[1][1].col, 2);
        assert_eq!(term.1, Some((1, 3)));
    }
}
