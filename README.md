<p align="center">
  <img src="Project_Icon.png" alt="Engawa Project Icon" width="180">
</p>

# Engawa

Engawa (縁側) is the Japanese wooden veranda along the edge of a house — a quiet threshold between the home and the garden, where people sit to read, talk, and watch the day go by.

Engawa is also an Acme-inspired programmable file manager prototype written in Rust, built on Canvat and Steel Scheme. It is a file manager first and a text-editing and programmable work environment second; the default two-column layout is only an initial arrangement, not a fixed dual-pane file-manager mode. We hope this app can become a calm, programmable edge between you and your files — a place to browse, edit, and script at your own pace, like an engawa overlooking a garden.

## Screenshot & Demo

<div>
<video src="https://github.com/user-attachments/assets/964f37e5-1e9d-47e4-94a1-0c63434e412e" width="300" />
</div>

![Engawa screenshot](demo/engawa-screenshot.png)

[MP4 demo video](demo/engawa-demo.mp4) · [PNG screenshot](demo/engawa-screenshot.png) · [中文使用指南](docs/usage.zh-CN.md)

## Running

```powershell
cargo run --release
```

- The window uses Canvat's borderless mode (`WindowConfig::borderless(true)` with integrated window controls).
- The color scheme is fixed to Canvat's `Theme::orange()` (the warm Orange / Claude paper theme).
- The window/taskbar icon is embedded into the executable at build time: `build.rs` invokes the Windows SDK `rc.exe` to compile `Engawa.ico` into a resource and links it into the exe, then the runtime loads it through `WindowConfig::icon_resource(1)`. No external `.ico` file is needed next to the executable.
- Dependencies are Canvat pinned to a git revision and the pure-Rust R7RS Scheme implementation `steel-core` 0.8.3.

## Interface and Interaction

- **Column workspace**: several columns arranged horizontally; each column has its own command bar and vertically stacked panels. The default startup has two columns: the left opens a panel for the current directory, and the right is empty waiting for content.
- **Panel states**: each panel is `Normal`, `Collapsed`, or `Maximized`. `Collapsed` keeps only the one-row title/command bar and hides the content — useful for rarely inspected Terminal, Tasks, or REPL panels. `collapse` toggles it; middle-clicking the panel drag square also toggles collapse/expand. `Maximized` temporarily hides siblings and fills the current column, or fills the whole workspace when the panel is alone in its column; `maximize` or `Ctrl+M` toggles it, and left-double-clicking the panel drag square toggles maximize/restore. Only one panel is maximized at a time; restoring returns to the previous state (including Collapsed when appropriate). Panel states persist with the layout. Grip hover hints describe all drag/double-click/middle-click actions.
- **Three command-bar levels**:
  - The global command bar sits at the left of row 0.
  - The column command bar sits at the top of each column and wraps automatically when the column is narrow; the area below shifts down accordingly.
  - The panel command bar sits in each panel header row; the title prefix and the top-right drag square are not editable. The title and command list flow together on the same tag line, wrapping to multiple rows from the left edge when the panel is narrow (similar to Acme/Anvil tag wrapping), and the panel content shifts down accordingly.
- **Two command-bar modes**: toggle with the `USE` / `EDIT` button at the top-right or `Ctrl+E`.
  - Edit mode: ordinary single-line text editing with insert, delete, selection, copy, and paste for Scheme function names.
  - Use mode: function names are displayed as plain text and can be clicked to invoke them. Undefined/invalid names keep their text with an error-color marker (no bold or underline) and do nothing when clicked.
  - Edit mode includes the same fuzzy completion popup as the REPL (`Ctrl+Space` opens it explicitly; `Tab`/`Enter` accepts; `Up`/`Down` selects).
  - Pressing `Enter` in edit mode also finishes editing and switches back to use mode.
  - Invocations always carry an explicit execution context (global / column / panel / REPL); Scheme can query it with `(context)`, producing strings such as `panel:<column>:<panel>:<kind>:<path>`.
