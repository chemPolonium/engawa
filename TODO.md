# Engawa TODO / Roadmap

Roadmap based on the current codebase (after `401f4eb`) and the Astra review
(`astra.mhtml`): Engawa should become a programmable, Acme-inspired file manager
whose core unit is a **collection of files from any source**, operated on
through one shared command/dispatch/operation pipeline.

Product shape: directories, search results, File Sets, Queries, Git and
external tools all produce files; files are selected, previewed, compared,
renamed, copied, moved and passed to external programs through the same
semantics.

## Done

- [x] Acme-style columns, panels, command bars, drag/resize/swap chords, scrollbars, terminal emulation
- [x] Directory browsing: history/location memory, sorting, filtering, Places, path completion, type-ahead, inline rename, preview
- [x] Unified file scope across Directory / File Set / Search: explicit selection → cursor item; never implicit whole set / all results
- [x] Explicit whole File Set operations report scope and count (`export`, `clear`, set algebra)
- [x] Unified `FileOperationPlan` for `cp`/`mv`/`rm`, drag move/copy/link, and paste; dangerous confirmations list scope/count/objects/target
- [x] Operation Plan panel for complex multi-entry plans (`apply`, `skip`, `overwrite`, `rename`, `cancel`)
- [x] Hidden selected search results are ignored and reported; hidden-only selections are refused
- [x] File Sets: add/remove, union/intersect/exclude, persistence, search/directory conversion, Scheme file predicates
- [x] `HeadlessSession` / headless context for automation and rendered-frame tests
- [x] Contextual Help, command metadata, hover hints for drag squares/window strip, narrow layout wrapping
- [x] Basic IPC request/response boundary and shared Steel Scheme runtime
- [x] Unified command dispatcher with `ActionSource` and availability/hover hints
- [x] Configurable scoped keymap with normalized chords and Scheme `bind-key`
- [x] Persistent Preview panel (Follow / Pin / Manual) with text, directory summary, binary hex, JSON, CSV/TSV, image metadata and ZIP central-directory previews
- [x] Richer Search results: line/column, matching-line snippets, highlighted matches, `case`/`regex`, `Files` vs `Matches`, Enter/click editor jumps
- [x] Shared lightweight `FileView` contract (`src/file_view.rs`) for Directory / Search / File Set
- [x] Quick command selector (`Ctrl+Shift+P` / `more`) and quick file locator (`Ctrl+P` / `locate`)
- [x] Split the `app.rs` and `panels.rs` monoliths into focused submodules while preserving the public API and headless tests
- [x] Panel display states: Normal, Collapsed (title bar only; important for rare Terminal/Tasks/REPL panels), Maximized (current column or whole workspace when alone), persisted with layouts and available through commands, `Ctrl+M`, and grip double/middle-click
- [x] Interactive Compare panel (`cmp`): bounded background file/directory comparison, content/size/time modes, text diff and binary first-difference, differences-only, per-entry selective sync (`left`/`right`/`sync`), export differences to File Set, layout persistence

## Phase 1 — Core architecture (priority: highest)

### 1. Unified command dispatch + keymap foundation
- [x] Central command dispatcher carrying `ActionSource` (`CommandBar`, `Shortcut`, `Mouse`, `Scheme`, `Ipc`, `Headless`, `Picker`, `Internal`)
- [x] Central preconditions (e.g. WDired edit guard) and consistent error reporting
- [x] Command availability query for current context/scope (`CommandAvailability`)
- [x] Command hover description + unavailable reason in command bars; unavailable commands dimmed in Use mode
- [x] Quick command selector shows keymap shortcuts and refuses unavailable commands with reasons
- [x] Configurable `Keymap`: scopes, normalized chords, default bindings, `bind-key` Scheme entry
- [x] Route command-style shortcuts through the keymap (global + panel scopes)
- [x] Show keymap shortcut hints in Help panel (inline per command, alongside quick selector hints)
- [ ] Expand default shortcut parity toward Astra layout: `Ctrl+N` / `Ctrl+Shift+N` new panel/column, `Ctrl+Tab` recent panel, `Alt+1..9` columns, `Alt+Up/Down` panel switching, `Alt+Shift+arrows` move panel/column, `Ctrl+Enter` / `Ctrl+Shift+Enter` open in new panel/column, `Ctrl+M` maximize/restore, `Ctrl+Shift+=` balance, `Insert` toggle+next, `Ctrl+I` invert, `Ctrl+Shift+C` copypath, `F4` external editor, `F7` mkdir, `Delete` recycle, `Ctrl+D` favorite, `Ctrl+Shift+T` reopen closed panel, `F11` fullscreen
- [ ] Keep four directory intents distinct and documented: typed characters locate, `/` filter, `Ctrl+F` recursive name search, `Ctrl+Shift+F` content search
- [ ] Accept symbol-style `bind-key` scopes/chords/aliases and document defaults/key conflicts (Terminal still receives keys first)

