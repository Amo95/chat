# Architectural Decisions

> ADR entries explain WHY — not what was built, but why it was built that way.

## Embed SQLite Migrations Without an ORM (`rusqlite` + `build.rs`)
**Date:** 2026-11-21
**Why:** Keep persistence self-contained with WAL mode, FTS5 trigram search (`block_text`), incremental block hashing, and explicit forward-compatibility guards (refusing to overwrite databases created by newer builds).
**Why (inferred):** `src/store/migrations.rs` documents checksum verification, single-transaction startup upgrades, and newer-build protection; no ORM is used in `Cargo.toml`.
**Tradeoffs:** Schema changes require immutable timestamped SQL files (`scripts/new-migration.sh`) and manual `after` hooks for data backfills.
**Alternatives considered:** — not determinable from git history

## Isolate Agent Protocol Behind Plain `Command`/`Event` Types
**Date:** 2026-12-06
**Why:** Decouple `model.rs` and `workspace/` from `agent-client-protocol` crate specifics so multiple adapters (Claude Code, Codex, Antigravity) and `scripts/mock-agent.py` share one fold model and handoff flow.
**Why (inferred):** `src/agent.rs` header states "The protocol's types stop here; the rest of the app sees only the plain commands and events below"; commit `f649ead` ("feat(model): upgrade agent handoff, queue tray state, and context audits").
**Tradeoffs:** Requires mapping/translating ACP updates in `src/agent.rs` (2,748 lines).
**Alternatives considered:** — not determinable from git history

## Self-Hosted Stdio MCP Tooling Over Unix Socket (`--worktree-tool`)
**Date:** 2026-12-06
**Why:** Allow spawned agent subprocesses to update thread state (`set_worktree`, `set_title`), open prototype canvases, and spawn/collect subtasks without exposing a TCP port or embedding an in-process HTTP server.
**Why (inferred):** `src/worktree_tool.rs` header notes the binary re-invokes itself as `chat --worktree-tool` and forwards validated requests over a Unix socket to the running app.
**Tradeoffs:** Requires managing a Unix socket lifecycle (`worktree_tool::cleanup` on quit) and keeping the MCP schema in sync with `ClientMessage`.
**Alternatives considered:** — not determinable from git history

## Standalone `chat-bridge` Staticlib for iOS Over `iroh`
**Date:** 2026-12-06
**Why:** Provide end-to-end encrypted Mac–iPhone connectivity (direct or relayed) without running a public server, while keeping the iOS Rust build (`mobile/bridge/Cargo.toml` with `[workspace]`) isolated from Mac GPUI dependencies.
**Why (inferred):** `mobile/bridge/Cargo.toml` comments "Built on its own, apart from the Mac app", and `src/remote.rs` / `mobile/README.md` describe key-based `iroh` dialing with `chat/remote/1` ALPN.
**Tradeoffs:** Requires rebuilding `mobile/ChatBridge.xcframework` via `./mobile/scripts/build-bridge.sh` whenever `mobile/bridge/` changes and maintaining a manual C ABI (`chat_bridge.h`).
**Alternatives considered:** — not determinable from git history

## HTML/CSS Prototype Canvases Instead of Native Simulator Previews
**Date:** 2026-12-06
**Why:** Rendering HTML/CSS artboards with standard `<a href>` links in a webview (`src/canvas.rs`, `src/workspace/prototype.rs`) is faster than compiling native simulator builds and lets the board derive flow arrows directly from links.
**Why (inferred):** `src/canvas/prototype.md` explicitly states native simulator builds are "slow, and HTML can look native", and `src/canvas.rs` notes flow arrows and Play mode read the same links so they cannot disagree.
**Tradeoffs:** Prototypes are static HTML/CSS/JS approximations rather than live native views.
**Alternatives considered:** Native Xcode/SwiftUI/Android Studio simulator screenshots (rejected in `src/canvas/prototype.md`).