- **Command presets and `help` discovery**: command bars are user-editable shortcut sets, not exhaustive feature lists. Defaults are intentionally minimal (see [Default Command Bars](#default-command-bars)); every built-in and user-defined Scheme procedure stays callable through edit-mode fuzzy completion, and the `help` command opens a searchable `Commands / <context>` character-buffer panel. Type to filter commands; `Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End` select; `Enter` or double-click runs the selected command in the context Help was opened from; clicking selects a row. Built-in command metadata (`src/commands.rs`) records summary, applicable contexts, whether a selection is needed, destructiveness, and async status, which Help displays as `[selection]`, `[destructive]`, and `[async]` tags alongside the command's current keymap shortcuts (e.g. `Ctrl+F (Directory)`, `F5`). User-defined `(define ...)` procedures appear automatically as `user-defined Scheme command`. Help has its own default bar `filter clear close`; direct typing filters immediately and `Esc` clears the filter. Command bars accept layout-only `|` separators (for example `up view find | cp mv ren | mkdir touch`): `|` is highlighted, does not become a command token or click hotspot, and does not participate in Scheme evaluation.
- **Unified command dispatch and availability hints**: command bars, shortcuts, mouse hotspots, Scheme, IPC, and headless automation all dispatch through one action pipeline carrying an explicit action source and invocation context; common preconditions such as the WDired edit guard are checked once. In Use mode, commands that are unavailable in the current context or scope are dimmed, and hovering a command shows its metadata summary plus an unavailable reason in the top strip (for example `cmp — ... · unavailable: requires exactly 2 selected items (...)` or `paste — ... · unavailable: file clipboard is empty`).
- **Configurable keymap**: default command-style shortcuts are resolved through a scoped keymap (focused panel scope, then column, then global) before falling back to the remaining key handling; Terminal panels still receive keys first. Defaults include global `Ctrl+S` save, `Ctrl+W` close, `F1` help, `Ctrl+Shift+P` quick command selector (`more`), `Ctrl+P` quick file locator (`locate`), `F3` preview; Directory `F5` refresh, `Ctrl+F` find, `Ctrl+Shift+F` grep, `Shift+F2` WDired, `Ctrl+G` collect; Search/File Set `Ctrl+G` collect. Scheme can bind keys from `~/.engawa/init.scm` or the REPL, e.g. `(bind-key "Directory" "F6" "hash")` or `(bind-key "Global" "F2" "more")`. Supported chord syntax includes `Ctrl`/`C`, `Alt`/`A`, `Shift`/`S`, function keys `F1`–`F24`, arrows, `Home`/`End`/`PageUp`/`PageDown`, `Space`, and single characters.
- **Quick command selector and file locator**: `more` (`Ctrl+Shift+P`) opens a modal command selector filtered by fuzzy name or detail text. It lists all defined commands with metadata summaries, current keymap shortcuts, and context availability; unavailable commands remain visible but dimmed and are refused with their reason instead of dispatching. Running a command goes through the unified dispatcher in the invoking context with `ActionSource::Picker`. `locate` (`Ctrl+P`) derives a root from the current Directory/Search/File Set/Editor/Preview/Terminal context and scans it in the background, streaming relative file and directory paths (alphabetical batches; `.git` is skipped, symlink directories are not descended into, capped at 20,000 paths). Typing fuzzy-filters paths; `Enter` opens the selected file in the current column or navigates a focused Directory in place, otherwise opens a new directory panel. Both pickers support text input and paste, `Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End`/`Tab` selection, `Enter` submit, `Esc` cancel, and mouse click selection / double-click submit.
- **Automatic text wrapping**: column menus, panel titles/command bars, directory paths and file lists, the editor, REPL input/output, task, search, and output panels all wrap to the available width. When REPL input wraps, the input area grows upward automatically.
- **Directory view**: directory panels default to a detail-free multi-column mode similar to Linux `ls`, displaying only file names. Each column width is computed from the longest name in that column, and the layout tries the maximum number of columns that fit, so one long name only widens its own column. Ordering is row-major (keeping the Anvil style: Up/Down move by whole rows, Left/Right move by cells). Use the `view` command to switch between the multi-column mode and a detailed list with type/size/modification time. Dotfiles starting with `.` are shown by default; `hidden` toggles them. `sort` cycles name, natural (numeric-aware), extension, size, and modification time; `dirfirst` toggles directories-first ordering. View mode, sort order, directories-first, and the dotfile toggle persist with the layout. Directory contents are read on a background thread and show `(loading...)` while loading, so the UI is not blocked; large initial loads stream in chunks of 512 entries while the panel renders only the visible viewport. Hover highlighting, Shift range selection, quick type-ahead locate (prefix first, then substring fallback), and Enter/double-click opening are all supported in multi-column mode.
- **Navigation history and location memory**: each directory panel independently maintains back/forward history (`Alt+Left` / `Alt+Right`) with per-entry selection, cursor, and scroll state. Returning to a directory via Back, Forward, `up`/`Backspace`, breadcrumbs, or the path prompt restores the remembered selection and scroll position; returning to a parent remembers the child you came from when no earlier parent state exists. Refreshing, sorting, filtering and automatic filesystem updates preserve the cursor and selected entries by path whenever files still exist.
- **Path input and completion**: directory and file path prompts support `Tab` completion for files and directories (case-insensitive prefix matching, longest-common-prefix completion, and an ambiguous-match list), `%VAR%`, `$VAR` and `${VAR}` environment variable expansion, and `~` home expansion. The same expansion applies to copy/move targets, save-as, File Set add/export, and host open-path requests.
- **Common places and system integration**: `fav` toggles the current directory as a favorite; `places` opens a clickable Places panel listing favorites, system drives/roots, and recently visited directories (favorites and recent paths persist with the layout). `sysopen` opens the selection with the OS-associated application (`ShellExecuteW` on Windows), `reveal` selects it in Explorer/Finder, and `copypath` (or `Ctrl+C` in a directory panel) copies selected path text to the system clipboard.
- **Automatic filesystem refresh**: directory panels remember their directory metadata timestamp and are polled about every 750 ms in the background loop; when an external create/delete/rename changes the timestamp, the panel reloads automatically while keeping the cursor/selection and scroll position whenever the files still exist. Polling pauses while a panel is loading or in WDired edit mode so in-progress edits are never clobbered.
- **Persistent Preview panel**: `preview` or `F3` opens (or focuses) a Preview panel with three modes: **Follow** (tracks the cursor of its Directory/File Set/Search source without stealing focus), **Pin** (freezes the current file; `pin` toggles back to Follow), and **Manual** (set by dropping/opening a file on the panel). Text files show metadata plus content up to 256 KiB, binary files show a hex dump up to 2 KiB, directories show entry counts and a directory listing, and symlinks show their target without being followed. Structured previews include pretty-printed JSON (`.json`/`.jsonc`/`.geojson`), aligned CSV/TSV tables with quoted-cell handling, image dimensions/format for PNG/GIF/BMP/JPEG/WebP, and ZIP archive listings parsed directly from the central directory without extracting files. `follow` switches back to cursor tracking (optionally binding to the current file-view panel); preview mode/path/source persist with the layout. The Preview default command bar is `pin follow close`. Quick `Space` preview remains available as an output panel.
- **Properties panel**: `props` opens a read-only `Properties (N)` panel for the explicit selection or cursor item(s) of the active Directory / File Set / Search panel (or re-reads/refreshes an existing Properties panel when invoked there). A single item shows full path, type, file size (directories report recursive sizing as not computed), created/modified timestamps, writable/read-only permissions (plus Unix mode), symlink target when applicable, sampled encoding classification (UTF-8, UTF-8/UTF-16 BOM, text sample, or binary), an FNV-1a content hash for files up to 8 MiB (larger files skip hashing to keep the UI responsive), and the nearest Git repository root if one exists. Multi-item selections show counts by kind, missing entries, total non-recursive file bytes, and per-item summaries (first 100 entries, then a remainder count). Paths persist with the layout; the default bar is `props close`, `Up`/`Down`/`PageUp`/`PageDown` scroll, and `props` refreshes metadata in place.
- **Compare panel**: `cmp` opens an interactive `Compare <left> ↔ <right>` panel for exactly two selected/cursor items from a Directory, File Set, or Search panel. Comparison runs in a background worker with cancellation on panel close and is bounded to 10,000 entries per tree. It supports content (byte-wise), size, and time modes; same-size text files show a bounded LCS diff preview (up to 512 KiB and 200 lines, first 120 diff lines), same-size differing files report the first differing byte offset (length mismatches report both sizes), and directory comparisons list structure with `Equal`, `Modified`, `Left only`, `Right only`, and `Type differs` states. `next`/`prev` jump between differences (wrapping), `diff` toggles differences-only, and `mode` cycles content → size → time. Selective sync acts on the cursor difference: `left` copies right → left, `right` copies left → right, and `sync` copies only when one side is missing; overwrites go through the normal conflict confirmation and background copy tasks, and type changes or directory targets are refused. `export` creates a File Set from the differing paths. Paths, mode, and differences-only state persist with the layout; the default bar is `next prev left right sync`, and `Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End` or clicking a row moves the cursor. The low-level Scheme `(fs-compare ...)` helper still submits a plain comparison task.
- **Name and content search**: the Search panel has two modes. `find` searches file names recursively; `grep` searches file contents using `rg --vimgrep --ignore-case` when ripgrep is available, with a built-in scanner fallback when `rg` is not found (text-like files up to 16 MiB). Content results carry 1-based line and character column, the matching line snippet, and the matched span; both modes run as cancellable/pausable tasks. The `view` command toggles between **Files** (one row per matching file path) and **Matches** (one row per match: `path:line:column  snippet`, with the matched text highlighted). `filter` narrows the displayed results by substring, matching both paths and snippets in Matches view, and keeps the cursor on a visible result. `case` toggles case sensitivity and `regex` toggles regular-expression vs literal matching; both rerun the active search and update the header summary (name search defaults to case-insensitive literal, content search to case-insensitive regex). In Files view `Enter`/click opens the file; in Matches view `Enter`/click opens the file in an editor at that line/column with the matched range selected and scrolled into view. `Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End` move the cursor row; `Ctrl`/`Shift`-click toggles or range-selects result paths without opening. Search results convert to a File Set with `fset` or `collect` using the unified scope rules (explicit selection if present, otherwise the cursor result — never every result implicitly; use `all` or `select` to widen the scope; hidden selected paths are reported/refused as described below). The default Search bar is `find view filter collect close`; `grep`, `case`, `regex`, and `fset` remain available via completion/Help or by adding them to the bar. Search options and view persist with the layout, while live result rows are recomputed by running the search again after restore. In an Editor panel, `find` searches the editor buffer itself and selects the next match (wrapping around) instead of opening a search panel.
- **WDired editable file list**: in a directory panel, `wdir` turns the file list itself into an editable multiline buffer (one file name per line) without touching the filesystem. The panel header shows `WDired <path> · N file(s) · Enter/Ctrl+S commit · Esc cancel`. Edit file names or extensions in place (with normal text editing, selection, undo, copy/paste, IME, and mouse support). `Enter` / `Ctrl+S` / `wdir` builds an exact one-to-one rename plan, validates line count, empty/invalid names, duplicate targets and existing-destination conflicts, then opens the batch-rename confirmation preview; `Esc` discards the edit and restores browsing. Swaps and rename chains are applied with the same conflict-safe two-phase rename as `bren`, and File Set paths are remapped on success.
- **File Set (`+Files`)**: a special character-buffer panel listing arbitrary paths from any location (not limited to one parent directory). Its default command bar is `add remove cp mv ren close`.
  - Drag selected files from any directory panel and drop them anywhere on a File Set panel to add them without copying or moving; duplicate paths are ignored. Dropping OS files onto a focused File Set panel also adds them.
  - Click a path, or move with `Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End` and press `Enter`, to open the file or navigate to the directory.
  - `remove` removes all explicitly selected entries from the set (or the cursor entry when nothing is multi-selected); it never touches disk. `rm` (available via Help/completion or added to the command bar) is the destructive disk operation that moves files to the Recycle Bin on Windows; its `DANGER` confirmation names the scope and lists the actual targets.
  - **Unified file-operation scope**: `cp`, `mv`, `rm`, `ren`, `bren`, `hash`, `cmp`, `open`, `sysopen`, `reveal`, and `copypath` use the same rules in Directory, File Set, and Search panels: an explicit selection targets exactly those selected items; with no selection, the single item under the cursor is targeted. Nothing silently expands to the whole File Set or all search results. Items selected in a Search panel but hidden by the result filter are never operated on silently: visible selections are targeted while the prompt reports `N selected item(s) are hidden by the current filter (ignored)`, and a selection consisting only of hidden items is refused until the filter is cleared. To operate on an entire File Set, select all members (`all`) first, or use an explicitly whole-set command such as `export`/`save`, `clear`, or `union`/`intersect`/`exclude`, whose prompts/status messages state the entire File Set and its file count. `mv` always opens a dangerous confirmation listing the scope, count, source paths, and destination before moving; `rm` shows the same scope/count and target list before recycling. `ren` renames one item directly and switches to the batch-rename template prompt when the resolved scope has multiple items; `bren` always uses the template. Paths and panel state persist with the layout; missing paths are shown in the error color.
  - **Unified operation plan**: interactive `cp`/`mv`/`rm`, mouse drag move/copy/link, and paste all build the same `FileOperationPlan` before execution. The plan snapshots each source path, type, and size; resolves destination paths; records conflict policy (`Ask`/`Overwrite`/`Skip`/`Fail`) and confirmation policy (`Danger`/`Never`); and is then confirmed, resolved per-file for conflicts, and dispatched through one execution path. Simple single-entry plans keep the compact confirmation/conflict modals. **Complex multi-entry plans open an Operation Plan panel** (`Plan <Kind> (N)`) with each entry's state (`Ready`/`Conflict`/`Skip`/`Overwrite`), source and resolved target paths, estimated bytes, selection count, and an irreversible warning for move/delete. `Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End` move the cursor; `Space` toggles the cursor entry in the plan selection, and clicking selects / `Ctrl`-clicks toggles / `Shift`-clicks range-selects entries (`Esc` clears selection). The panel's command bar (`apply skip overwrite rename cancel`) applies bulk `skip`/`overwrite` to explicit plan selection (or the cursor when none is selected), retargets the cursor entry through a path prompt, cancels/discards the plan, or applies it (remaining unresolved conflicts fall back to the per-file conflict modal). Operation Plan drafts (entries, target overrides, states, cursor, and selection) persist with the workspace layout. Scheme's low-level fs helpers remain available for explicit non-interactive policies.
  - **Operation safety**: copies check available disk space first when the OS reports it (`GetDiskFreeSpaceExW` on Windows), verify written byte counts and the copied destination tree, and report per-file failures from background tasks. Moves use an atomic same-volume rename when possible; cross-volume/failed-rename moves copy, verify, and only then delete the source so a failed move preserves the original. Same source/destination and copying or moving a directory into its own descendant are rejected before any task starts. Symbolic links/junctions are handled as links rather than followed and deleting a link never deletes its target. Multi-conflict modals support per-file decisions plus `O` = overwrite all and `K` = skip all conflicts. Directory watches also detect size/mtime changes of existing entries, File Set panels track missing/reappearing paths, and views refresh after tasks complete.
  - `fset` creates a new File Set from the current selection or cursor item in a Directory, File Set, or Search panel; from a column/global context it opens an empty set. `collect` creates a set from the selected or cursor paths in a Directory, File Set, or Search. `add` accepts `;`-separated paths or loads a previously exported `.fset` file and reports the new total; `export` writes the entire File Set's paths one per line (reporting the count); `save` also exports in a File Set context.
- **Unified file selection and File Set algebra**: Directory, File Set, and Search panels share one selection vocabulary: `all` selects everything visible, `invert` inverts the selection, `select` prompts for a wildcard pattern (`*`, `?`, `[a-z]`, `[!0-9]`), and `select-regex` prompts for a regular expression (`^`, `$`, `.`, `*`, `+`, `?`, `{m,n}`, classes, groups, alternation, `\d`/`\w`/`\s`, inline `(?i)`). Selections are highlighted separately from the cursor row; in File Set and Search panels `Ctrl`/`Shift`-click toggles or range-selects paths. `collect` turns the resolved selection/cursor scope into a new File Set. File Sets can be combined with `union`, `intersect`, and `exclude`: when another File Set panel exists it is used directly as the operand; otherwise a prompt names the entire File Set and its count and accepts `;`-separated paths or a `.fset` file. The operations modify the current File Set only (disk files are untouched), clear stale selections, report before/after counts, and work by normalized absolute paths.
- **Recycle Bin delete**: on Windows, confirmed `rm`/File Set delete operations move items to the OS Recycle Bin via `SHFileOperationW` with `FOF_ALLOWUNDO` instead of permanently unlinking them; other platforms fall back to the regular delete task. The `DANGER` confirmation includes the resolved scope, item count, and actual target paths (with a remainder count for very large selections). The low-level Scheme `fs-delete` helper remains a permanent programmatic recursive delete.
- **Per-file conflict resolution**: when one or more copy/move destinations already exist, a modal walks through each conflict individually (`File conflict 1/N`) with Overwrite / Skip / Cancel choices instead of forcing one overwrite-all or skip-all decision; non-conflicting sources are transferred after all conflicts are resolved. Cancel aborts the pending transfer before any task starts.
- **Operation log and safe conditional undo**: completed background tasks and rename operations are appended to an operation journal persisted with the workspace state. `log` opens an Output panel listing entries (`[undoable]` / `[undone]`). Single `ren`, inline `F2`, batch `bren`, and WDired commits record reversible rename plans. Copy and move tasks record undo metadata only when the destination did not exist beforehand (overwriting an existing destination is never advertised as undoable); completion captures a content/structure fingerprint of the destination, and undoing a copy deletes only that unchanged destination, while undoing a move moves the unchanged destination back only if the source path is free. Changed destinations, missing sources/destinations, and occupied original paths refuse undo with an explanation and leave data untouched; successful undo refreshes views and remaps File Sets for moves. Delete, hash, search, and overwrite tasks remain logged without automatic undo (use the Recycle Bin for deleted items).
  - Scheme can build sets dynamically from filesystem walks and predicates with `(file-set (filter pred (list-files "root")))`; `(file-set-add paths)` and `(selected-paths)` also work in a File Set context. Predicates have access to `(file-size path)`, `(file-mtime path)` / `(file-modified path)`, `(file-extension path)`, `(file-name path)`, `(file-exists? path)`, `(file-contains? path text)`, and `(file-matches? path regex)`.
- **Panel drag square**: Canvat's default 3×1 resize grip at the top-right of each panel: a slightly shaded backing strip with spacer cells on both sides and a single-cell `■` (U+25A0) in the center; Normal / Hovered / Dragging states use Canvat's contrast-aware foreground colors. Hovering any of the three cells shows a concise action hint in the top drag strip without replacing the persistent footer status. Left-drag:
  - Reorders panels within the same column when crossing another panel's midpoint.
  - Moves a panel into another column at the drop position.
  - Dragging a lower panel's square vertically within its own slot resizes its height against the panel above.
  - During the drag, the top strip and a banner on the active target show the operation and destination (for example the column and slot number). Press `Esc` during any drag to cancel it and restore the starting layout/state.
- **Column dividers**: drawn pixel-perfectly with Canvat boundary rules and consuming no character cells; column widths are adjusted only by dragging Canvat's default 3×1 `■` grip at the top-right of each column command bar, which also shows a hover hint. Left-drag resizes the adjacent column; right-drag reorders columns; pressing `Esc` restores the original widths/order. Dividers themselves are no longer drag hit zones.
- **Window drag strip**: hovering the empty caption area on row 0 shows a drag hint; dragging it moves the native window, while drag operation banners and grip hints use this strip without overwriting the footer.
- **Acme-style multi-button drag**: left, right, and left+right chord dragging perform different actions in different regions, with hover hints and operation banners naming the current target:
  - Panel top-right `■`: left-drag moves/reorders panels and resizes against the panel above inside the original slot; right-drag swaps with the panel under the pointer; holding both buttons, then releasing both, equalizes panel heights in the column.
  - Column top-right `■`: left-drag adjusts the adjacent column width; right-drag reorders columns; holding both buttons, then releasing both, equalizes all column widths.
  - Terminal content: left-drag selects characters; right-drag selects whole lines; left+right drag selects a rectangular block (`Ctrl+Shift+C` copies).
  - Terminal scrollbar: left-button down responds immediately with absolute positioning; right-button down responds immediately with relative scrolling (3 lines per cell); no left+right chord on the scrollbar. `Esc` cancels terminal selection/scrollbar drags and restores the starting scroll offset.
  - Directory file dragging: left-drag moves (explicit danger/error banner and outline: the source is deleted after transfer; dropping opens the same dangerous move confirmation plan as `mv`), right-drag copies (accent), left+right chord creates hard links / symbolic links (success), middle-drag opens (info). Dropping a directory selection on a File Set panel adds the paths to the set instead (accent/info); the banner includes the item count and destination path/panel/column.
  - Editable text (Editor, REPL input, WDired filenames) supports mouse-drag selection; releasing finishes the selection and `Esc` cancels the drag and restores the pre-drag caret/selection.
  - The first line of a directory panel shows the path as a clickable breadcrumb per directory level: left-click any level to enter it; files can be dragged onto any level (left move, right copy, both link); hovering highlights the target level.
  - Non-scrollbar drags take effect only after all held buttons are released; a left+right chord must press one button, then the other, and only performs its action after both buttons are released (releasing only one button does not trigger a single-button action or commit a preview). Previewed panel/column moves are reverted if the chord changes or is cancelled.
  - Focus, hover, and multi-selection are visually distinct: the focused panel uses an accent title and underline, a hovered panel uses a subtle header rule/title, list rows use separate hover and selection fills, and the footer reports the multi-selection count when more than one item is selected.
- **Scrollbars**: located at the right edge of each panel's content, using Canvat's themed vector scrollbars (`Theme::scrollbar_style()`). Hovering an active scrollbar (or dragging it) switches to Canvat's highlighted scrollbar style — accent thumb and lane border — while leaving the geometry unchanged; a concise hover hint appears in the top strip and the pointer becomes a vertical resize cursor. Every active scrollbar is draggable: click the track to jump or recenter, drag the thumb to any position, and release to finish. Drag positions use sub-cell mouse coordinates (`y_frac`) so long documents scroll smoothly pixel-by-pixel instead of jumping dozens of lines whenever the pointer crosses a character-row boundary. Press `Esc` during a scrollbar drag to restore the view row that was visible before the drag. This applies to Directory, WDired, Editor, REPL output, Tasks, Search, File Set, Help, Output, Preview, Properties, Compare, Operation Plan, Places and Terminal scrollback; a follow-tail output pauses at the scrolled position instead of snapping back until you return to the bottom.
- **Layout persistence and column reordering**: column order, column widths, panel weights, panel command bars, and the global command bar are saved through Canvat `Context::state_value` into `WindowConfig::state_path` (on Windows, `%LOCALAPPDATA%\engawa\state.txt`, shared with window position/size). Directory, editor, REPL, task, search, File Set, Places, Preview, Operation Plan, and output panels are restored; Directory history entries with their selection/scroll positions, File Set paths, preview path/mode/source, search pattern/mode/options/view, Operation Plan entries/states/targets/selection, and favorites/recent directories are stored with the layout. `colleft` / `colright` move the current column.
- **IME composition text**: `Event::Composition` is forwarded to the current editable logical buffer (editor, REPL input, command bar, or modal input). The logical buffer renders the pre-edit text inline at the cursor and shifts the suffix to the right.
- **REPL completion popup**: typing an identifier opens completion automatically, or press `Tab` / `Ctrl+Space` explicitly. Candidates come from the shared Steel environment: built-in procedures, macros, and user-defined functions/variables from `(define ...)`. Matching follows the fuzzy rules of the roxy-can script editor: case-insensitive, exact prefix first, then contiguous substring, then ordered subsequence (boundary hits and smaller gaps score better; for example `clwd` matches `columnwidth`). Like a filter picker, candidates are deduplicated and capped at 64. Use `Up`/`Down` / `PageUp`/`PageDown` to select, `Tab` / `Enter` to accept, and `Esc` to close; mouse clicks on candidates are supported too.
- **Edit new buffer**: `edit` directly opens a blank untitled editor panel in the current column without asking for a path; `save` or `Ctrl+S` on an untitled buffer opens a save-path prompt.
- **Terminal protocol panel**: `term` launches a real terminal program through ConPTY on Windows. The command to run and the panel title are stored in the shared Scheme variables `term-command` / `term-title`; redefine them in the REPL or in `~/.engawa/init.scm` with `(define term-command "pwsh -NoLogo")` and `(define term-title "PowerShell")`. Any command-line tool can be opened with a custom title and working directory through `(term-run "lazygit" "Lazygit")` or `(term-run-in "cargo" "Cargo" "path")`. The initial `term-command` comes from `ENGAWA_TERM` if set; otherwise Windows uses `%COMSPEC% /K` (usually `cmd.exe`) and Unix uses `$SHELL` (the PTY backend is currently Windows ConPTY). Child processes inherit the environment with `TERM` set to `xterm-256color` when missing or `dumb`, `COLORTERM=truecolor` when empty or missing, and `TERM_PROGRAM=Engawa` when empty or missing; explicit non-dumb values are preserved.

  The built-in VT500/xterm emulator supports: incremental UTF-8 decoding, wide/CJK cells, C0/C1 controls, DEC special-graphics charset and single shifts, tabs and tab stops (`HTS`/`TBC`/`CHT`/`CBT`), scroll regions (`DECSTBM`) and left/right margins, origin/insert/auto-wrap/newline/reverse-video modes, alternate screen buffers (`47`/`1047`/`1049`) with scrollback, cursor save/restore and shapes (`DECSCUSR`), SGR attributes with 16/256/truecolor and colon subparameters, `REP`, insert/delete/erase character and line operations, `DECALN`, OSC 0/1/2 titles, OSC 4/10/11/12 palette and color overrides with queries, OSC 7 working directory, OSC 8 hyperlinks, OSC 52 clipboard writes and queries (writes reach the system clipboard), OSC 104/110–112 resets, DCS `DECRQSS`/`XTGETTCAP` replies, DA1/DA2/DA3, DSR/CPR, `DECRQM`, XTWINOPS size/title queries, focus reporting (`?1004`), bracketed paste (`?2004`), xterm modifyOtherKeys (`?4m`/`>4m`) and X10/1000/1002/1003 mouse tracking with legacy, UTF-8 (`?1005`), SGR (`?1006`), urxvt (`?1015`) and SGR-pixel (`?1016`) encodings. Keyboard input encodes application cursor keys, Alt/Ctrl combinations, F1–F24, modifiers on arrows/editing keys and bracketed paste. Terminal-based tools such as `vim`/`nvim`, `less`, `htop`, `btop`, `tmux`, `git` and full-screen REPLs can run directly.
- **IPC / plugin boundary**: `src/ipc.rs` defines request/response types (list panels, create/close panels, read/write buffers, register clickable regions, invoke commands) and an event queue; `EngawaApp::handle_ipc_request` / `drain_ipc_events` are transport-agnostic entry points.
- **Drag-to-open / transfer**: dropping on a directory panel's content area transfers (left move, right copy, both link, or onto a breadcrumb level); dropping anywhere on a File Set panel adds the paths to that set. Dropping on a panel title — or middle-dragging onto any non-File-Set panel — opens here (directories navigate the target Dir panel; files open in the target Editor or insert a quoted path into Terminal/REPL). Dropping on a column header/empty column opens a new panel in that column; dropping on the global bar opens in the active column. The target panel, column, or global bar gets a semantic outline and matching drag banner naming the operation and destination: danger/error for move, accent for copy/add, success for link, and info for open. Invalid drop locations show a warning/footer banner instead. Dangerous delete/conflict confirmation dialogs are labeled `DANGER` with error-toned borders, titles, and confirmation buttons.
- **Directory history and path editing**: each Dir panel keeps independent back/forward history (`Alt+Left/Right`); click blank space in the path row or press `Ctrl+L` to type a path and jump there.
- **Keyboard shortcuts**: `F2` starts inline rename in a Dir panel; `F5` refreshes; `/` filters; `Space` quick-previews a text file (opens a Preview output panel); `Tab` / `Shift+Tab` cycles panel focus (left to the shell in terminals); `Ctrl+Space` toggles multi-selection in directories.
- **Autosave**: after layout changes, the state file is written back with a 500ms debounce (Canvat still writes the final geometry on normal exit). Directory history, view/sort/dotfile state are persisted, so the most recent layout can recover after a crash.
- **Headless control and demo video**: `src/headless.rs` provides `HeadlessSession` / `HeadlessContext`, injecting the same keyboard, mouse, drag, scroll, paste, and tick events as a real window without creating one, and exporting RGBA frames plus structured JSON state (focused panel, directory entry counts, status bar, etc.) for AI/automation scripts. Rendered frames automatically overlay a pointer ring, drag line, and key/mouse HUD. `cargo run --release --bin demo_video` drives the real application and calls `ffmpeg` to generate a high-resolution MP4 demo video and a clean screenshot; see [`demo/engawa-demo.mp4`](demo/engawa-demo.mp4) and [`demo/engawa-screenshot.png`](demo/engawa-screenshot.png).
- **Bottom status bar**: shows persistent status messages, active background task count, multi-selection count, and shortcut hints. Ephemeral drag banners and grip/window drag hints appear in the top drag strip instead, so they never overwrite the footer status. Narrow frames truncate the footer/banner text with an ellipsis and hide the shortcut hint until there is room; wrapped column/panel command menus keep every wrapped row clickable and push panel content down below the header.

### Shortcuts

| Key | Action |
| --- | --- |
| `F1` | Open contextual Help (keymap global binding; can be rebound) |
| `Ctrl+Shift+P` | Open the quick command selector (`more`) |
| `Ctrl+P` | Open the quick file locator (`locate`) |
| Quick picker modal | Type to fuzzy filter (paste supported); `Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End`/`Tab` select; `Enter` runs/opens; `Esc` cancels; click selects, double-click submits |
| `F3` | Open or focus the persistent Preview panel (Follow mode) |
| `Ctrl+E` | Toggle command-bar edit/use mode |
| `Ctrl+M` | Toggle Maximized for the focused panel (column, or whole workspace when alone) |
| Panel drag square double-click / middle-click | Toggle Maximized / Collapsed (title bar only); the default 3×1 `■` grip responds across all three cells |
| `Ctrl+Space` (command-bar edit mode) | Open command fuzzy completion; `Tab`/`Enter` accepts, `Esc` closes |
| `Enter` (command-bar edit mode) | Switch back to use mode |
| `Ctrl+S` | Save the focused editor panel |
| `Ctrl+W` | Close the focused panel (confirm if unsaved changes) |
| `Ctrl+Q` | Quit (confirm if unsaved changes) |
| `Ctrl+C` / `Ctrl+X` | Copy/cut editor, command-bar, or REPL input selection; in a directory panel copy/cut selected files; send interrupt to a running Scheme evaluation when the REPL has no selection |
| Directory panel drag and drop | Drop on directory content/breadcrumb: left move, right copy, both link; drop on a File Set panel to add paths; drop on panel title, column title/empty column, global bar, or middle-drag: open at the target |
| File Set panel `Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End` | Move the path cursor |
| File Set panel click path / `Enter` | Open the selected file or directory |
| File Set panel `Ctrl+click` / `Shift+click` | Toggle / range-select paths for selection commands and unified file operations (`all`/`invert`/`select`/`collect`/`rm`/`mv`/...) |
| Search panel `Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End` | Move the result cursor and keep it visible |
| Search panel `Enter` | Open the cursor file, or in Matches view jump to its line/column and select the match |
| Search panel click / `Ctrl`/`Shift`-click | Open a result (at line/column in Matches view) / toggle or range-select result paths without opening |
| Properties panel `Up`/`Down`/`PageUp`/`PageDown` | Scroll the metadata buffer; `props` refreshes in place |
| Compare panel `Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End` / click | Move the comparison entry cursor; `next`/`prev` jump between differences |
| Compare panel commands | `left` / `right` sync the cursor entry to that side, `sync` copies only a missing side, `diff` toggles differences-only, `mode` cycles content/size/time, `export` collects differing paths into a File Set |
| Operation Plan panel `Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End` / click | Move the plan cursor / select an entry; `Ctrl`-click toggles and `Shift`-click range-selects entries |
| Operation Plan panel `Space` / `Esc` | Toggle the cursor entry in plan selection / clear plan selection |
| Operation Plan panel commands | `apply` runs the plan; bulk `skip`/`overwrite` act on selected entries or cursor; `rename` edits cursor target; `cancel` discards |
| Directory WDired `Enter` / `Ctrl+S` / `wdir` | Build the rename plan, validate conflicts, and show the preview confirmation |
| Directory WDired `Esc` | Cancel editing without changing the filesystem |
| Directory WDired text keys | Edit file names in place (`Ctrl+Z`/`Ctrl+Y`, `Ctrl+A`, `Ctrl+C`/`Ctrl+X`/`Ctrl+V`, IME, mouse selection) |
| `Ctrl+V` | Paste text (delivered by Canvat as `Event::Paste`); when a directory panel is focused, paste the internal file clipboard (cut entries move) |
| `Ctrl+Z` / `Ctrl+Y` | Editor undo / redo |
| Directory panel `Up`/`Down`/`Left`/`Right`/`PageUp`/`PageDown`/`Home`/`End` | Move the cursor by grid row/column |
| Directory panel `Shift+Arrow` | Range selection |
| Directory panel `Space` / `Ctrl+Space` / `Ctrl+Click` | Quick preview current file / toggle multi-selection / multi-select |
| Directory panel `Ctrl+A` | Select all |
| Directory panel `Enter` / double-click | Enter a directory or open a text file |
| Directory panel `Backspace` | Go to parent directory (restores remembered selection/scroll) |
| Directory panel `Alt+Left` / `Alt+Right` | Back / forward per-panel directory history with selection and scroll restore |
| Directory panel typed characters | Quick locate file/folder by prefix, then substring match |
| Path prompt `Tab` | Complete file/directory paths (common prefix, ambiguous matches listed) |
| Directory panel `Ctrl+L` / click blank path row | Edit and jump to the entered path |
| Directory panel `F2` / `Shift+F2` / `F5` / `/` | Inline rename / WDired / refresh / filter |
| Directory panel `Ctrl+F` / `Ctrl+Shift+F` / `Ctrl+G` | Find names / grep contents / collect into File Set |
| `Tab` / `Shift+Tab` | Cycle panel focus (left to the shell in terminals) |
| REPL `Enter` | Submit evaluation |
| REPL `Up`/`Down` | Input history (moves selection when completion is open) |
| REPL `Tab` / `Ctrl+Space` | Open completion; when open, `Tab` accepts the current candidate |
| REPL `Ctrl+L` | Clear output |
| Terminal panel input | Keyboard input goes straight to the PTY; `Shift`/`Ctrl`/`Alt` combinations, arrows, and function keys are encoded as terminal sequences |
| Terminal `Ctrl+Shift+C` | Copy selected terminal text to the system clipboard (copies screen text when nothing is selected); left-drag selects, `Shift`+drag overrides mouse reporting |
| Terminal `Ctrl+Shift+W` / `Ctrl+Shift+Q` | Close terminal panel / quit the app (so they do not steal the terminal's `Ctrl+W`/`Ctrl+Q`) |
| Terminal wheel / `Shift+PageUp` / `Shift+PageDown` | Scroll terminal scrollback (up to 2000 lines); `Ctrl+Shift+Home` / `Ctrl+Shift+End` jump to top/bottom. When mouse tracking is off (or `Shift` is held), the wheel scrolls history directly; when an application requests mouse tracking, button/drag/move/wheel events are reported to it unless `Shift` overrides tracking. The scrollbar can be clicked/dragged to locate history |

### Default Command Bars

Command names are kept short to fit narrow columns. The default bars are minimal presets; all other commands remain callable through completion, the `help` panel, or by editing a command bar:

- Global: `col tasks help`
- Column: `dir edit term repl close`
- Directory panel: `view find mkdir cp mv ren rm close`
- File Set panel: `add remove cp mv ren close`
- Editor panel: `save find close`
- REPL panel: `stop clear close`
- Tasks panel: `pause cancel clear close`
- Search panel: `find view filter collect close`
- Help panel: `filter clear close`
- Preview panel: `pin follow close`
- Properties panel: `props close`
- Compare panel: `next prev left right sync`
- Operation Plan panel: `apply skip overwrite rename cancel`
- Output panel: `close`
- Terminal panel: `clear close`

Optional commands such as `up ls touch paste sort dirfirst filter hidden bren wdir hash cmp next prev mode diff left right sync run colleft colright fset grep case regex more locate props collapse maximize apply skip overwrite rename all invert select select-regex add remove union intersect exclude export clear undo log places fav sysopen reveal copypath`, and the destructive `rm` in file panels, are intentionally not shown in every default bar; type them in edit mode (`Ctrl+Space` completion), use the quick command selector (`Ctrl+Shift+P`), or find them in `help`.

All built-in commands can be edited into any command bar (the only syntax restriction is space-separated function names, case-insensitive):

| Command | Action |
| --- | --- |
| `ls` | Refresh the current directory panel |
| `up` | Go to the parent directory |
| `open` | Open the selected or cursor item(s) from Directory, File Set, or Search; a single directory cursor navigates in place |
| `cp` / `mv` | Copy/move exactly the selected or cursor item(s) to a destination entered at the prompt; `mv` first opens a dangerous confirmation listing scope, count, sources, and target |
| `rm` | Move selected or cursor item(s) to the Recycle Bin on Windows (permanent delete elsewhere) after a dangerous confirmation showing scope, count, and actual targets |
| `ren` | Rename the single selected/cursor item, or batch-rename multiple selected/cursor items using a template |
| `mkdir` | Create a directory |
| `touch` | Create a file and open it in an editor |
| `save` | Save the editor panel (untitled buffers prompt for a path); commit a WDired directory edit; in a File Set context, export the entire File Set with its file count |
| `wdir` | Enter WDired editable file-list mode in a directory panel; while editing, build and preview the rename plan |
| `hidden` | Toggle visibility of dotfiles starting with `.` (shown by default) |
| `sort` | Cycle sorting by name / natural / extension / size / time |
| `dirfirst` | Toggle directories-first sorting |
| `places` | Open a clickable Places panel (favorites, drives/roots, recent directories) |
| `fav` | Toggle the current directory as a favorite |
| `sysopen` | Open selected files with the OS-associated application |
| `reveal` | Reveal the selection in Explorer/Finder |
| `copypath` | Copy selected path text to the system clipboard |
| `view` | Toggle Directory compact/detailed view, or Search `Files`/`Matches` view |
| `case` | Toggle case-sensitive search and rerun the current Search (`find` or `grep`) |
| `regex` | Toggle regular-expression vs literal search and rerun the current Search |
| `filter` | Filter directory entries, existing Search results (paths and snippets in Matches view), or Help commands by substring |
| `find` | In a Directory opens a name search panel; in Search prompts a name pattern; in Editor searches/selects the next buffer match; in Help filters the command list |
| `grep` | Prompt for a content pattern; searches file contents with ripgrep `--vimgrep` (or the built-in line scanner fallback) and opens a Search panel if needed |
| `fset` | Create a File Set panel from the selected or cursor item(s) in Directory, File Set, or Search; elsewhere open an empty File Set |
| `all` | Select all visible Directory entries, File Set paths, or Search results |
| `invert` | Invert the current selection in Directory, File Set, or Search |
| `select` | Prompt for a wildcard and select matching files |
| `select-regex` | Prompt for a regular expression and select matching files |
| `collect` | Create a File Set from the selected or cursor item(s) (Directory / File Set / Search; never implicitly all results; in Compare use `export` for differing paths) |
| `union` | Merge another File Set panel, `.fset` file, or path list into this File Set |
| `intersect` | Keep only paths also present in another File Set / `.fset` / path list |
| `exclude` | Remove paths present in another File Set / `.fset` / path list |
| `add` | Add `;`-separated paths or load a `.fset` file into the current File Set |
| `remove` | Remove selected entries (or the cursor entry) from the current File Set without touching disk |
| `export` | Export the entire File Set paths to a `.fset` text file; in a Compare panel, export differing paths to a new File Set |
| `undo` | Safely reverse the latest reversible rename, or unchanged non-overwriting copy/move, after checking fingerprints/paths |
| `log` | Open an Output panel with the current session's operation log |
| `help` | Open a searchable command discovery panel for the current context |
| `more` | Open the modal quick command selector with fuzzy filtering, shortcuts, and availability reasons (`Ctrl+Shift+P`) |
| `locate` | Open the quick file locator scanning the current context root in the background (`Ctrl+P`) |
| `props` | Open metadata Properties for selected/cursor item(s), or refresh the focused Properties panel |
| `collapse` | Toggle the focused panel between Normal and Collapsed (one-row title/command bar only) |
| `maximize` | Toggle the focused panel between Normal/Collapsed and Maximized (fills its column, or the whole workspace when alone) |
| `preview` | Open/focus the persistent Preview panel, following the current Directory/File Set/Search cursor |
| `next` / `prev` | In a Compare panel, jump to the next / previous difference (wrapping around) |
| `mode` | In a Compare panel, cycle content / size / time comparison mode and recompute in the background |
| `diff` | In a Compare panel, toggle showing differences only |
| `left` / `right` | In a Compare panel, sync the cursor difference to the left / right side (copies right → left or left → right; overwrites use the conflict confirmation) |
| `sync` | In a Compare panel, copy the cursor difference to whichever side is missing it (refuses entries present on both sides) |
| `pin` | In a Preview panel, toggle Pin (freeze current file) / Follow modes |
| `follow` | Make the existing Preview panel follow the cursor of its source/current file-view panel |
| `pause` | Pause or resume the selected task in a Tasks panel |
| `apply` | In an Operation Plan panel, dispatch the reviewed plan |
| `skip` | In an Operation Plan panel, toggle skipping the cursor entry |
| `overwrite` | In an Operation Plan panel, mark/clear overwrite for the cursor conflicting target |
| `rename` | In an Operation Plan panel, edit the cursor entry's target path |
| `cancel` | Cancel the selected task in a Tasks panel, or discard a focused Operation Plan panel |
| `clear` | Clear directory filter, REPL output, finished tasks, search results/filter, entire File Set (reports count), terminal, or Help filter |
| `close` | Close the panel; in a column command bar, close the whole column (confirm if unsaved changes) |
| `col` | Add a column |
| `dir` / `edit` / `term` / `repl` / `tasks` | Create the corresponding panel (or column, for `col`) in the current column |
| `stop` | Interrupt a running Scheme evaluation (also `Ctrl+C` in the REPL) |
| `bren` | Batch rename: enter a `{n}` / `{name}` / `{ext}` / `{old}` template, preview first, then confirm |
| `hash` | Submit background FNV-1a 64 hash tasks for the selected or cursor item(s); status reports the scope |
| `cmp` | Open an interactive Compare panel for exactly two selected/cursor items (directories or files; content, size, time, and structure comparison) |
| `paste` | Paste the internal file clipboard into the current directory panel (moves when cut) |
| `run` | Prompt for a command and run it in the background with the system shell; output goes to an output panel |
| `colleft` / `colright` | Move the current column one position left/right |
| `term` | Open a terminal protocol panel in the current column (Windows ConPTY; runs the command in Scheme variable `term-command` with title from `term-title`) |

`help` opens a `Commands / <context>` buffer with typing-to-filter, `Up`/`Down` selection, and `Enter`/double-click execution in the originating context; it shows metadata tags and user-defined Scheme procedures alongside contextual built-ins. `pause` toggles pause/resume on the selected Tasks-panel task (`Up`/`Down`/`Home`/`End` or click selects a task; `cancel` stops it). `collect` creates a File Set from the resolved selection/cursor scope, while `remove` only removes selected or cursor entries from a File Set. `union` / `intersect` / `exclude` combine the entire current File Set with another File Set panel when one exists, or prompt (stating the File Set count) for `;`-separated paths / a `.fset` file; `select` and `select-regex` use the built-in wildcard and regular-expression matchers. All file operations (`cp`/`mv`/`rm`/`ren`/`bren`/`hash`/`cmp`/`open`/`sysopen`/`reveal`/`copypath`) share the unified scope: explicit selection wins, otherwise the cursor item; operate on a whole File Set by selecting all first or by using whole-set commands such as `export`/`clear`/set algebra. `cp`/`mv` default to another directory panel's path when one exists; entering a destination for `mv` opens a `DANGER` confirmation listing scope, count, all sources (or first items plus remainder), and destination before any file changes. Existing destination files open a per-file conflict flow (`Overwrite` or `Skip` for each conflict, `Cancel` aborts the whole pending transfer before tasks start) showing the operation, source, destination, and total count. `rm` shows a `DANGER` confirmation with scope/count and actual targets first and moves items to the Recycle Bin on Windows; `ren` / `mkdir` / `touch` show prompts and refresh the directory. Batch rename completes safely in two phases (supporting name swaps) and previews the first few changes before applying. WDired (`wdir`) edits the directory list itself as a multiline buffer and only builds the rename plan on commit (`Enter` / `Ctrl+S` / `wdir`); validation catches changed line counts, empty names, path separators, duplicate targets, and existing-destination conflicts before the preview confirmation, while `Esc` discards the edit. A File Set can gather paths from multiple directories, convert the current selection/cursor with `fset`, export/import the entire `.fset` text list, and run `cp`/`mv`/`rm`/`ren`/`hash` over the selected or cursor scope (use `all` first for every member); its paths are persisted with the workspace layout and remapped after batch rename. `hash` / `run` results appear in the task panel and status bar, while `cmp` opens the interactive Compare panel (the low-level Scheme `(fs-compare ...)` still submits a comparison task); `run` opens an output panel on completion and strips ANSI escape sequences from the output. When `run` receives an interactive shell (such as `pwsh` / `powershell` / `cmd` / `bash`), it opens a terminal panel instead, avoiding stdin/stdout redirection issues with shell profile/ReadLine initialization and avoiding an extra console window. Search result rows are clickable to open files or directories; in Matches view, rows show `path:line:column` plus the matching snippet and open the editor at that location with the match selected.

## Shared Scheme Kernel

The whole workspace uses a single Steel (R7RS Scheme) engine running on a dedicated worker thread. The UI thread never executes Scheme code; host API calls send explicit context over a request/reply channel to the UI thread, which replies while handling events, and the worker wakes repaint through Canvat's `RepaintHandle`. Long-running computations (such as infinite loops) can be interrupted through `ThreadStateController::interrupt`.

### Built-in Scheme API

Zero-argument built-ins that act on the current invocation context (using the same public API as user-defined commands):

```
ls up open cp mv rm ren bren wdir mkdir touch save close
col dir edit repl tasks find grep case regex fset collect all invert select select-regex union intersect exclude add remove export undo log help more locate props preview pin follow apply skip overwrite rename pause cancel hidden sort dirfirst view places fav sysopen reveal copypath filter clear stop
hash cmp next prev mode diff left right sync paste run term colleft colright
```

Built-ins with arguments:

```scheme
(term-run "lazygit" "Lazygit") ; open any CLI tool with a terminal panel title (title may be empty)
(term-run-in "cargo" "Cargo" "C:/path/to/repo") ; same, with an explicit working directory
(context)                      ; current execution context description string
(notify "message")             ; set the status-bar message
(open-path "relative/or/abs")  ; open a directory or text file in the current context
(fs-copy "src" "dst")          ; submit a background copy task and return its id; errors if destination exists
(fs-copy-overwrite "src" "dst")
(fs-move "src" "dst")
(fs-move-overwrite "src" "dst")
(fs-delete "path")             ; submit a background recursive delete task (no confirmation dialog for programmatic calls)
(fs-hash "path")               ; submit a hash task and return its id
(fs-compare "a" "b")           ; submit a comparison task and return its id
(run-command "cmd /c dir")     ; run an external program in the background in the invocation context's cwd; returns task id
(task-cancel 3)                ; cancel a task (active or queued); returns whether it was found
(task-status 3)                ; return a status string
(list-files "C:/work")         ; recursively list files under a directory, sorted by path
(file-set '("a.txt" "sub/b.txt")) ; open a new File Set panel with these paths; returns panel id
(file-set-add '("c.txt"))      ; add paths to the current File Set panel; returns number added
(bind-key "Directory" "F6" "hash") ; bind a scoped shortcut to a command (scope + normalized chord)
(selected-paths)               ; return explicit selection, or the cursor item, in a Directory / File Set / Search
(selected-path)                ; return the first selected path
(file-size "a.txt")            ; file size in bytes (integer)
(file-mtime "a.txt")           ; modification time in Unix seconds (alias: file-modified)
(file-extension "a.rs")        ; lowercase extension without dot ("rs")
(file-name "C:/work/a.txt")    ; final path component ("a.txt")
(file-exists? "a.txt")         ; boolean
(file-contains? "a.txt" "TODO") ; substring content test (boolean)
(file-matches? "a.txt" "^TODO") ; regular-expression content test (boolean)
(displayln "hello") (display "x") (write-line "x") (newline) (print "x") (println "x")
```

Scheme can generate a file set dynamically from the recursive file listing and standard list procedures such as `filter`. For example, select recent large Rust files containing `TODO`:

```scheme
(file-set
  (filter
    (lambda (path)
      (and (string=? (file-extension path) "rs")
           (> (file-size path) 100000)
           (file-contains? path "TODO")))
    (list-files "C:/work")))
```

`file-matches?` uses the same dependency-free regex engine as `select-regex`, so `(file-set (filter (lambda (p) (file-matches? p "TODO|FIXME")) (list-files "C:/work")))` also works. `union`, `intersect`, and `exclude` are available to Scheme as zero-argument context actions on a File Set panel as well.

The command-bar `filter` action is dispatched by the host directly, so it does not shadow Scheme's standard `(filter pred list)` procedure.

`display` / `displayln` and similar output are redirected to the REPL panel; without an open REPL they appear in the status bar.

Example: define a command in the REPL, type `greet` in any command bar's edit mode, then switch to use mode and click it:

```scheme
(define (greet)
  (displayln "hello from Scheme")
  (notify "greet finished"))
```

`~/.engawa/init.scm`, if present, is evaluated once in the shared runtime at startup. For example, set the default terminal and its title there with `(define term-command "pwsh -NoLogo")` and `(define term-title "PowerShell")`; redefining/reassigning those variables in the REPL takes effect on the next `term` invocation. You can also call `(term-run "command" "window title")` or `(term-run-in "command" "window title" "cwd")` from the REPL or a command to launch arbitrary command-line tools.

## Headless Control and Demo Video

```rust
use engawa::headless::HeadlessSession;

let mut session = HeadlessSession::new(140, 38, start_dir);
session.key_simple(canvat::Key::F(5), false, false, false);
session.click(canvat::MouseButton::Left, 12, 5);
let frame = session.render_frame()?; // RGBA frame with input HUD/pointer overlay
let state = session.snapshot_json(); // structured app state for AI/assertions
```

Generate a demo video from the command line (`ffmpeg` must be in `PATH`):

```powershell
cargo run --release --bin demo_video -- --out demo/engawa-demo.mp4 --fps 24
# Optional: override pixel density / x264 quality, or choose output paths
cargo run --release --bin demo_video -- --font-height 32 --crf 13 --screenshot demo/engawa-screenshot.png
# Render a single PPM frame as a headless rendering smoke check
cargo run --release --bin demo_video -- --smoke --out demo/smoke.ppm
```

The generated demo is [`demo/engawa-demo.mp4`](demo/engawa-demo.mp4) (2240×1596, 24 FPS). The README embeds a GitHub-hosted copy through a user-attachments `<video>` tag, like Mixture's README, so GitHub renders a native inline video player on the repository homepage. It exercises directory hover/selection, `Space` quick preview, `F2` inline rename, switching between compact multi-column and detailed list views, adding a new column, opening a REPL, defining a Scheme command and invoking it from a panel command bar, dragging a panel to another column, dragging a file into an empty column to open an editor, and the pointer/drag-line/key HUD overlay. The demo workspace is created under the relative `target/engawa-demo` directory and removed afterwards, so frames and screenshots contain only demo files and no user-specific paths.

The script also writes a clean high-resolution screenshot (without the synthetic HUD/pointer overlay) to [`demo/engawa-screenshot.png`](demo/engawa-screenshot.png); both are shown in [Screenshot & Demo](#screenshot--demo).

## Architecture

| Module | Responsibility |
| --- | --- |
| `src/layout.rs` | Pure geometry: column/panel rectangles, title prefixes, command bars, top-right drag squares, divider hit zones, proportional sizing |
| `src/workspace.rs` | Workspace model: columns, panels, focus, explicit contexts, add/remove/move/resize, layout snapshot restore |
| `src/buffer.rs` | Unified logical character buffer: wraps Canvat `TextInputState` editing core and overlays semantic style spans, executable hotspots, row selection, vector decorations, and custom rendering |
| `src/commands.rs` | Command-bar lexical tokenization (function names only) with layout-only `|` separators, defined/undefined annotations, invocation context descriptions, contextual command metadata catalog |
| `src/file_view.rs` | Lightweight `FileView` contract shared by Directory, Search, and File Set panels (visible paths, cursor, unified selection with hidden-selection reporting, optional filter, refresh, open target); app scope/selection/activation, preview follow/sync, and refresh use the shared contract |
| `src/operation_journal.rs` | Serializable operation history and undo records (rename plans, copy/move source/destination/fingerprint metadata), persisted with the workspace state |
| `src/operation_plan.rs` | Structured `FileOperationPlan` model and conflict/confirmation policies for copy/move/link/delete commands, drag/drop, and paste; source snapshots, target resolution, pending-conflict detection, estimated bytes, and confirmation text; interactive `OperationPlanPanel` lives in `panels.rs` |
| `src/compare.rs` | Background bounded file/directory comparison worker: content/size/time modes, byte-offset and bounded text-diff details, structure entries, cancellation, and first-difference scanning |
| `src/panels.rs` + `src/panels/` | Panel facade and re-exports; panel families live in focused modules (`directory`, `places`, `editor`, `repl`, `tasks`, `output`, `preview`, `help`, `operation_plan`, `compare`, `properties`, `search`, `fileset`) plus shared tests. Covers Directory, editor, REPL, task (selectable), search (name/content, Files/Matches, filter and regex/case modes), File Set, Places, Help, Preview, Properties, Compare, Operation Plan, and output panel state and logical-buffer content generation; unified selection and File Set algebra; WDired edit buffers and batch rename planning/rollback; directory watch timestamps |
| `src/pattern.rs` | Dependency-free wildcard and regular-expression matcher used by `select` / `select-regex` and Scheme content predicates |
| `src/quick_pick.rs` | Quick picker state, fuzzy filtering/shared fuzzy matcher, overlay geometry, and background bounded directory scanner for the file locator (alphabetical path batches, `.git` skipped, symlink directories not descended, relative labels) |
| `src/fs_ops.rs` | Synchronous filesystem primitives: conflict checks, chunked copy progress, cancel/pause, recursive copy/delete, Recycle Bin move, hash, compare, recursive name/content search with literal/regex/case options and line/column hits, directory/file listing |
| `src/tasks.rs` | Background task queue: max 2 concurrent tasks with queuing, copy/move/delete/recycle/hash/compare/search/content-search (ripgrep `--vimgrep` + parser/fallback)/process tasks, progress, cancel, pause/resume |
| `src/ipc.rs` | Transport-agnostic IPC/plugin request, response, and event types |
| `src/terminal.rs` | Windows ConPTY PTY backend, VT/ANSI terminal emulator, keyboard/paste/mouse input encoding, terminal panel |
| `src/scheme.rs` | Steel Scheme worker thread, host request bridge, built-in registration, interruption, defined-procedure enumeration |
| `src/app.rs` + `src/app/` | Canvat `App` entry point, shared application types/state, public/headless/session wrappers and `AppContext` abstraction for real-window and headless modes. Focused submodules: `completion`, `dispatch`, `drag`, `input`, `ipc`, `mouse`, `navigation`, `operations`, `prompts`, `quick_pick`, `render`, `scope`, `search`, `session`, `util`, and shared tests. Reusable models still live in `file_view`, `operation_plan`, `operation_journal`, `quick_pick`, and `compare` |
| `src/dispatch.rs` | Unified action request/source vocabulary and static context-availability checks |
| `src/keymap.rs` | Scoped configurable keymap, normalized key chords, default bindings, chord labels |
| `src/headless.rs` | Headless control interface: `HeadlessContext` / `HeadlessSession`, event injection, RGBA frame rendering, input HUD overlay (pointer/drag line/key hints), and JSON state snapshots |
| `src/bin/demo_video.rs` | Headless demo script: drives the real EngawaApp and writes an MP4 demo through `ffmpeg` |
| `src/bin/guide_screens.rs` | Headless screenshot generator for the Chinese usage guide (`docs/usage.zh-CN.md`): drives the app in off-screen mode and writes PNGs via `ffmpeg` |
| `build.rs` | Compiles `Engawa.ico` with `rc.exe` at build time and links it as the exe icon resource |

### Key Technical Choices

- **Canvat reuse**: `View` grid, boundary rules (column dividers), `ScrollState` vector scrollbars, `TextInputState` editing/selection/IME primitives, `VectorCanvas` progress bars, `Theme::orange()`, borderless integrated window controls, and window drag regions.
- **Logical Buffer**: directory listings, text files, REPL output/input, command bars, task lists, search output, File Set lists, and output panels are all `LogicalBuffer` values, not separate per-panel GUI widget systems; IME pre-edit text is also rendered inline at this layer.
- **FileView boundary**: Directory, Search, and File Set expose one small `FileView` contract for visible paths, cursor, unified selection (including hidden selected Search results), optional case-independent filter support, refresh, and activation targets. Shared app code resolves file scopes, runs `all`/`invert`/`select`/`clear` selection commands, follows previews, and triggers Enter/click activation through this contract; panel-specific behavior such as directory navigation/history, search tasks, and File Set algebra stays local to each panel.
- **Scheme choice**: Steel 0.8.3 (`steel-core`, crate library name `steel`) because it is a fairly complete R7RS Scheme in pure Rust with closures/macros/GC, host Rust function registration, optional synchronous execution, and `ThreadStateController` evaluation interruption. `stak` is smaller but lacks dynamic REPL compilation support and built-in interruption control; Guile/Chibi bindings require external C libraries and system installation, which does not fit a single-file Windows prototype.
- **Async isolation**: Scheme evaluation and file tasks run on background threads; the UI polls results through channels and only draws, so browsing, editing, and layout adjustments remain responsive during large copies.

## Tests and Checks

```powershell
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build --release
```

Tests run headlessly and off-screen: layout/command/buffer/task/filesystem/search tests call pure models directly, UI drawing tests render through `canvat::Buffer` without opening a real window, and Scheme runtime tests start on a worker thread and are shut down before finishing.

## Known Limitations and Open Issues

- Command bars currently support only space-separated function names, not expression/argument syntax.
- Copy/move conflicts are resolved per file with Overwrite / Skip / Cancel, but automatic rename-on-conflict and overwrite-all shortcuts are not available yet.
- The operation journal persists across sessions, but undo still covers only rename plans and non-overwriting copy/move tasks whose destination fingerprint is unchanged; overwriting copy/move, delete/hash/search tasks are logged without automatic undo. Undoing a delete requires restoring from the Recycle Bin in Explorer. Operation Plan panels persist with the layout; bulk skip/overwrite act on explicit plan-entry selection or the cursor, `rename` edits the cursor entry target, and unresolved conflicts still fall back to the per-file modal during `apply`.
- Properties does not recursively size or hash directories (to avoid the expected Disk Usage-style performance risk); file hashing is bounded to 8 MiB synchronously, encoding is classified from a 64 KiB sample plus BOM, and Git support only detects the enclosing repository root.
- Compare is bounded to 10,000 entries per tree and reports truncation; text diff preview only covers two single-file roots up to 512 KiB / 200 lines and truncates output to 120 diff lines, while binary comparisons report only the first differing byte offset and there is no byte-level diff viewer. Selective sync is per cursor entry (no bulk mirror-all), refuses type changes or replacing an existing directory, and has no three-way merge or ignore-pattern support.
- Search result rows show the matching line (single-line snippet) rather than surrounding context lines; name search and the built-in content fallback scan for matches locally, while content search uses ripgrep `--vimgrep` when available (default content options are case-insensitive regex). Both run in the task queue and can be cancelled/paused.
- Quick file locate scans up to 20,000 entries under the current context root, skips `.git`, and does not descend into symlinked directories; very large trees may require locating from a narrower root. The quick command selector lists all defined Scheme commands, including low-level helpers, so filtering is recommended on a large user-defined environment.
- Recycle Bin support is Windows-only; other platforms use permanent delete. Automatic directory refresh is timestamp-polling based (about 750 ms) rather than OS change notifications, so external changes may take up to a second to appear and edits to existing file contents are not watched.
- The task queue runs at most 2 active tasks by default and queues the rest; pausing an external process pauses polling but still depends on its own output to finish.
- Editor undo uses lightweight snapshots; `find` selects the next case-insensitive text match and wraps around, but interactive replace UI, syntax highlighting, and encoding conversion are not implemented.
- REPL completion currently uses global bindings, built-ins, and macros from the shared environment and does not resolve unevaluated local `let` / `lambda` lexical variables; REPL input is still single-line.
- New untitled buffers persist their text with the layout, but multiple untitled panels share the same title; saving does not overwrite an existing path.
- The IPC/plugin boundary is currently in-process request/response types and an event queue, with no named-pipe/local-socket transport or dynamic host loading.
- Search panel live result rows and task list state do not persist with the workspace layout (search root/pattern/mode/options/view do persist and the search must be rerun to repopulate results); Help panels are session-only and are dropped on restore; output panel text and File Set panel paths are saved with the layout, and very large external command output can make the state file large.
- Help lists contextual built-in metadata and user-defined Scheme procedures; command metadata is optional for user procedures, and command bars still contain only space-separated names, not argument expressions.
- File Sets are flat normalized path lists; `select` / `select-regex` operate on the panel's displayed entries/paths, while `add` itself still accepts exact paths or `.fset` files. File operations on a File Set follow the same explicit-selection-or-cursor scope as Directory and Search; run `all` first to operate on the entire set. `union` / `intersect` / `exclude` use the first other non-empty File Set panel when present (otherwise they prompt with the entire File Set count), so with three or more File Set panels you can keep exactly two open for deterministic direct operands. Copy/move/delete tasks change the filesystem asynchronously and do not automatically prune entries that become missing (missing paths are shown in the error color), while batch rename does remap set paths.
- WDired currently edits file names and extensions in place within the same directory; changing permissions or moving entries to another path is not implemented yet, and the editable line count is fixed (add/remove files with normal directory commands instead).
- Directory loading is asynchronous; initial large loads stream in chunks of 512 entries so the panel becomes usable progressively, but refreshes keep the previous listing until the replacement completes and directory rendering still rebuilds the full logical buffer text on each directory change (the grid renders only visible rows).
- Internal directory-panel drop supports left-move, right-copy, and both-link; Explorer drag-in currently only copies. Use file-clipboard cut+paste or `mv`/`paste` for moves.
- The terminal protocol backend currently implements only Windows ConPTY; Unix pseudo-terminals are not wired up yet. The VT emulator covers the common subset needed by CLI/TUI tools but does not yet support sixel/Kitty graphics protocols.
- Terminal panels render as native grids rather than `LogicalBuffer`; their processes terminate when the panel closes, and restoring a layout restarts the recorded terminal command.
- The Canvat dependency is pinned to git revision `d34c23c4f408c2ea4f7c68332f9c9635efacd852`; updating requires explicitly changing the revision.
- Binary size is dominated by the `steel-core` Scheme compiler/VM/numeric libraries and embedded prelude; `canvat` is only about 200 KiB of code. The default release configuration produces roughly 8 MB, accepted without extra size optimization.

## License

Engawa is free software licensed under the GNU General Public License v3.0 or later (`GPL-3.0-or-later`). See [LICENSE](LICENSE) for the full license text.
