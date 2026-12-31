# Engawa TODO / Roadmap

Roadmap based on the current codebase (post `d9d84c1`) and the Astra review:
Engawa should become a programmable, Acme-inspired file manager whose core
unit is a **collection of files from any source**, operated on through one
shared command/dispatch/operation pipeline.

## Done

- [x] Acme-style columns, panels, command bars, drag/resize/swap chords, scrollbars, terminal emulation
- [x] Directory browsing: history/location memory, sorting, filtering, Places, path completion, type-ahead, inline rename, preview
- [x] Unified file scope across Directory / File Set / Search: explicit selection → cursor item; never implicit whole set / all results
- [x] Explicit whole File Set operations report scope and count (`export`, `clear`, set algebra)
- [x] Unified `FileOperationPlan` for `cp`/`mv`/`rm`, drag move/copy/link, and paste; dangerous confirmations list scope/count/objects/target
- [x] Hidden selected search results are ignored and reported; hidden-only selections are refused
- [x] File Sets: add/remove, union/intersect/exclude, persistence, search/directory conversion, Scheme file predicates
- [x] `HeadlessSession` / headless context for automation and rendered-frame tests
- [x] Contextual Help, command metadata, hover hints for drag squares/window strip, narrow layout wrapping
- [x] Basic IPC request/response boundary and shared Steel Scheme runtime

## Phase 1 — Core architecture (priority: highest)

### 1. Unified command dispatch + keymap foundation
- [x] Central command dispatcher carrying `ActionSource` (`CommandBar`, `Shortcut`, `Mouse`, `Scheme`, `Ipc`, `Headless`, `Internal`)
- [x] Central preconditions (e.g. WDired edit guard) and consistent error reporting
- [x] Command availability query for current context/scope (`CommandAvailability`)
- [x] Command hover description + unavailable reason in command bars; unavailable commands dimmed in Use mode
- [x] Configurable `Keymap`: scopes, normalized chords, default bindings, `bind-key` Scheme entry
- [x] Route command-style shortcuts through the keymap (global + panel scopes)
- [ ] Show/update shortcut hints from keymap or Help

### 2. Resource / Buffer / Panel boundaries
- [x] Define a lightweight `FileView` contract shared by Directory / Search / File Set (visible paths, cursor, unified selection, optional filter, refresh, open target)
- [x] Route app busy/selection/scope/activation, preview follow/sync, and refresh through `FileView` (`src/file_view.rs`) while keeping panel-specific behavior local
- [ ] Separate resource state from panel presentation where practical (shared directory views, multiple views on one directory)
- [ ] Keep panel-specific behavior/state local; avoid a heavy inheritance hierarchy

### 3. Split large modules (incremental)
- [ ] Split `src/app.rs` into focused modules (dispatch, input/keymap, mouse/drag, rendering, modals/prompts, operations)
- [ ] Split `src/panels.rs` by panel family while preserving `LogicalBuffer` reuse
- [ ] Keep tests and public API stable; single crate until boundaries settle

### 4. File operation reliability
- [x] Check free disk space before copy/move when estimate is available (`GetDiskFreeSpaceExW` on Windows)
- [x] Cross-volume move failure preserves source (copy → verify → only then delete source)
- [x] Detect same source/destination and copying/moving a directory into its own descendant
- [x] Handle symlinks/junctions explicitly in copy/delete/verify (copy links as links, never follow/delete target)
- [x] Per-source task records and contextual failure messages; plan entries carry source snapshot metadata
- [x] Batch conflict handling UI (`O` = overwrite all, `K` = skip all remaining conflicts)
- [x] External-modification consistency: directory entry metadata signature polling (files up to 1024 entries) + File Set existence polling + refresh after task completion
- [x] Post-copy verification (written byte length, recursive destination tree/link verification)
- [ ] Safer conditional undo for move/copy (refuse if target changed)
- [ ] Operation Plan panel for complex plans (review/edit/skip before apply)
- [ ] Task retry / details / remaining-time / speed / disk-aware scheduling

### 5. Mouse & interaction consistency
- [ ] Decide/preset left-drag semantics (current left=move vs copy-first preset), configurable via Scheme
- [ ] Panel border vs drag-square responsibility: square reorders/swaps/balances, separators resize
- [ ] Panel square extra actions: double-click maximize/restore, middle-click collapse/expand
- [ ] Consistent drag target drops: Terminal/Editor/REPL/command names accept paths where safe

