# Implementation

## Entry Points
- `src/main.rs:main` — Initializes GPUI `Application`, theme, terminal keys, global keybindings (`key_bindings()`), app menus, and opens the main `Workspace` window; branches early to `worktree_tool::serve` when invoked with `--worktree-tool`.
- `mobile/Chat/ChatApp.swift:ChatApp` — SwiftUI `@main` entry point for the iOS companion (`RootView`, pairing URL handling, foreground resume).
- `mobile/bridge/src/lib.rs` — Exports the `chat_bridge_*` C ABI (`staticlib`/`rlib`) wrapping `iroh` connections and resumable media fetches.

## Per-Module Breakdown

### Agent Bridge (`src/agent.rs`, `src/agent/antigravity_usage.rs`)
- **Entry point:** `src/agent.rs`
- **Key types/functions:** `AgentSpec` (defaults: Claude Code via `npx @agentclientprotocol/claude-agent-acp`, Codex via `npx @agentclientprotocol/codex-acp`, Antigravity via `agy acp`), `Command`, `Event`, `AuthStatus`, `antigravity_usage` quota reader.
- **Initialization:** Spawns one ACP subprocess per active thread over stdio; injects `revisit-ui` MCP server and guidance (`codebase_index::SESSION_GUIDANCE`, `ztk` guidance) when enabled.
- **Non-obvious logic:** Protocol types stop at `src/agent.rs`; the rest of the app consumes plain `Command`/`Event` enums. Supports session resume and agent handoff with brief generation.

### Domain Model, Persistence & Theming (`src/model.rs`, `src/store.rs`, `src/store/migrations.rs`, `src/theme.rs`, `src/settings.rs`, `migrations/`)
- **Entry point:** `src/model.rs`, `src/store.rs`, `src/theme.rs`
- **Key types/functions:** `Project` (with `PROJECT_EMOJIS` / `default_project_emoji`), `Thread` (`pinned_at` / `is_pinned()`), `ThreadState`, `Block`, `TurnRecord`, `tally()`, `Store`, `migrations::run()`, `AppearanceMode` (`System`/`Light`/`Dark`), `ThemePreset` (9 dark presets), `LightThemePreset` (8 light presets), `ThemeConfig`, `set_theme()`.
- **Initialization:** `build.rs` embeds `migrations/*.sql` (9 files, including `20261209094800_pin_threads.sql`) into `OUT_DIR/migrations.rs`. `Store` opens two SQLite connections (main-thread reader + `Arc<Mutex<Connection>>` writer) with WAL mode and `PRAGMA foreign_keys = ON`.
- **Non-obvious logic:** Only thread metadata loads at startup; thread `blocks` load lazily when opened and drop after inactivity. Block saves diff against prior hashes and update `block_text` (FTS5 trigram) by `(thread << 24) | seq`. Refuses to touch databases with migrations newer than the current binary. `theme::resolve_appearance` overrides system light/dark mode when `AppearanceMode` is set.

### Workspace UI (`src/workspace.rs`, `src/workspace/*`)
- **Entry point:** `src/workspace.rs` (`Workspace::new`)
- **Key modules:** `chat.rs` (transcript, queue tray, image attachments, handoff dividers, context-shelf fresh-thread handoff menu with note support), `chrome.rs` (unified sidebar with pinned threads section, project emoji badges, collapsed icon rail), `side.rs` (Context, Changes, Files, Budget, Skills), `panes.rs` (diff/file viewer, LSP hover/jump), `git_panel.rs` & `history.rs` (branch switcher, push bar, commit graph), `terminal.rs`, `effort.rs` (spring-animated effort slider), `points.rs` & `composer_keys.rs` (smart-newline list continuation, indent/outdent), `launcher.rs` (`Cmd+K` with live theme preview/picker, P-Stack, snow, compact, handoff with note), `prototype.rs` (webview canvas viewer), `notifications.rs` (smart-focus dispatch & in-app toast stack), `self_update.rs`, `preferences.rs` (appearance & theme preset pickers), `remote.rs`, `missions.rs`, `snow.rs` (particle backdrop with typing-bounce physics), `retro_mac.rs`.
- **Initialization:** `Workspace::new` restores settings/DB, wires `Store`, `git_watch`, `remote::Server`, and key actions.
- **Non-obvious logic:** `src/workspace/e2e/` houses GPUI `TestAppContext`/`VisualTestContext` integration suites driving the real `Workspace`.

### Git, Watcher, and Commit Graph (`src/git.rs`, `src/git/history.rs`, `src/git_watch.rs`, `src/graph.rs`)
- **Entry point:** `src/git.rs`
- **Key types/functions:** `Entry`, `history` commit loader/search/diff reader, `git_watch` (`notify` + `ignore::Gitignore`), `graph` (Gitflow lane layout).
- **Non-obvious logic:** Git status parses NUL-delimited output; failing push output is bounded to `PUSH_OUTPUT_TAIL` (64 KiB); `graph.rs` computes per-row lane segments so commit lists virtualize cleanly.

### LSP & Worktree Tooling (`src/lsp/*`, `src/worktree_tool.rs`)
- **Entry point:** `src/lsp/mod.rs`, `src/worktree_tool.rs`
- **Key types/functions:** `lsp::Client`, `lsp::Server`, `lsp::registry::ServerSpec`, `worktree_tool::serve` (`set_worktree`, `set_title`, `prototype_create`, `prototype_open`, `spawn_subtask`, `status_subtask`, `collect_subtask`, `companion_repo_overview`, `query_companion_repo`, `delegate_companion_edit`).
- **Non-obvious logic:** `lsp` is strictly read-only (only reads on-disk files). `worktree_tool` validates paths and forwards `ClientMessage` over a Unix socket to `Workspace`.

