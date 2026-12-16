# Technical Architecture

Chat is a native macOS desktop IDE built with Rust (edition 2024, MSRV 1.88) and GPUI, paired with a SwiftUI iOS companion app (`mobile/Chat/`) backed by a Rust static library (`mobile/bridge/`).

## System Overview

| Component | Location | Role |
|---|---|---|
| Desktop entry point | `src/main.rs` | Boots GPUI `Application`, menus, keybindings, and `--worktree-tool` MCP dispatch |
| Workspace UI | `src/workspace.rs`, `src/workspace/*` | Views for chat, composer, sidebar, diffs, terminal, commit graph, prototypes, and launcher |
| Agent bridge | `src/agent.rs`, `src/agent/` | Spawns ACP subprocesses over stdio and translates protocol events into `Command`/`Event` |
| Domain & persistence | `src/model.rs`, `src/store.rs`, `migrations/` | Lazy-loaded `Project`/`Thread`/`Block` state backed by SQLite WAL and FTS5 trigram search |
| Git & commit graph | `src/git.rs`, `src/git/`, `src/git_watch.rs`, `src/graph.rs` | NUL-delimited git CLI wrappers, `.gitignore`-filtered watcher, and Gitflow lane layout |
| LSP client | `src/lsp/` | Read-only language server integration for symbol hover, go-to-definition, and references |
| Worktree & prototype MCP | `src/worktree_tool.rs`, `src/canvas.rs` | Stdio MCP server (`--worktree-tool`) communicating with `Workspace` over a Unix socket |
| Claude Code `/chat` hook | `src/claude_hook.rs` | `--claude-hook` runs on every Claude Code prompt; on `/chat` it opens a handoff link and blocks the prompt |
| Codebase index & context | `src/codebase_index.rs`, `src/context_pack.rs` | Local repository indexing and cached context-pack generation |
| P-Stack & integrations | `src/pstack.rs`, `src/revisit.rs`, `src/ztk.rs` | P-Stack workflow phases, Revisit UI MCP wiring, and `ztk` telemetry/compression hooks |
| Theming & ambient effects | `src/theme.rs`, `src/settings.rs`, `src/workspace/snow.rs`, `src/workspace/stars.rs` | Light/dark palette presets, linear surface gradients, and hitless GPUI canvas overlays |
| Remote companion | `src/remote.rs`, `mobile/bridge/`, `mobile/Chat/` | Encrypted `iroh` QUIC transport (`chat/remote/1`) between Mac and iPhone |

## Data Flow

1. **Agent turns**: `Workspace` sends a `Command` to `src/agent.rs`, which manages one ACP subprocess per active thread over stdio. Incoming `SessionUpdate` messages map to plain `Event` values folded into `Thread` (`src/model.rs`) and saved incrementally to SQLite (`src/store.rs`).
2. **Agent-to-app tools**: Agent subprocesses launch `chat --worktree-tool`, which exposes `set_worktree`, `set_title`, `prototype_create`, `prototype_open`, and subtask RPCs over a Unix domain socket to `Workspace`.
3. **Git & code navigation**: `git_watch.rs` monitors workspace files and `.git` refs; `git.rs` parses NUL-delimited git status and diffs; `lsp/` queries local language servers read-only for editor navigation.
4. **Remote companion**: `src/remote.rs` serves an `iroh` endpoint (`chat/remote/1`) using keys stored in the macOS Login Keychain (or `remote.json` fallback when `CHAT_CONFIG_DIR` is set), streaming JSON state and media files to paired iOS devices.

## Persistence & Migrations

- Schema migrations live in `migrations/*.sql` and are embedded at compile time by `build.rs`.
- `Store` opens separate main-thread reader and mutex-guarded writer SQLite connections in WAL mode with `PRAGMA foreign_keys = ON`.
- Thread metadata loads on startup while message blocks load lazily and drop after inactivity. Full-text search uses an FTS5 trigram index (`block_text`).