### 2. Resource / Buffer / Panel boundaries
- [x] Define a lightweight `FileView` contract shared by Directory / Search / File Set (visible paths, cursor, unified selection, optional filter, refresh, open target)
- [x] Route app busy/selection/scope/activation, preview follow/sync, and refresh through `FileView` (`src/file_view.rs`) while keeping panel-specific behavior local
- [ ] Separate resource state from panel presentation: shared Directory resource/Buffer with multiple views (per-panel sort/filter/cursor/scroll, shared loading/refresh)
- [ ] Allow multiple Editor views on one file/buffer and preserve structured path objects (spaces, newlines, non-UTF-8 and Windows special paths; do not force everything through plain text)
- [ ] Keep panel-specific behavior/state local; avoid a heavy inheritance hierarchy
- [ ] Panel lifecycle consistency: closed-panel reopen stack and recent-panel switching (maximize/restore and collapse/expand states are implemented)

### 3. Split large modules (incremental)
- [x] Extract cohesive, testable modules out of the `app.rs`/`panels.rs` monoliths: `FileView` contract (`src/file_view.rs`), operation journal (`src/operation_journal.rs`), operation plan model (`src/operation_plan.rs`), quick picker state/filtering/fuzzy matcher/scanner/geometry (`src/quick_pick.rs`)
- [x] Finish splitting `src/app.rs` into focused modules under `src/app/` (event/input, dispatch, focus/navigation, scope, mouse/drag, rendering/overlays, prompts/completion, operations, IPC, quick picker, search, session, util, tests)
- [x] Split `src/panels.rs` by panel family under `src/panels/` while preserving `LogicalBuffer` reuse (directory, places, editor, repl, tasks, output, preview, help, operation-plan, compare, properties, search, fileset, shared tests; root facade re-exports the public API)
- [x] Keep tests and public API stable during module extraction; remain a single crate until boundaries settle
- [ ] Keep/expand `HeadlessSession` rendered-frame regression tests to guard refactors and picker/plan flows

### 4. File operation reliability
- [x] Check free disk space before copy/move when estimate is available (`GetDiskFreeSpaceExW` on Windows)
- [x] Cross-volume move failure preserves source (copy → verify → only then delete source)
- [x] Detect same source/destination and copying/moving a directory into its own descendant
- [x] Handle symlinks/junctions explicitly in copy/delete/verify (copy links as links, never follow/delete target)
- [x] Per-source task records and contextual failure messages; plan entries carry source snapshot metadata
- [x] Batch conflict handling UI (`O` = overwrite all, `K` = skip all remaining conflicts)
- [x] External-modification consistency: directory entry metadata signature polling (files up to 1024 entries) + File Set existence polling + refresh after task completion
- [x] Post-copy verification (written byte length, recursive destination tree/link verification)
- [x] Safer conditional undo for move/copy: refuse if destination/content changed or source path occupied; non-overwriting copy/move tasks attach destination fingerprints; a persisted operation journal (`src/operation_journal.rs`) restores undo metadata across sessions
- [x] Operation Plan panel (★★★★★) for complex (multi-entry) plans: review source/target paths and states, `skip` entries, `overwrite` conflicts, `rename`/retarget entries, show estimated bytes and irreversible warnings; commands `apply skip overwrite rename cancel`; simple single-entry plans keep the compact modal flows
- [x] Operation Plan bulk selection (Space / Ctrl-click / Shift-click) for skip/overwrite actions and persisted draft plans with cursor/selection/entry states across layout restore
- [ ] Task improvements: retry / retry failed files only, task details and per-task logs, remaining time, live speed, completed file count, open source/destination directory, reorder queue, priorities, bandwidth limit, resumable large-file copy, disk/resource-aware concurrency scheduling

### 5. Mouse & interaction consistency
- [ ] Decide/preset left-drag semantics (`move` current vs `copy`-first safer default), configurable via Scheme; keep left-click select, double-click open, Ctrl/Shift selection, middle-click open in new panel
- [ ] Panel border vs drag-square responsibility: square reorders/swaps/balances, separators resize; expand separator hit zones
- [x] Panel square extra actions: double-click maximize/restore, middle-click collapse/expand, hover hints
- [ ] Consistent drag target drops: directory content/name/breadcrumb, File Set, blank column, panel title, Terminal, Editor, Preview, Archive, REPL Scheme path objects, and **command names as command arguments** (`hash`, `cmp`, etc.)
- [ ] Drag blank-area box selection and right-click context command menu (files/background)
- [ ] Mouse side-button/back-forward support where available