### Native Indexer, Companion Broker, Context Pack, P-Stack & Integrations (`src/codebase_index.rs`, `src/companion.rs`, `src/context_pack.rs`, `src/pstack.rs`, `src/revisit.rs`, `src/ztk.rs`, `src/canvas.rs`)
- **Entry point:** Respective module roots.
- **Key types/functions:** `codebase_index::SESSION_GUIDANCE`, `codebase_index::warm_l0_index`, `companion::warm_companion_sync`, `companion::handle_tool_call`, `companion::run_headless_doc_index`, `context_pack::cached_context_pack` (max 3200 bytes / ~800 tokens, keyed by `(root, HEAD)`), `PStackPhase` / `RunPhase` / `PStackRun`, `RevisitStatus`, `ZtkStatus`, `Canvas`.

### Remote Companion (`src/remote.rs`, `mobile/bridge/src/lib.rs`, `mobile/Chat/*`)
- **Entry point:** `src/remote.rs`, `mobile/Chat/ChatApp.swift`
- **Key types/functions:** `remote::ALPN` (`b"chat/remote/1"`), `remote::Saved`, `remote::Device`, `chat_bridge_connect`, `chat_bridge_fetch`, Swift `Store`, `Bridge`, `ThreadView`, `ProjectsView`.
- **Non-obvious logic:** Mac secret key is stored in macOS Login Keychain ("Chat Remote Access") unless `CHAT_CONFIG_DIR` is set or Keychain is unavailable, in which case it falls back to `remote.json`.

## Configuration
| Variable / Property | Default | Purpose |
|---|---|---|
| `CHAT_CONFIG_DIR` | macOS App Support / `$XDG_CONFIG_HOME/chat` | Overrides settings, SQLite DB, and `remote.json` directory |
| `CHAT_THEME` | System appearance | Overrides dark/light appearance (`src/theme.rs`) |
| `CHAT_REDUCE_MOTION` | Unset (`0` = off) | Disables UI animations (`src/motion.rs`) |
| `CHAT_ACP_LOG` | Unset | Enables ACP protocol logging (`src/agent.rs`) |
| `CHAT_LSP_LOG` | Unset | Enables LSP client logging (`src/lsp/client.rs`) |
| `CHAT_INSTALL_DIR` | Default app bundle location | Overrides self-update install target (`src/workspace/self_update.rs`) |
| `REVISIT_UI_MCP_PATH` | `~/Documents/personal/ideas/x-bookmark-idea/ui_mcp.py` | Overrides `revisit-ui` MCP script path (`src/revisit.rs`) |
| `CODEX_HOME` / `CODEX_CONFIG` | `~/.codex` | Inherited/resolved for Codex ACP adapter (`src/agent.rs`) |
| `CLAUDE_CODE_ENABLE_TODO_TOOLS` | Unset | Set/checked when launching Claude ACP adapter (`src/agent.rs`) |
| `CHAT_SIGN_IDENTITY` | `.signing-identity` | Overrides macOS code-signing identity in `scripts/install-app.sh` |
| `CHAT_PAIR_URL`, `CHAT_SWITCH_TO`, `CHAT_RESET_MACS`, `CHAT_OPEN_PROJECT`, `CHAT_OPEN_THREAD`, `CHAT_OPEN_PANEL`, `CHAT_PANEL_TAB` | Unset | Debug-only launch flags for `mobile/Chat/` (`mobile/README.md`) |

## Test Coverage
> Claude-inferred — not a coverage report. Based on `#[cfg(test)]` / `#[test]` scan and `src/workspace/e2e/` inspection.

| Module / Function | Test File |
|---|---|
| `src/agent.rs` (32), `src/agent/antigravity_usage.rs` (8) | Inline `#[cfg(test)]` |
| `src/model.rs` (42), `src/store.rs` (12), `src/store/migrations.rs` (5) | Inline `#[cfg(test)]` |
| `src/git.rs` (26), `src/git/history.rs` (3), `src/git_watch.rs` (3), `src/graph.rs` (5) | Inline `#[cfg(test)]` |
| `src/workspace.rs` (9) + `src/workspace/*` (`points.rs` 19, `effort.rs` 3, `snow.rs` 3, plus 80+ unit tests across submodules) | Inline `#[cfg(test)]` |
| End-to-end Workspace (LSP, handoff, branches, graph, queue tray, prototypes, remote, borrowed launcher) | `src/workspace/e2e.rs` (44) + `src/workspace/e2e/*.rs` (9 submodules, incl. `borrowed_launcher.rs` 2) |
| `src/lsp/*` (30 across 6 files) | Inline `#[cfg(test)]` (includes `clangd` / `rust-analyzer` round trips) |
| `src/canvas.rs` (12), `src/codebase_index.rs` (12), `src/context_pack.rs` (8), `src/pstack.rs` (11) | Inline `#[cfg(test)]` |
| `src/remote.rs` (10), `mobile/bridge/src/lib.rs` (4) | Inline `#[cfg(test)]` |
| `src/settings.rs` (16), `src/editors.rs` (6), `src/stats.rs` (5), `src/missions.rs` (7), `src/worktree_tool.rs` (7), `src/ztk.rs` (5), `src/revisit.rs` (3), `src/motion.rs` (7), `src/notify.rs` (6), `src/icons.rs` (3), `src/theme.rs` (3), `src/menu.rs` (1), `src/pasteboard.rs` (3) | Inline `#[cfg(test)]` |
| `mobile/Chat/*.swift` | — no test found |
