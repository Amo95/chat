# Patterns

## Naming Conventions
- Files: `snake_case.rs` for Rust modules (`src/git_watch.rs`, `src/workspace/git_panel.rs`), `PascalCase.swift` for iOS SwiftUI views/models (`mobile/Chat/ThreadView.swift`), timestamped `YYYYMMDDHHMMSS_name.sql` for migrations.
- Classes/types: `PascalCase` structs and enums (`Workspace`, `ThreadState`, `AgentSpec`, `PStackPhase`).
- Functions/methods: `snake_case` in Rust; `camelCase` in Swift (`mobile/Chat/`).
- Variables/env: `SCREAMING_SNAKE_CASE` constants and `CHAT_*` env overrides.

## Folder Conventions
- `src/workspace/` holds all GPUI UI submodules (`chat.rs`, `chrome.rs`, `side.rs`, `panes.rs`, `git_panel.rs`, `history.rs`, `e2e/`, etc.) as private submodules of `src/workspace.rs`.
- `migrations/` at repo root holds immutable SQLite migrations; `build.rs` compiles them into the binary in timestamp order.
- `mobile/` is self-contained: `mobile/bridge/` has its own `[workspace]` `Cargo.toml` separate from the root crate so iOS builds independently.
- `.chat/canvases/<name>/` inside user projects stores prototype canvases (`canvas.json`, `tokens.css`, `kit.css`, `screens/*.html`) with a local `.gitignore`.

## Recurring Code Patterns
- Error handling: `anyhow` and `rusqlite::Result` / `Result<T, String>` in core logic; bounded output tails (e.g., `PUSH_OUTPUT_TAIL`, `PROVE_OUTPUT_TAIL_BYTES`) prevent unbounded memory growth from subprocess stderr/stdout.
- Async & concurrency: GPUI `cx.spawn` / `futures::channel::mpsc` for UI-bound streams; `tokio` multi-thread runtime for `iroh` remote access (`src/remote.rs`, `mobile/bridge/src/lib.rs`); background `Mutex<Connection>` writer in `src/store.rs`.
- Protocol isolation: ACP types stay confined to `src/agent.rs`, which emits plain `Event`s; `src/remote.rs` frames newline-delimited JSON with `MAX_LINE` caps (8 MiB on Mac, 16 MiB in `chat-bridge`).
- Persistence & caching: `OnceLock<Mutex<HashMap<...>>>` for bounded in-memory caches (`context_pack.rs`); FNV-1a checksums for SQLite migration verification (`src/store/migrations.rs`).
- Platform-specific code: `#[cfg(target_os = "macos")]` guards Keychain, Cocoa/AppKit notifications, and `security-framework` usage, with file-based fallbacks when `CHAT_CONFIG_DIR` is set.

## Co-Change Coupling (Git History)
Top co-changed pairs from `coupling_report.py` (61 commits scanned, 104 source files):

| File A | File B | Coupling Signal |
|---|---|---|
| `src/workspace/composer_keys.rs` | `src/workspace/points.rs` | Co-changed in 2 commits (Jaccard: 1.0) |
| `src/workspace.rs` | `src/workspace/chrome.rs` | Co-changed in 21 commits (Jaccard: 0.7241) |
| `src/workspace/e2e/agent_handoff.rs` | `src/workspace/e2e/queue_tray.rs` | Co-changed in 2 commits (Jaccard: 0.6667) |
| `src/canvas/viewer.js` | `src/workspace/prototype.rs` | Co-changed in 2 commits (Jaccard: 0.6667) |
| `src/main.rs` | `src/workspace.rs` | Co-changed in 19 commits (Jaccard: 0.6552) |
| `src/workspace.rs` | `src/workspace/chat.rs` | Co-changed in 19 commits (Jaccard: 0.6333) |
| `src/model.rs` | `src/workspace/chrome.rs` | Co-changed in 16 commits (Jaccard: 0.6154) |
| `src/settings.rs` | `src/workspace/preferences.rs` | Co-changed in 11 commits (Jaccard: 0.6111) |
| `src/settings.rs` | `src/workspace/chat.rs` | Co-changed in 14 commits (Jaccard: 0.6087) |
| `src/main.rs` | `src/workspace/side.rs` | Co-changed in 14 commits (Jaccard: 0.6087) |

## Testing Conventions
- Unit tests live inline in `#[cfg(test)] mod tests` within each Rust source file.
- End-to-end UI tests live in `src/workspace/e2e.rs` and `src/workspace/e2e/*.rs`, using GPUI `TestAppContext`/`VisualTestContext`, temporary git fixtures, and `scripts/mock-agent.py` (with `rust-analyzer` / `clangd` where installed).

## Anti-Patterns Observed
- Large monolithic files: `src/model.rs`, `src/workspace.rs`, `src/workspace/e2e.rs`, and `src/agent.rs` concentrate many responsibilities and drive high co-change coupling.
