# Architecture

## Project Type
Native macOS GPUI agent IDE (Rust, edition 2024, MSRV 1.88) with an iOS SwiftUI companion app (`mobile/Chat/`) backed by a Rust staticlib C-ABI bridge (`mobile/bridge/`, crate `chat-bridge`).

## Directory Map
```
chat/
  Cargo.toml              # Main macOS GPUI app crate (`chat`)
  build.rs                # Embeds `migrations/*.sql` into OUT_DIR/migrations.rs
  migrations/             # 9 SQLite schema migrations (WAL + FTS5)
  scripts/                # install-app.sh, mock-agent.py, new-migration.sh
  assets/                 # AppIcon.icns, provider SVGs, screenshot
  src/
    main.rs               # GUI entry point + `--worktree-tool` MCP server dispatch
    agent.rs              # ACP (Agent Client Protocol) subprocess & session bridge
    agent/                # Provider usage helpers (antigravity_usage.rs)
    model.rs              # Core domain model: Project, Thread, Block, TurnRecord
    store.rs              # SQLite persistence + FTS5 trigram search
    store/                # Migration runner (migrations.rs)
    workspace.rs          # Top-level GPUI Workspace entity & actions
    workspace/            # 40+ UI, editor, terminal, git, prototype, e2e submodules
    git.rs, git/          # Local git status/diff/branch/push + commit history
    git_watch.rs          # Filesystem watcher filtered by .gitignore
    graph.rs              # Gitflow-style commit graph lane layout
    lsp/                  # LSP client, registry, server status, UTF-16 positions
    remote.rs             # iroh P2P encrypted remote access transport
    canvas.rs, canvas/    # HTML/CSS prototyping canvas + viewer assets
    codebase_index.rs     # Native project eligibility, mtime-cached L0/L1/L2, context packer
    companion.rs          # Companion repo broker, headless doc indexer, isolated worker edits
    context_pack.rs       # Cached ~800-token project context pack
    pstack.rs             # P-Stack workflow phases (Plan/Patch/Prove/Repair/Polish)
    revisit.rs, ztk.rs    # Local Revisit UI MCP & ztk CLI hook integrations
    worktree_tool.rs      # Stdio MCP server (`--worktree-tool`) over Unix socket
    settings.rs, theme.rs, motion.rs, stats.rs, missions.rs, editors.rs, icons.rs, menu.rs, notify.rs, pasteboard.rs
  mobile/
    Chat/                 # SwiftUI iPhone companion app
    bridge/               # Standalone Rust crate (`chat-bridge`) for iroh C ABI
    Chat.xcodeproj/       # Xcode project
```

## Module Overview
| Module/Package | Purpose |
|---|---|
| `src/main.rs` | Boots GPUI `Application`, menus, keybindings, or dispatches `--worktree-tool` |
| `src/agent.rs` | Spawns ACP agent subprocesses (`npx`, `agy`) and translates protocol events |
| `src/model.rs` | Holds `Project`, `Thread`, `Block`, `TurnRecord`, and turn-folding state |
| `src/store.rs` | SQLite read/writer connections, incremental block saves, FTS5 trigram search |
| `src/workspace.rs` + `src/workspace/` | GPUI views: chat, composer, sidebar, diffs, terminal, commit graph, prototypes, e2e |
| `src/git.rs` + `src/git_watch.rs` + `src/graph.rs` | Git CLI wrappers (NUL-delimited), `.gitignore`-aware FS watch, lane layout |
| `src/lsp/` | Read-only LSP client (`clangd`, `rust-analyzer`, etc.) for go-to-definition/references |
| `src/remote.rs` | iroh `chat/remote/1` QUIC endpoint for paired iPhone companion |
| `src/worktree_tool.rs` | Stdio MCP server for `set_worktree`, `set_title`, `prototype_*`, `*_subtask`, and companion repo tools |
| `src/codebase_index.rs` + `src/companion.rs` + `src/context_pack.rs` | Native mtime-cached L0/L1 indexer, companion repo broker, context packing, and diff summarization |
| `src/pstack.rs` + `src/revisit.rs` + `src/ztk.rs` | P-Stack state machine, Revisit UI MCP wiring, and `ztk` hook/telemetry integration |
| `mobile/bridge/` + `mobile/Chat/` | iOS iroh C-ABI staticlib (`chat-bridge`) and SwiftUI companion UI |

## Execution Entry Map
| Entry Point | Type | Notes |
|---|---|---|
| `src/main.rs:main` | GUI | Opens 1440x900 GPUI window (`Workspace` inside `Root`) |
| `src/main.rs:main` (`--worktree-tool`) | CLI / MCP | Runs `worktree_tool::serve` stdio MCP server talking to app over Unix socket |
| `mobile/Chat/ChatApp.swift:ChatApp` | iOS App | SwiftUI `@main` entry point for iPhone companion |
| `mobile/bridge/src/lib.rs` | C ABI | `chat_bridge_*` functions exported as `staticlib` for iOS |
| `mobile/bridge/examples/probe.rs` | CLI | Terminal probe to dial a Mac over iroh |
| `scripts/mock-agent.py` | CLI (Test) | Stand-in ACP agent for E2E tests |

## Data Flow
1. **Agent turns:** `Workspace` sends a `Command` to `src/agent.rs`, which spawns/communicates with an ACP subprocess over stdio. Incoming ACP `SessionUpdate`s become plain `Event`s folded into `Thread` (`src/model.rs`) and persisted incrementally to SQLite (`src/store.rs`).
2. **Agent-to-app MCP tools:** Agent subprocesses launch `chat --worktree-tool` (`src/worktree_tool.rs`), which forwards `set_worktree`, `set_title`, `prototype_create`/`prototype_open`, and subtask RPCs over a Unix socket to `Workspace`.
3. **Code review & Git:** `git_watch.rs` watches project folders and `.git` refs; `git.rs` runs NUL-delimited git commands; `lsp/` queries local language servers read-only for symbol navigation in `workspace/panes.rs`.
4. **Remote companion:** `src/remote.rs` accepts iroh `chat/remote/1` streams from paired iPhones running `ChatApp` + `chat-bridge`, exchanging newline-delimited JSON and dedicated media file streams.

## Multi-Layer Context Artifacts
| Artifact | Location | Why It Matters |
|---|---|---|
| Database schema | `migrations/*.sql` (9 files) | Defines `projects`, `threads` (including `pinned_at`), `blocks`, `block_text` (FTS5 trigram), usage stats, missions, context audits, and skill snapshots |
| API contract | `openapi*.yaml` / `openapi*.json` | — not found in scan |
| Runtime topology | `docker-compose*.yml` | — not found in scan |
| C ABI header | `mobile/bridge/include/chat_bridge.h` | Defines the FFI boundary between Swift (`mobile/Chat/`) and Rust (`mobile/bridge/`) |
| Prototype canvas spec | `src/canvas/prototype.md` | Defines `.chat/canvases/<name>/` layout (`canvas.json`, `tokens.css`, `kit.css`, `screens/*.html`) |

## External Dependencies
| Name | Purpose |
|---|---|
| `gpui` (`=0.2.2`), `gpui-component` (`=0.5.0`) | Native GPU-accelerated UI framework, tree-sitter syntax, webview |
| `agent-client-protocol` (`5.5`) | ACP subprocess protocol for Claude Code, Codex, and Antigravity |
| `rusqlite` (`0.40.2`, bundled) | SQLite storage with WAL and FTS5 |
| `iroh` (`1.5`), `tokio` (`1.54.1`) | P2P encrypted QUIC transport for Mac–iPhone companion |
| `alacritty_terminal` (`0.25`) | Embedded terminal emulation |
| `lsp-types` (`0.97`) | Language Server Protocol types |
| `similar` (`2`), `markdown` (`=1.0.0`) | Diffing and Markdown parsing |
| `notify` (`7`), `ignore` (`0.4`) | Filesystem watching and `.gitignore` filtering |
| `security-framework`, `cocoa`, `objc`, `block` | macOS Keychain, notifications, and native Cocoa/AppKit bindings |
