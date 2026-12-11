# Roadmap

Decisions and deferred work, so nothing gets lost between sessions.

## Deferred

### Remote agent (rcode-server)
Small Rust binary uploaded over SFTP to `~/.rcode-server/<version>/` on connect, started over an SSH exec channel, speaking a request/response protocol over stdin/stdout. Falls back to plain SFTP when it cannot run (noexec home, policy).
1. Move file read/write/list to the agent (one round trip per request instead of open/stat/read/close).
2. Run search on the remote with the same in-process engine as local search (no `rg` needed there).
3. Later: file watching (explorer auto refresh), remote CPU/memory, formatter runs, terminal.
Build per remote arch (linux x86_64, aarch64) with zig.

### Formatter (Shift+Alt+F)
Run an external formatter on demand (ruff/black for Python, rustfmt, prettier...). Never always-on. For remote files, run it on the remote host.

### Font rendering
The editor now uses one rendering path with measured cell metrics (carets, selections and glyphs share it). Text still goes through the software renderer, which has no ClearType; if it still looks rough, compare the OpenGL (femtovg) renderer selectable by env var.

### Faster remote file open
Until the agent exists: read files over an exec channel (`cat`) in one round trip instead of SFTP open/stat/read/close.

## Done
- VS Code layout, keybindings, quick open, palette, find/replace, explorer, tabs
- Remote-SSH over SFTP with ~/.ssh/config hosts
- Hangul IME shortcut mapping
- tree-sitter highlighting with runtime-loaded grammars
- Search view (Ctrl+Shift+F), title bar CPU/memory meter
- Extension host + Extensions view, Markdown Preview extension
- Remote shell in the terminal (SSH PTY) and one-round-trip remote file reads (exec cat, SFTP fallback)
- Multi-caret editor (custom renderer + hidden IME/clipboard input): Ctrl+D, Ctrl+Shift+L, Ctrl+Alt+Up/Down, Alt+click, Shift+arrows, multi-caret undo/redo