## Phase 2 — Everyday file manager

- [x] Persistent **Preview** panel: Follow / Pin / Manual modes; does not steal focus (`preview`, `pin`, `follow`, `F3`)
  - [x] Text files, directory overview, binary hex dump, symlink/missing metadata
  - [x] JSON pretty-printing, CSV/TSV aligned tables, PNG/GIF/BMP/JPEG/WebP metadata, ZIP central-directory listing
  - [ ] PDF/executable summary, archive content extraction/decompression, richer image/CSV rendering
- [x] Follow preview updates as the source Directory/File Set/Search cursor changes; no focus theft
- [x] Preview content/mode/source persists with layout; dropping/opening a file on Preview switches to Manual
- [x] Richer Search results: line/column, matching-line snippets, highlighted matches, `case`/`regex` options, `Files` vs `Matches` views (`view`), and Enter/click jumps to the editor at line/column
- [x] Quick command selector (`Ctrl+Shift+P` / `more`): fuzzy filtering, metadata summaries, keymap shortcuts, context availability reasons, dispatcher `Picker` source
- [x] Quick file locate (`Ctrl+P` / `locate`): background bounded root scan, relative-path fuzzy filtering, open file/navigate directory, mouse/keyboard modal controls
- [ ] Properties panel (path, size, timestamps, permissions, links, hash) and Disk Usage panel
- [ ] Archive browsing (ZIP initially, optional 7-Zip integration)
- [ ] Native Windows file clipboard (`CF_HDROP`) alongside text path clipboard; cross-app drag/drop
- [ ] Operation log/undo improvements, task retry/details/ETA/speed

## Phase 3 — Unique File Set capabilities

- [ ] Named File Sets (`+Release`, `+BuildArtifacts`, ...)
- [ ] Dynamic Query panel (ext:/size:/modified:/name:/content:) with freeze-to-File-Set
- [ ] Shelf panel (special File Set staging area)
- [ ] Set operations: `dedup`, `unique`, `missing`, `resolve`, `group`, `stats`, `parents`, `flatten`, `pipe`
- [ ] File and directory Compare panel with selective sync
- [ ] Scheme Hooks (`directory-opened`, `selection-changed`, `task-finished`, `file-saved`)
- [ ] Contextual command bars / append-only contextual commands
- [ ] Advanced batch rename workflows
- [ ] Named workspace layouts and persistence presets

## Phase 4 — Open extension surface

- [ ] `engawactl` CLI for running Engawa
- [ ] Pipe support (`files`, `output`) with NUL/JSON-safe interfaces
- [ ] Stable IPC protocol + external program panel creation
- [ ] Scheme declarative custom panels (Text/Selectable List/Table/Tree/File Set/Progress)
- [ ] Terminal shell integration: `send`, `cwd`, `follow`, `cd`
- [ ] Git integration (changed files → File Set, diff, history)
- [ ] External previewers / versioned extension API

## Phase 5 — Wider resources

- [ ] Archive provider (zip, etc.) as directory-like resources
- [ ] SFTP / network filesystems
- [ ] Virtual directories / Git revisions
- [ ] Other custom Resource providers

## Explicitly deferred (for now)

- Full LSP / debugger / full Markdown renderer / embedded web browser
- Complex recursive window manager / full Vim modal emulation
- Full Git GUI client / plugin marketplace / multiple scripting languages
- Built-in AI chat UI (prefer IPC + external agents)
- Large numbers of new default menu items

## Current focus

Completed Phase 1 slices 1–2 (dispatch/keymap/availability and file-operation
reliability) and Phase 2 items for the persistent Preview panel
(Follow/Pin/Manual, text/JSON/CSV/image/ZIP/directory/hex previews, F3,
layout persistence) plus richer Search results (match line/column snippets,
highlighting, case/regex modes, Files/Matches views, editor jumps).
Completed the lightweight `FileView` contract (`src/file_view.rs`) and routed
unified scope, selection commands, activation, preview follow/sync, and refresh
through it. Added the quick command selector (`more` / `Ctrl+Shift+P`) and
quick file locator (`locate` / `Ctrl+P`) with shortcuts/availability hints and
a bounded background path scanner (`src/quick_pick.rs`). Next: remaining Phase 1
architecture work (separate resource state from panel presentation, incremental
split of `app.rs`/`panels.rs`, Operation Plan panel) or Properties/Disk Usage
panels and archive browsing.