## Phase 2 — Everyday file manager

- [x] Persistent **Preview** panel: Follow / Pin / Manual modes; does not steal focus (`preview`, `pin`, `follow`, `F3`)
  - [x] Text files, directory overview, binary hex dump, symlink/missing metadata
  - [x] JSON pretty-printing, CSV/TSV aligned tables, PNG/GIF/BMP/JPEG/WebP metadata, ZIP central-directory listing
  - [ ] Simple Markdown formatting, text syntax highlighting, PDF first-page/text summary, executable metadata/version summary
  - [ ] Archive content extraction/decompression and richer image/CSV rendering
- [x] Follow preview updates as the source Directory/File Set/Search cursor changes; no focus theft
- [x] Preview content/mode/source persists with layout; dropping/opening a file on Preview switches to Manual
- [x] Richer Search results: line/column, matching-line snippets, highlighted matches, `case`/`regex` options, `Files` vs `Matches` views (`view`), and Enter/click jumps to the editor at line/column
- [ ] Search polish: surrounding context lines, consistent `.gitignore` handling/toggle (including built-in fallback), file-type/include/exclude glob and path filters
- [x] Quick command selector (`Ctrl+Shift+P` / `more`): fuzzy filtering, metadata summaries, keymap shortcuts, context availability reasons, dispatcher `Picker` source
- [x] Quick file locate (`Ctrl+P` / `locate`): background bounded root scan, relative-path fuzzy filtering, open file/navigate directory, mouse/keyboard modal controls
- [x] Properties panel (`props`): full path, type, size, created/modified time, permissions, symlink target, encoding detection, bounded FNV-1a content hash (files up to 8 MiB), Git repository-root detection, multi-file counts/size summary, layout persistence; no recursive directory-size scan
- [ ] Properties polish: detailed Git status/diff metadata, richer encoding detection, async/larger-file hashing, expandable per-item details for large multi-selections
- ~~Disk Usage panel: tree with proportional usage bars, drill-down, refresh, size sort, collect large files~~ — **Decision: skip / do not implement.** Expected performance risk from recursive directory scans on large, cold, or network volumes and from repeated cache invalidation/refresh outweighs its value here. This consciously **ignores Astra's recommendation** for this item; it is fine to leave that suggestion unimplemented.
- [ ] Archive browsing: ZIP initially (browse/preview/extract/add/delete/create), optional 7-Zip integration
- [ ] Native Windows file clipboard (`CF_HDROP`) alongside text path clipboard, cross-app drag/drop; clarify/unify Directory `Ctrl+C`/`Ctrl+X` file vs path semantics and `Ctrl+Shift+C` copypath
- [x] Persisted operation journal and safe conditional undo for rename and non-overwriting copy/move tasks
- [ ] History panel unifying recent directories/files/commands/closed panels/operations; operation log filtering and skip/retry controls
- [ ] Task details/retry/ETA/speed UI; Operation Plan polish (deeper inline conflict review, bulk retarget workflows) (see Phase 1 reliability)
- [ ] Command bars:
  - [x] Lightweight visual grouping separators (`up view find | cp mv ren | mkdir touch`) that do not participate in Scheme evaluation, token parsing, or click hotspots
  - [ ] Local command-bar edit mode (`Ctrl+E` current bar, double-click blank bar, `Enter` apply, `Esc` revert) plus `Ctrl+Shift+E` global edit
  - [ ] Wrapping strategies: `wrap`, `compact` (single line + `…` expansion), `auto` (default based on space)
  - [ ] Review/polish default presets toward practical context (e.g. `more` in bars, `grep` in Search, `places`/`files`/`retry` where useful) while keeping defaults minimal and close discoverable
  - [ ] Command aliases/argument workflows via Scheme wrappers/`define-command` metadata (command bars stay space-separated names)
- [ ] UI/theme polish:
  - [ ] Semantic theme presets: Orange Paper, Blue Paper, Solarized Light/Dark, Monochrome, High Contrast, user theme; map roles (selection/focus/command/directory/danger) rather than per-widget colors
  - [ ] Reduce persistent underlines; distinct cursor vs selection vs hover; muted inactive titles
  - [ ] Empty right-column onboarding hint (`Open a directory · Drop files here · Create a panel`)
  - [ ] Optional layout presets: Default, Browse, Transfer, Development, Review, Organize, Compare
- [ ] Additional lower-priority panels: Scratch text, Hex viewer, Table (CSV/TSV), Monitor (file/directory changes), Process list, Mounts, Plugin list, Clipboard history, categorized Bookmarks/path aliases

