# Changelog

## 2026-12-10 — Right-sidebar Companion Repos broker, cached L0 index, headless doc indexing, and per-repo Git refresh
- Added `src/companion.rs` and wired MCP tools (`companion_repo_overview`, `query_companion_repo`, `delegate_companion_edit`) in `src/worktree_tool.rs` when companion folders are attached, plus lean ~45-token-per-repo session priming in `src/agent.rs`.
- Added mtime-keyed `L0_FILE_CACHE`, `warm_l0_index`, and external `~/.codebase-indexer/repos/<slug>/docs` support in `src/codebase_index.rs`, plus headless non-polluting background doc generation (`run_headless_doc_index`).
- Upgraded `folders_section` in `src/workspace/side.rs` into a `Workspace` + `Companion Repos` section with a quick-pick popover (registered projects + auto-discovered sibling Git repos), live readiness pills (`Warming`, `L0`, `Docs`, `Indexing…`, `Stale`), and hot session root reconnection in `src/workspace.rs`.
- Scoped `src/git_watch.rs` and `refresh_git_for_roots` in `src/workspace/git_panel.rs` to only re-poll and invalidate changed repository roots.

## 2026-12-09 — Thread pinning, project emojis, theme presets, effort slider, and composer list controls
- Returned index docs to `main` (`b862d674c3e9`) after skipping the `merge/upstream-refactor` structural merge.
- Added SQLite migration `migrations/20261209094800_pin_threads.sql` (`pinned_at` on `threads`) and sidebar pinned-thread/project-emoji support (`src/model.rs`, `src/store.rs`, `src/settings.rs`, `src/workspace/chrome.rs`).
- Added `AppearanceMode`, 9 dark `ThemePreset`s, 8 light `LightThemePreset`s, and live launcher/preferences theme switching (`src/theme.rs`, `src/settings.rs`, `src/workspace/launcher.rs`, `src/workspace/preferences.rs`).
- Updated spring-animated effort slider, snow typing-bounce particles, and composer list continuation/indent controls (`src/workspace/effort.rs`, `src/workspace/snow.rs`, `src/workspace/points.rs`, `src/workspace/composer_keys.rs`, `src/workspace/e2e/borrowed_launcher.rs`).

## 2026-12-08 — Bind Cmd+L to toggle right side panel
- Bound `cmd-l` to `ToggleSide` alongside `cmd-b` for `ToggleThreads`, updated the top-right toggle tooltip to `⌘ L`, and shifted `AddToChat` to `cmd-shift-l` (`src/main.rs`, `src/workspace/chrome.rs`, `src/workspace/chat.rs`, `src/workspace/panes.rs`, `src/workspace/e2e.rs`).

## 2026-12-08 — Anytime fresh-thread handoff and handoff with note from context shelf
- Added anytime fresh-thread handoff (instant compact digest or agent-authored handoff note, idle or mid-turn) to the composer context shelf, agent picker, Budget side panel, and Command Launcher (`src/model.rs`, `src/workspace.rs`, `src/workspace/chat.rs`, `src/workspace/side.rs`, `src/workspace/launcher.rs`, `src/workspace/e2e/agent_handoff.rs`).

## 2026-12-08 — Browser options in Open with menu for HTML files
- Added installed browser discovery led by the macOS default browser (`NSWorkspace` + `KNOWN_BROWSERS`) and grouped `Browsers` / `Editors` sections in Open with menus for `.html`, `.htm`, and `.xhtml` files (`src/editors.rs`, `src/workspace/chrome.rs`, `src/workspace/e2e.rs`).

## 2026-12-08 — Smart-focus notification system, distinct sounds, and in-app toast stack
- Added OpenCode-style notification categories (`Done`, `Attention`, `Error`), 12 macOS `NSSound` presets plus mute, per-category toggles/pickers/preview controls, smart-focus banner suppression on the active visible thread, and stacked clickable in-app toast cards (`src/settings.rs`, `src/notify.rs`, `src/workspace/notifications.rs`, `src/workspace/preferences.rs`, `src/workspace.rs`, `src/workspace/remote.rs`, `src/workspace/chrome.rs`, `src/workspace/e2e.rs`).

## 2026-12-07 — Initial index
- First scan of codebase at HEAD `c2d538f4254e` (101 source files, 3,186,453 bytes, max depth 4)
- Generated `architecture.md`, `implementation.md`, `patterns.md`, `decisions.md`
