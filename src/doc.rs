//! An open text document: text, multiple selections, undo/redo history and file metadata.

use crate::text_ops::{Edit, Sel};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

const UNDO_LIMIT: usize = 2000;
const MERGE_WINDOW: Duration = Duration::from_millis(1500);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Where {
    Local(std::path::PathBuf),
    Remote(String),
    Untitled(usize),
    /// A preview tab of the document at this path.
    Preview(String),
}

impl Where {
    pub fn path_string(&self) -> String {
        match self {
            Where::Local(p) => p.to_string_lossy().into_owned(),
            Where::Remote(p) => p.clone(),
            Where::Untitled(n) => format!("Untitled-{n}"),
            Where::Preview(p) => format!("preview:{p}"),
        }
    }
    pub fn file_name(&self) -> String {
        match self {
            Where::Local(p) => p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
            Where::Remote(p) => p.rsplit('/').next().unwrap_or(p).to_string(),
            Where::Untitled(n) => format!("Untitled-{n}"),
            Where::Preview(p) => format!("Preview {}", p.rsplit(['/', '\\']).next().unwrap_or(p)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Insert,
    Delete,
    Other,
}

/// One replaced range in the original text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub start: usize,
    pub removed: String,
    pub inserted: String,
}

impl Part {
    pub fn new(start: usize, removed: String, inserted: String) -> Self {
        Part { start, removed, inserted }
    }
}

struct Change {
    parts: Vec<Part>,
    /// Selections before and after the edit; the primary selection is last.
    before: Vec<Sel>,
    after: Vec<Sel>,
    kind: Kind,
    at: Instant,
}

pub struct Doc {
    pub loc: Where,
    pub text: String,
    pub crlf: bool,
    pub use_tabs: bool,
    pub tab_size: usize,
    pub lang: &'static crate::lang::Lang,
    /// tree-sitter grammar for coloring, if one is installed for this file type.
    pub grammar: Option<&'static crate::syntax::Grammar>,
    /// Highlight spans for `text` (may lag one edit behind until the next highlight pass).
    pub spans: Vec<crate::syntax::Span>,
    pub read_only: bool,
    /// Shown instead of the editor (binary file, loading, error).
    pub message: String,
    saved_hash: u64,
    undo: Vec<Change>,
    redo: Vec<Change>,
    /// Bumped on every text change; `spans_rev` is the revision the spans were computed for.
    pub rev: u64,
    pub spans_rev: u64,
    /// All cursors/selections, primary last.
    pub sels: Vec<Sel>,
}

pub fn hash_text(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn floor_char(text: &str, mut p: usize) -> usize {
    p = p.min(text.len());
    while !text.is_char_boundary(p) {
        p -= 1;
    }
    p
}

/// Sort, clamp and merge overlapping selections; duplicates collapse to one.
pub fn normalize_sels(text: &str, sels: Vec<Sel>) -> Vec<Sel> {
    let mut sels: Vec<Sel> = sels
        .into_iter()
        .map(|s| Sel::new(floor_char(text, s.anchor), floor_char(text, s.cursor)))
        .collect();
    sels.sort_by_key(|s| (s.start(), s.end()));
    let mut out: Vec<Sel> = Vec::new();
    for s in sels {
        if let Some(last) = out.last_mut() {
            if s.start() <= last.end() {
                if s.is_empty() && !last.is_empty() {
                    continue; // a caret inside a selection disappears
                }
                let (a, b) = (last.start(), last.end().max(s.end()));
                *last = if s.cursor >= s.anchor { Sel::new(a, b) } else { Sel::new(b, a) };
                continue;
            }
            if s.is_empty() && last.is_empty() && s.start() == last.start() {
                continue;
            }
        }
        out.push(s);
    }
    if out.is_empty() {
        out.push(Sel::caret(0));
    }
    out
}

impl Doc {
    pub fn new(loc: Where, raw: String) -> Self {
        let crlf = raw.contains("\r\n");
        let text = if crlf { raw.replace("\r\n", "\n") } else { raw };
        let use_tabs = detect_tabs(&text);
        let lang = crate::lang::detect(&loc.file_name());
        let saved_hash = hash_text(&text);
        let mut d = Doc {
            loc,
            text,
            crlf,
            use_tabs,
            tab_size: 4,
            lang,
            grammar: None,
            spans: Vec::new(),
            read_only: false,
            message: String::new(),
            saved_hash,
            undo: Vec::new(),
            redo: Vec::new(),
            sels: vec![Sel::default()],
            rev: 0,
            spans_rev: u64::MAX,
        };
        if !d.loc.file_name().is_empty() {
            d.detect_grammar();
        }
        d
    }

    pub fn placeholder(loc: Where, message: &str) -> Self {
        let mut d = Doc::new(loc, String::new());
        d.read_only = true;
        d.message = message.to_string();
        d
    }

    pub fn sel(&self) -> Sel {
        self.sels.last().copied().unwrap_or_default()
    }

    pub fn set_sel(&mut self, s: Sel) {
        self.sels = vec![s];
    }

    pub fn set_sels(&mut self, sels: Vec<Sel>) {
        self.sels = normalize_sels(&self.text, sels);
    }

    /// Pick the grammar from the file name, falling back to the language mode's name.
    pub fn detect_grammar(&mut self) {
        let reg = crate::syntax::registry();
        let by_name = reg.by_file_name(&self.loc.file_name());
        self.grammar = by_name.or_else(|| reg.by_lang_name(self.lang.name));
        self.spans.clear();
    }

    pub fn lang_name(&self) -> &str {
        match self.grammar {
            Some(g) if std::ptr::eq(self.lang, &crate::lang::PLAIN) => &g.name,
            _ => self.lang.name,
        }
    }

    pub fn comment_token(&self) -> &str {
        match self.grammar {
            Some(g) if self.lang.comment.is_empty() => &g.comment,
            _ => self.lang.comment,
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.message.is_empty() && hash_text(&self.text) != self.saved_hash
    }

    pub fn mark_saved(&mut self, hash: u64) {
        self.saved_hash = hash;
    }

    pub fn current_hash(&self) -> u64 {
        hash_text(&self.text)
    }

    pub fn bytes_for_save(&self) -> Vec<u8> {
        if self.crlf { self.text.replace('\n', "\r\n").into_bytes() } else { self.text.clone().into_bytes() }
    }

    pub fn indent_unit(&self) -> String {
        if self.use_tabs { "\t".into() } else { " ".repeat(self.tab_size) }
    }

    /// Apply one of our own edits (shortcuts) to the primary selection.
    pub fn apply(&mut self, e: &Edit) {
        let part = Part::new(e.start, self.text[e.start..e.end].to_string(), e.insert.clone());
        self.apply_multi(vec![part], vec![e.sel], Kind::Other, false);
    }

    /// Replace every selection with `text` (typing, IME, paste), keeping one undo step.
    pub fn insert_text(&mut self, text: &str) {
        let edits: Vec<Edit> = self
            .sels
            .iter()
            .map(|s| Edit { start: s.start(), end: s.end(), insert: text.to_string(), sel: Sel::caret(s.start()) })
            .collect();
        let (parts, mut after) = crate::text_ops::edits_to_parts(&self.text, &edits);
        for a in &mut after {
            *a = Sel::caret(a.cursor + text.len());
        }
        let parts = parts.into_iter().map(|(s, r, i)| Part::new(s, r, i)).collect();
        self.apply_multi(parts, after, Kind::Insert, true);
    }

    /// Apply a set of non-overlapping replacements computed against the current text.
    pub fn apply_multi(&mut self, mut parts: Vec<Part>, after: Vec<Sel>, kind: Kind, mergeable: bool) {
        parts.sort_by_key(|p| (p.start, p.start + p.removed.len()));
        parts.dedup_by(|a, b| a.start == b.start && a.removed == b.removed && a.inserted == b.inserted);
        let mut clean: Vec<Part> = Vec::new();
        let mut end = 0;
        for p in parts {
            if !clean.is_empty() && p.start < end {
                continue; // overlapping edit: keep the first one
            }
            end = p.start + p.removed.len();
            clean.push(p);
        }
        // Map each start to its position after the edits before it, so the parts can be
        // applied left to right (and undone right to left) with stable offsets.
        let mut delta: isize = 0;
        for p in clean.iter_mut() {
            p.start = (p.start as isize + delta).max(0) as usize;
            delta += p.inserted.len() as isize - p.removed.len() as isize;
        }
        let before = self.sels.clone();
        for p in &clean {
            self.text.replace_range(p.start..p.start + p.removed.len(), &p.inserted);
        }
        self.rev += 1;
        let after = normalize_sels(&self.text, after);
        let merge = mergeable && clean.len() == 1 && before.len() == 1 && after.len() == 1;
        self.push(Change { parts: clean, before, after: after.clone(), kind, at: Instant::now() }, merge);
        self.sels = after;
    }

    fn push(&mut self, c: Change, mergeable: bool) {
        self.redo.clear();
        if mergeable {
            if let Some(last) = self.undo.last_mut() {
                let recent = c.at.duration_since(last.at) < MERGE_WINDOW;
                let word_break = c.parts[0].inserted.contains('\n')
                    || (last.parts[0].inserted.ends_with(' ') && !c.parts[0].inserted.starts_with(' '));
                if recent && last.kind == c.kind && !word_break && last.parts.len() == 1 {
                    let (l, p) = (&mut last.parts[0], &c.parts[0]);
                    if c.kind == Kind::Insert && p.start == l.start + l.inserted.len() {
                        l.inserted.push_str(&p.inserted);
                        last.after = c.after;
                        last.at = c.at;
                        return;
                    }
                    if c.kind == Kind::Delete && p.start + p.removed.len() == l.start {
                        l.removed.insert_str(0, &p.removed);
                        l.start = p.start;
                        last.after = c.after;
                        last.at = c.at;
                        return;
                    }
                    if c.kind == Kind::Delete && p.start == l.start {
                        l.removed.push_str(&p.removed);
                        last.after = c.after;
                        last.at = c.at;
                        return;
                    }
                }
            }
        }
        self.undo.push(c);
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
    }

    /// Stop merging the next typed characters into the previous undo step (cursor moved, etc).
    pub fn break_merge(&mut self) {
        if let Some(last) = self.undo.last_mut() {
            last.kind = Kind::Other;
        }
    }

    pub fn undo(&mut self) -> Option<Vec<Sel>> {
        let c = self.undo.pop()?;
        for p in c.parts.iter().rev() {
            self.text.replace_range(p.start..p.start + p.inserted.len(), &p.removed);
        }
        self.rev += 1;
        let sels = c.before.clone();
        self.redo.push(c);
        self.sels = sels.clone();
        Some(sels)
    }

    pub fn redo(&mut self) -> Option<Vec<Sel>> {
        let c = self.redo.pop()?;
        for p in &c.parts {
            self.text.replace_range(p.start..p.start + p.removed.len(), &p.inserted);
        }
        self.rev += 1;
        let sels = c.after.clone();
        self.undo.push(c);
        self.sels = sels.clone();
        Some(sels)
    }
}

fn detect_tabs(text: &str) -> bool {
    let (mut tabs, mut spaces) = (0, 0);
    for line in text.lines().take(2000) {
        if line.starts_with('\t') {
            tabs += 1;
        } else if line.starts_with("  ") {
            spaces += 1;
        }
    }
    tabs > spaces
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_merges_and_undoes() {
        let mut d = Doc::new(Where::Untitled(1), String::new());
        d.insert_text("a");
        d.insert_text("b");
        d.insert_text(" ");
        d.insert_text("c");
        assert!(d.is_dirty());
        assert_eq!(d.undo(), Some(vec![Sel::caret(3)]));
        assert_eq!(d.text, "ab ");
        assert_eq!(d.undo(), Some(vec![Sel::caret(0)]));
        assert_eq!(d.text, "");
        assert!(!d.is_dirty());
        d.redo();
        d.redo();
        assert_eq!(d.text, "ab c");
    }

    #[test]
    fn multibyte_diff() {
        let mut d = Doc::new(Where::Untitled(1), "한글".into());
        d.set_sels(vec![Sel::caret(6)]);
        d.insert_text("!");
        d.undo();
        assert_eq!(d.text, "한글");
    }

    #[test]
    fn multi_carets_insert_and_undo() {
        let mut d = Doc::new(Where::Untitled(1), "abc".into());
        d.set_sels(vec![Sel::caret(3), Sel::caret(0)]);
        d.insert_text("X");
        assert_eq!(d.text, "XabcX");
        assert_eq!(d.sels, vec![Sel::caret(1), Sel::caret(5)]);
        d.undo();
        assert_eq!(d.text, "abc");
        d.redo();
        assert_eq!(d.text, "XabcX");
    }

    #[test]
    fn normalize_merges_overlaps() {
        let t = "abcdef";
        let s = normalize_sels(t, vec![Sel::new(0, 2), Sel::new(1, 4), Sel::caret(3), Sel::caret(3)]);
        assert_eq!(s, vec![Sel::new(0, 4)]);
        let s = normalize_sels(t, vec![Sel::caret(5), Sel::caret(1)]);
        assert_eq!(s, vec![Sel::caret(1), Sel::caret(5)]);
        let s = normalize_sels(t, vec![Sel::caret(6), Sel::caret(0)]);
        assert_eq!(s, vec![Sel::caret(0), Sel::caret(6)]);
    }

    #[test]
    fn crlf_roundtrip() {
        let d = Doc::new(Where::Untitled(1), "a\r\nb".into());
        assert_eq!(d.text, "a\nb");
        assert_eq!(d.bytes_for_save(), b"a\r\nb");
    }
}