## Phase 3 — Unique File Set capabilities

- [ ] Named File Sets (`+Release`, `+BuildArtifacts`, ...) with lookup e.g. `(file-set-by-name "Release")`
- [ ] Formalize three collection concepts: static **File Set**, dynamic **Query**, temporary **Selection**
- [ ] Dynamic Query panel with freeze-to-File-Set and readable query syntax: `ext:rs modified:today`, `size:>100MB !dir:target`, `name:*.arxml content:ECUC`, `type:file age:<7d`; complex cases can escalate to Scheme predicates
- [ ] Shelf panel (special File Set staging area for collecting files across directories before copy/archive/hash/external commands)
- [ ] Set operations: `freeze`, `dedup` (path), `unique` (content), `missing`, `resolve`, `group` (directory/extension/size), `stats`, `parents`, `flatten`, `pipe`; standalone save/load beyond existing export/add where useful
- [x] File and directory Compare panel (high priority): text diff, binary first-difference, directory structure compare, time/size/content modes, differences-only, selective sync, export differences to File Set; commands `next prev left right sync` (plus optional `mode diff export`); background worker bounded to 10,000 entries per tree
- [ ] Compare polish: bulk sync over a multi-entry selection, side-by-side aligned diff view with per-hunk apply/ignore, ignore patterns, three-way merge, copy/move/rename within Compare, and follow-up refresh controls
- [ ] Scheme Hooks: `directory-opened`, `selection-changed`, `task-finished`, `file-saved` and variants; contextual append-only commands (e.g. Cargo/Git/image directory automations) without overwriting user command bars
- [ ] Contextual command bars / append-only contextual commands (project-aware, trusted loading)
- [ ] Advanced batch rename workflows (regex capture, numbering/templates, preview, conflict handling)
- [ ] Named workspace layouts and persistence presets; layered configuration: global / workspace / project / temporary session; project executable Scheme requires explicit trust/authorization

## Phase 4 — Open extension surface

- [ ] `engawactl` CLI for controlling a running Engawa (`open`, `panels`, `selection`, `tasks`, `command ...`)
- [ ] Pipe support (`files`, `output`) with NUL-separated paths and JSON-safe interfaces (`git ls-files -m | engawactl files`, `rg --files | engawactl files`, `cargo check 2>&1 | engawactl output`)
- [ ] Stable versioned IPC protocol with real transport (named pipe/local socket), external program panel creation, and structured Agent workspace control (query panels/selection, create File Set, present Operation Plan, execute after confirmation)
- [ ] Scheme inspection APIs: `(current-panel)`, `(current-column)`, `(current-directory)`, `(current-selection)`, `(current-file)`, `(list-panels)`, `(list-columns)`; ergonomic operation APIs (`copy-files`, `move-files`, `make-file-set`, `open-file`, `open-directory`)
- [ ] Scheme declarative custom panels (Text / Selectable List / Table / Tree / File Set / Progress): Scheme provides data/interactions/commands, Rust handles rendering and input
- [ ] Contextual `define-command` metadata (name/doc/arguments) and Scheme wrappers for aliases/argument workflows
- [ ] Terminal shell integration: `send` (insert safely quoted paths as text), `cwd`, `follow`, `cd`; show explicit unknown state when cwd cannot be queried reliably
- [ ] Git integration: changed files → File Set, status/diff, stage/unstage, branch/log inspection, open external Git tool (not a full Git GUI)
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
- Cargo workspace split into multiple crates until module boundaries settle
- Disk Usage panel: intentionally dropped due to expected recursive-scan performance risk; Astra's recommendation may be ignored for this item

## Current focus

Completed Phase 1 slices 1–2 (dispatch/keymap/availability and file-operation
reliability including safer conditional undo and persisted operation journal),
Phase 2 Preview and richer Search, the lightweight `FileView` contract
(`src/file_view.rs`), and the quick command selector / file locator
(`more` / `locate`, `src/quick_pick.rs`). Astra's review has been re-read and
integrated above. Extracted cohesive models (`file_view.rs`,
`operation_journal.rs`, `operation_plan.rs`, `quick_pick.rs`, `compare.rs`)
and split the `app.rs`/`panels.rs` monoliths into focused submodules under
`src/app/` and `src/panels/` while keeping the public API and headless tests
stable. Disk Usage was deliberately dropped for expected performance risk
(ignore Astra's suggestion for that item). Operation Plan panel now supports
bulk selection/actions and persisted drafts. Properties panel and the
interactive Compare panel are implemented; Help shortcut hints and `|`
command-bar separators are done. Next: separate shared resource state from
panel presentation, then the remaining shortcut/command-bar/theme polish
backlog and Compare polish.
