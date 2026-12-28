# Engawa

Engawa 是一个受 Acme 启发、基于 Rust、Canvat 和 Scheme 的可编程文件管理器原型。
它首先是文件管理器，其次才提供文本编辑与可编程工作环境；默认双栏只是初始布局，
不是固定的双窗格文件管理模式。

## 运行

```powershell
cargo run --release
```

- 窗口使用 Canvat 的无边框模式（`WindowConfig::borderless(true)`，集成式窗口控件）。
- 配色固定使用 Canvat 的 `Theme::orange()`（Orange / Claude 暖纸色主题）。
- 窗口/任务栏图标在构建时由 `build.rs` 调用 Windows SDK 的 `rc.exe` 将 `Engawa.ico`
  编译为资源并链接进 exe，运行时通过 `WindowConfig::icon_resource(1)` 加载；不再依赖
  可执行文件旁边的 `.ico` 文件。
- 依赖固定到 git rev 的 Canvat 源码以及纯 Rust 的 R7RS Scheme 实现
  `steel-core` 0.8.3。

## 界面与交互

- **列式工作空间**：横向排列的若干列；每列有自己的命令栏和纵向堆叠的面板。
  默认启动两栏：左栏打开当前目录的面板，右栏为空，等待用户打开内容。
- **三个层级的命令栏**：
  - 全局命令栏位于第 0 行左侧；
  - 列命令栏位于每列顶部，列宽不足时同样自动折行，下方区域相应下移；
  - 面板命令栏位于每个面板标题行，标题前缀与右上角拖动方块不参与编辑；
    标题和命令列表在同一 tag 行内连续排布，列宽不足时一起从行首折行成多行
    （类似 Acme/Anvil 的 tag 标题折行），面板内容相应下移。
- **命令栏双状态**：顶部右侧的 `USE` / `EDIT` 按钮或 `Ctrl+E` 切换。
  - 编辑模式：普通单行文本编辑，可输入、删除、选择、复制、粘贴 Scheme 函数名；
  - 使用模式：函数名以普通文字显示并可点击调用；未定义/非法名称保留原文并用
    错误色标记（不再加粗或加下划线），点击不会执行。
  - 编辑模式：带与 REPL 相同的模糊补全弹出框（`Ctrl+Space` 显式打开，`Tab`/`Enter`
    接受，`↑/↓` 选择）。
  - 在编辑模式按 `Enter` 也会结束编辑并切回使用模式。
  - 调用时始终传入明确的执行上下文（全局 / 列 / 面板 / REPL）；Scheme 中可用
    `(context)` 查询，字符串形如 `panel:<column>:<panel>:<kind>:<path>`。
- **文本自动折行**：列菜单、面板标题/命令栏、目录路径与文件列表、编辑器、REPL
  输入/输出、任务、搜索和输出面板都按可用宽度折行；REPL 输入折行时输入区自动向上扩展。
- **目录视图**：目录面板默认采用类似 Linux `ls` 的无详细信息多列模式，只显示文件名；
  每列宽度按该列自身最长文件名计算，并尝试能放下的最大列数，单个长文件名只加宽所在列；
  排列顺序为行优先（保持 Anvil 风格，上下键按整行移动，左右键按单元格移动）。
  用 `view` 命令可在多列模式和带类型/大小/时间的详细列表之间切换。以 `.` 开头的
  点文件默认显示，可用 `hidden` 命令切换隐藏/显示；视图模式、排序和点文件开关随布局
  持久化。目录内容在后台线程读取，加载时显示 `(loading...)`，不会阻塞 UI；悬停高亮、
  Shift 范围选择、数字/字母 type-ahead 跳转和回车/双击打开均在多列模式下支持。
- **面板拖动方块**：每个面板右上角的 `█`。左键拖动：
  - 同列内越过其他面板中点时重新排序；
  - 拖到其他列时按落点插入到该列；
  - 下方面板方块在同一位置纵向拖动时调整它与上一个面板的高度；
  - 拖动中 `Esc` 取消并恢复布局。
- **列分隔线**：使用 Canvat 边界规则像素级绘制，不占用字符格；调整列宽只通过每列
  命令栏右上角的 `█` 小方块拖动，分隔线本身不再作为拖动热区。
- **Acme 风格多键拖动**：左键、右键、左右键同时按住（chord）拖动在不同区域执行不同操作：
  - 面板右上角 `█`：左键移动/重排，并在原槽位内纵向拖动时调整与上方相邻面板的高度；右键与指针下的面板交换位置；左右键同时按住并在双键松开后均分该列面板高度。
  - 列右上角 `█`：左键调整相邻列宽；右键左右拖动重排列顺序；左右键同时按住并在双键松开后将各列宽度均分。
  - 终端内容：左键字符选择；右键整行选择；左右键同时拖动矩形块选择（`Ctrl+Shift+C` 复制）。
  - 终端滚动条：左键按下立即响应并绝对定位；右键按下立即响应并按 3 行/格相对滚动；不使用左右键 chord。
  - 目录文件拖动：左键拖动移动；右键拖动复制；左右键同时按住拖动创建硬链接/符号链接。
  - 目录面板首行路径按目录层级显示为可点击面包屑：左键点击任一级进入该目录；文件可拖到任一级上（左键移动、右键复制、双键链接）；悬停时高亮目标层级。
  - 非滚动条拖动在鼠标松开时生效；左右键 chord 需要先按下一个键再按下另一个键，并在两个键都松开后才执行对应动作（单独松开其中一个不会提前触发）。
- **滚动条**：位于各面板内容右侧，使用 Canvat 矢量滚动条。
- **布局持久化与列重排**：列顺序、列宽、面板权重、面板命令栏与全局命令栏通过
  Canvat `Context::state_value` 保存到 `WindowConfig::state_path`（Windows 下为
  `%LOCALAPPDATA%\engawa\state.txt`，与窗口位置/尺寸共用状态文件）。目录、编辑器、
  REPL、任务、搜索与输出面板都会恢复；`colleft` / `colright` 可移动当前列。
- **IME 组合文本**：`Event::Composition` 会传给当前可编辑的逻辑缓冲区（编辑器、
  REPL 输入、命令栏或模态输入框），逻辑缓冲区在光标处内联绘制预编辑文本并把后缀右移。
- **REPL 弹出补全**：输入标识符时自动弹出补全列表，或按 `Tab` / `Ctrl+Space`
  主动打开；候选来自共享 Steel 环境，包括内置过程、宏以及用户通过 `(define ...)`
  定义的函数和变量。匹配参考 roxy-can 脚本编辑器的 fuzzy 规则：大小写不敏感，
  精确前缀优先，其次连续子串，最后是有序子序列（边界命中与更小间隔得分更高；
  例如 `clwd` 可以匹配 `columnwidth`）；类似 filter picker 会去重并最多保留
  64 个候选。用 `↑/↓` / `PageUp/PageDown` 选择，`Tab` / `Enter` 接受，`Esc`
  关闭；也支持鼠标点击候选项。
- **编辑新缓冲区**：`edit` 直接在当前列打开一个空白的 untitled 编辑器面板，不再询问
  文件路径；`save` 或 `Ctrl+S` 对 untitled 缓冲区会弹出保存路径提示。
- **终端协议面板**：`term` 在 Windows 上通过 ConPTY 启动真实终端程序。要启动的命令
  和面板标题分别保存在共享 Scheme 变量 `term-command` / `term-title` 中，可在 REPL 或
  `~/.engawa/init.scm` 里 `(define term-command "pwsh -NoLogo")`、
  `(define term-title "PowerShell")` 重新定义；任意命令行工具可用
  `(term-run "lazygit" "Lazygit")` 或 `(term-run-in "cargo" "Cargo" "路径")` 直接打开带自定义标题和工作目录的终端面板。`term-command`
  初始值优先取环境变量 `ENGAWA_TERM`，否则 Windows 为 `%COMSPEC% /K`（通常 `cmd.exe`）、
  Unix 为 `$SHELL`。
  内建 VT/ANSI 模拟器支持光标移动、擦除、SGR 颜色、滚动区域、回滚缓冲、备用屏幕、
  OSC 标题、DA/DSR 应答、应用方向键、bracketed paste 与基础鼠标上报；可直接运行
  `vim`/`nvim`、`less`、`htop` 等基于终端协议的工具。
- **IPC / 插件边界**：`src/ipc.rs` 定义请求/响应（列面板、创建/关闭面板、读写缓冲区、
  注册可点击区域、调用命令）与事件队列；`EngawaApp::handle_ipc_request` /
  `drain_ipc_events` 是传输无关的接入点。
- **拖放到目标打开 / 转移**：目录面板内容区按左键移动、右键复制、双键链接、拖到面包屑层级转移；
  拖到面板标题或中键拖到任意面板 = 在这里打开（目录进入目标 Dir 面板，文件在目标 Editor
  打开或在 Terminal/REPL 插入带引号路径）；拖到列标题/空列 = 在该列新建面板打开；拖到全局栏 =
  在活动列打开。目标面板/列/全局栏会高亮描边并显示状态提示。
- **目录历史与路径编辑**：每个 Dir 面板维护独立后退/前进历史（`Alt+Left/Right`），
  点击路径行空白处或 `Ctrl+L` 可输入任意路径跳转。
- **键盘快捷操作**：`F2` 在 Dir 面板内联重命名当前项；`F5` 刷新；`/` 过滤；
  `Space` 快速预览文本文件（打开 Preview 输出面板）；`Tab` / `Shift+Tab` 切换面板焦点
  （终端内保留给 shell）；`Ctrl+Space` 在目录中切换多选。
- **状态自动保存**：布局变化后 500ms 防抖自动写回状态文件（窗口正常退出时仍由 Canvat
  写入最终几何状态），并持久化目录历史、视图/排序/点文件状态，崩溃后可恢复最近布局。
- **无头控制与演示视频**：`src/headless.rs` 提供 `HeadlessSession` / `HeadlessContext`，
  可在无窗口模式下注入与真实窗口相同的键盘、鼠标、拖拽、滚轮、粘贴和 Tick 事件，导出
  RGBA 帧和结构化 JSON 状态（焦点面板、目录条目数、状态栏等，便于 AI/自动化脚本）。
  渲染帧会自动叠加鼠标指针/拖拽线/按键 HUD。`cargo run --release --bin demo_video`
  会驱动真实应用并调用 `ffmpeg` 生成演示视频，示例见
  [`demo/engawa-demo.mp4`](demo/engawa-demo.mp4)。
- **底部状态栏**：显示状态消息、活动后台任务数及快捷键提示。

### 快捷键

| 按键 | 作用 |
| --- | --- |
| `Ctrl+E` | 切换命令栏编辑/使用模式 |
| `Ctrl+Space`（命令栏编辑模式） | 打开命令模糊补全；`Tab`/`Enter` 接受，`Esc` 关闭 |
| `Enter`（命令栏编辑模式） | 切回使用模式 |
| `Ctrl+S` | 保存当前聚焦的编辑器面板 |
| `Ctrl+W` | 关闭当前聚焦面板（有未保存修改时确认） |
| `Ctrl+Q` | 退出（有未保存修改时确认） |
| `Ctrl+C` / `Ctrl+X` | 复制/剪切编辑器、命令栏或 REPL 输入选区；在目录面板中复制/剪切选中文件；REPL 无选区且正在求值时发送中断 |
| 目录面板拖放 | 拖到目录内容/面包屑：左键移动、右键复制、双键链接；拖到面板标题、列标题/空列、全局栏或中键拖动：在目标处打开 |
| `Ctrl+V` | 粘贴文本（由 Canvat 窗口后端投递 `Event::Paste`）；目录面板聚焦时粘贴内部文件剪贴板（剪切则移动） |
| `Ctrl+Z` / `Ctrl+Y` | 编辑器撤销 / 重做 |
| 目录面板 `↑/↓/←/→/PageUp/PageDown/Home/End` | 按网格行列移动光标 |
| 目录面板 `Shift+方向键` | 范围选择 |
| 目录面板 `Space` / `Ctrl+Space` / `Ctrl+单击` | 快速预览当前文件 / 切换多选 / 多选 |
| 目录面板 `Ctrl+A` | 选择全部 |
| 目录面板 `Enter` / 双击 | 进入目录或打开文本文件 |
| 目录面板 `Backspace` | 返回上级目录 |
| 目录面板 `Alt+Left` / `Alt+Right` | 后退 / 前进目录历史 |
| 目录面板 `Ctrl+L` / 点击路径行空白处 | 编辑并跳转到输入路径 |
| 目录面板 `F2` / `F5` / `/` | 内联重命名 / 刷新 / 过滤 |
| `Tab` / `Shift+Tab` | 切换面板焦点（终端内保留给 shell） |
| REPL `Enter` | 提交求值 |
| REPL `↑/↓` | 输入历史（补全弹出时移动候选） |
| REPL `Tab` / `Ctrl+Space` | 打开补全；补全打开时 `Tab` 接受当前候选项 |
| REPL `Ctrl+L` | 清空输出 |
| 终端面板输入 | 键盘输入直通 PTY；`Shift`/`Ctrl`/`Alt` 组合键、方向键、功能键按终端序列编码 |
| 终端 `Ctrl+Shift+C` | 复制终端选中文本到系统剪贴板（无选区时复制屏幕文本）；鼠标左键拖动选择，`Shift`+拖动可覆盖开启的鼠标上报 |
| 终端 `Ctrl+Shift+W` / `Ctrl+Shift+Q` | 关闭终端面板 / 退出应用（避免抢占终端的 `Ctrl+W`/`Ctrl+Q`） |
| 终端滚轮 / `Shift+PageUp` / `Shift+PageDown` | 滚动终端回滚历史（最多保留 2000 行）；`Ctrl+Shift+Home` / `Ctrl+Shift+End` 跳到顶部/底部。普通屏幕下滚轮直接滚动历史；`Shift`+滚轮在鼠标上报模式下也滚动历史。滚动条可点击/拖动定位历史 |

### 默认命令栏

为了适配窄列，命令名保持简短。默认内容为：

- 全局：`col run hash cmp`
- 列：`dir edit repl tasks find term colleft colright close`
- 目录面板：`up cp mv rm ren bren mkdir touch ls paste view close`
- 编辑器面板：`save close`
- REPL 面板：`stop clear close`
- 任务面板：`clear close`
- 搜索面板：`find close`
- 输出面板：`close`
- 终端面板：`clear close`

全部内置命令均可自行编辑进任意命令栏（不区分大小写以外的形式限制，只支持函数名）：

| 命令 | 作用 |
| --- | --- |
| `ls` | 刷新当前目录面板 |
| `up` | 返回上级目录 |
| `open` | 打开光标处目录或文件 |
| `cp` / `mv` | 把选中项复制/移动到提示输入的任意目标路径；默认填入另一个目录面板的路径 |
| `rm` | 删除选中项（先确认，再提交后台任务） |
| `ren` | 重命名选中项 |
| `mkdir` | 新建目录 |
| `touch` | 新建文件并打开编辑器 |
| `save` | 保存编辑器面板；untitled 缓冲区会提示保存路径 |
| `hidden` | 切换显示/隐藏以 `.` 开头的文件（默认显示） |
| `sort` | 在名称 / 大小 / 时间排序间循环 |
| `view` | 在无详细信息的多列目录视图和详细列表视图之间切换 |
| `filter` | 按名称包含过滤目录面板 |
| `find` | 在搜索面板中询问模式；在其它上下文中打开新的搜索面板 |
| `clear` | 目录清过滤、REPL 清输出、任务清已完成项、搜索清结果 |
| `close` | 关闭面板；在列命令栏中关闭整列（有未保存修改时确认） |
| `col` | 新增一列 |
| `dir` / `repl` / `tasks` | 在当前列新增对应面板 |
| `edit` | 在当前列直接打开新的空白 untitled 编辑器缓冲区（不询问路径） |
| `stop` | 中断正在求值的 Scheme（也可在 REPL 中按 `Ctrl+C`） |
| `bren` | 批量重命名：输入 `{n}` / `{name}` / `{ext}` / `{old}` 模板，先预览再确认 |
| `hash` | 为选中文件提交 FNV-1a 64 哈希后台任务 |
| `cmp` | 对选中的两个文件提交逐字节比较任务，报告相同或首个差异偏移 |
| `paste` | 把内部文件剪贴板粘贴到当前目录面板（剪切时移动） |
| `run` | 提示输入命令并用系统 shell 在后台运行，输出进入输出面板 |
| `colleft` / `colright` | 把当前列向左/右移动一位 |
| `term` | 在当前列打开终端协议面板（Windows ConPTY；启动 Scheme 变量 `term-command` 中的命令，标题取 `term-title`） |

`cp`/`mv` 默认填入另一个目录面板路径（若存在）；目标文件已存在时弹出覆盖确认，
可选择全部覆盖、跳过已存在文件（逐文件跳过，继续复制其余文件）或取消。
`rm` 先弹出确认对话框；`ren` / `mkdir` / `touch` 弹出输入提示并刷新目录。
批量重命名在两个阶段内安全完成（支持名字互换），并在应用前展示前几项预览。
`hash` / `cmp` / `run` 的结果显示在任务面板和状态栏；`run` 结束后自动打开输出面板，
输出中的 ANSI 转义序列会被清理；`run` 输入交互式 shell（如 `pwsh` / `powershell` /
`cmd` / `bash`）时自动改为在终端面板中打开，避免重定向 stdin/stdout 导致 shell
profile 的 ReadLine 初始化报错，也不会弹出额外控制台窗口。
搜索面板的结果行可点击打开文件或目录。

## 共享 Scheme 内核

整个工作空间只有一个 Steel（R7RS Scheme）Engine，运行在独立的工作线程中。
UI 线程从不执行 Scheme 代码；Scheme 调用宿主 API 时通过请求/回复通道把明确的上下文
发给 UI 线程，UI 在处理事件时回复，后台线程通过 Canvat 的 `RepaintHandle` 唤醒重绘。
长计算（如死循环）可通过 `ThreadStateController::interrupt` 中断。

### 内置 Scheme API

零参数、按当前调用上下文执行的内置过程（与用户定义的命令使用同一套公开 API）：

```
ls up open cp mv rm ren bren mkdir touch save close
col dir edit repl tasks find hidden sort view filter clear stop
hash cmp paste run term colleft colright
```

带参数的内置过程：

```scheme
(term-run "lazygit" "Lazygit") ; 打开任意命令行工具并设置终端面板标题（标题可留空）
(term-run-in "cargo" "Cargo" "C:/path/to/repo") ; 同上，并指定工作目录
(context)                      ; 当前执行上下文描述字符串
(notify "message")             ; 设置状态栏消息
(open-path "relative/or/abs")  ; 在上下文中打开目录或文本文件
(fs-copy "src" "dst")          ; 提交后台复制任务，返回任务编号；目标存在时报错
(fs-copy-overwrite "src" "dst")
(fs-move "src" "dst")
(fs-move-overwrite "src" "dst")
(fs-delete "path")             ; 提交后台递归删除任务（程序化调用不弹确认框）
(fs-hash "path")               ; 提交哈希任务，返回任务编号
(fs-compare "a" "b")           ; 提交比较任务，返回任务编号
(run-command "cmd /c dir")     ; 在调用上下文的工作目录后台运行外部程序，返回任务编号
(task-cancel 3)                ; 取消任务（活动或排队中），返回是否找到
(task-status 3)                ; 返回状态字符串
(selected-paths)               ; 返回当前目录面板选中路径列表
(selected-path)                ; 返回第一条选中路径
(displayln "hello") (display "x") (write-line "x") (newline) (print "x") (println "x")
```

`display` / `displayln` 等输出被重定向到 REPL 面板；未打开 REPL 时显示在状态栏。

示例：在 REPL 中定义命令，然后在任意命令栏编辑模式输入 `greet`，切到使用模式点击：

```scheme
(define (greet)
  (displayln "hello from Scheme")
  (notify "greet finished"))
```

`~/.engawa/init.scm` 如果存在，会在启动时于共享运行环境中求值一次。例如可在其中
`(define term-command "pwsh -NoLogo")`、`(define term-title "PowerShell")` 设置默认终端
及其标题；在 REPL 中重新 `define` / `set!` 这些变量后，之后调用 `term` 会立即使用新值。
也可在 REPL 或命令中调用 `(term-run "命令" "窗口标题")` 启动任意命令行工具，
或用 `(term-run-in "命令" "窗口标题" "工作目录")` 指定工作目录。

## 无头控制与演示视频

```rust
use engawa::headless::HeadlessSession;

let mut session = HeadlessSession::new(140, 38, start_dir);
session.key_simple(canvat::Key::F(5), false, false, false);
session.click(canvat::MouseButton::Left, 12, 5);
let frame = session.render_frame()?; // RGBA 帧 + 输入 HUD/指针叠加
let state = session.snapshot_json(); // 结构化应用状态，供 AI/断言使用
```

命令行生成演示视频（需要 PATH 中有 `ffmpeg`）：

```powershell
cargo run --release --bin demo_video -- --out demo/engawa-demo.mp4 --fps 24
# 仅渲染一帧 PPM 做无头渲染冒烟检查
cargo run --release --bin demo_video -- --smoke --out demo/smoke.ppm
```

生成的演示视频见 [`demo/engawa-demo.mp4`](demo/engawa-demo.mp4)：包括目录悬停/选择、Space
快速预览、F2 内联重命名、拖拽文件到空列打开编辑器，以及鼠标指针/拖拽线和按键 HUD。

## 架构说明

| 模块 | 职责 |
| --- | --- |
| `src/layout.rs` | 纯几何：列/面板矩形、标题前缀、命令栏、右上角拖动方块、分隔线命中区、比例分配 |
| `src/workspace.rs` | 工作空间模型：列、面板、聚焦、显式上下文、增删/移动/缩放、布局快照恢复 |
| `src/buffer.rs` | 统一逻辑字符缓冲区：封装 Canvat `TextInputState` 编辑核心，叠加语义样式区间、可执行热点、行选择、向量装饰与自绘渲染 |
| `src/commands.rs` | 命令栏词法切分（仅函数名）、已定义/未定义标记、执行上下文表示 |
| `src/panels.rs` | 目录、编辑器、REPL、任务、搜索、输出面板状态及对应逻辑缓冲区内容生成；批量重命名计划/回滚 |
| `src/fs_ops.rs` | 同步文件原语：冲突检查、分块复制进度、取消/暂停、递归复制/删除、哈希、比较、递归搜索、目录列举 |
| `src/tasks.rs` | 后台任务队列：最大并发 2 的排队调度、复制/移动/删除/哈希/比较/搜索/外部进程任务、进度、取消、暂停/恢复 |
| `src/ipc.rs` | 传输无关的 IPC/插件请求、响应与事件类型 |
| `src/terminal.rs` | Windows ConPTY PTY 后端、VT/ANSI 终端模拟器、键盘/粘贴/鼠标输入编码与终端面板 |
| `src/scheme.rs` | Steel Scheme 工作线程、宿主请求桥、内置过程注册、中断与已定义过程枚举 |
| `src/app.rs` | Canvat `App`：事件路由、命令栏编辑/使用状态、提示与确认模态框、拖动预览、文件剪贴板与拖放、IME、布局持久化、IPC 处理、绘制与模态框；`AppContext` 抽象同时支持真实窗口和无头模式 |
| `src/headless.rs` | 无头控制接口：`HeadlessContext` / `HeadlessSession`、事件注入、RGBA 帧渲染、输入 HUD 叠加（指针/拖拽线/按键提示）与 JSON 状态快照 |
| `src/bin/demo_video.rs` | 无头演示脚本：驱动真实 EngawaApp 通过 `ffmpeg` 输出 MP4 演示视频 |
| `build.rs` | 构建时调用 `rc.exe` 将 `Engawa.ico` 编译并链接为 exe 图标资源 |

### 关键技术选择

- **Canvat 复用**：`View` 网格、边界规则（列分隔线）、`ScrollState` 矢量滚动条、
  `TextInputState` 编辑/选区/IME 基础、`VectorCanvas` 进度条、`Theme::orange()`、
  无边框窗口集成控件与窗口拖动区。
- **逻辑 Buffer**：目录、文本文件、REPL 输出/输入、命令栏、任务列表、搜索输出与
  输出面板全部是 `LogicalBuffer`，不按面板类型另起 GUI 控件系统；IME 预编辑文本也在
  这一层统一内联渲染。
- **Scheme 选型**：选择 Steel 0.8.3（`steel-core`，crate 内库名 `steel`），因为它是纯
  Rust 实现的较完整 R7RS Scheme，支持闭包/宏/GC、宿主 Rust 函数注册、可选同步线程、
  以及 `ThreadStateController` 求值中断。`stak` 更小但动态 REPL 编译支持不足且没有
  现成中断控制；Guile/Chibi 绑定需要外部 C 库与系统安装，不适合单文件 Windows 原型。
- **异步隔离**：Scheme 求值与文件任务都在后台线程；UI 只通过通道轮询结果并绘制，
  大文件复制期间可继续浏览、编辑、调整布局。

## 测试与检查

```powershell
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build --release
```

测试使用无头离屏方式运行：布局/命令/缓冲区/任务/文件/搜索测试直接调用纯模型，
UI 绘制测试使用 `canvat::Buffer` 离屏渲染，不需要打开真实窗口；Scheme 运行环境测试
在独立工作线程中启动并在结束前回收。

## 已知限制与未解决问题

- 命令栏第一阶段只支持空格分隔的函数名，不支持表达式/参数语法。
- 文件复制/移动的多选冲突提供“全部覆盖 / 跳过已存在文件 / 取消”，尚未提供逐文件重命名或单独选择冲突项。
- 搜索面板按名称包含递归查找，结果点击打开；搜索已并入任务队列，可取消/暂停，但只匹配名称不搜索文件内容。
- 任务队列默认最多并发 2 个活动任务，其余排队；暂停外部进程会暂停轮询但仍依赖其自身输出结束。
- 编辑器撤销为轻量快照实现；未提供语法高亮、搜索替换 UI 或编码转换。
- REPL 补全目前基于共享环境中的全局绑定、内置过程和宏，未解析尚未求值的局部
  `let` / `lambda` 词法变量；REPL 输入仍为单行。
- 新建的 untitled 缓冲区随布局保存文本内容，但多个 untitled 面板标题相同；保存时
  不会覆盖已存在的路径。
- IPC/插件边界目前是进程内请求/响应类型与事件队列，未附带命名管道/本地套接字传输或动态加载宿主。
- 搜索面板结果与任务列表状态不随工作空间布局持久化；输出面板文本会随布局保存，过大的外部命令输出可能让状态文件变长。
- 目录在后台线程一次性读取完整列表，超大目录首次加载完成前显示 `(loading...)`，期间无法浏览该项部分内容。
- 目录面板内部拖放支持左键移动、右键复制、双键创建链接；Explorer 拖入当前只做复制，移动请使用文件剪贴板剪切+粘贴或 `mv`/`paste`。
- 终端协议后端目前仅实现 Windows ConPTY；Unix 伪终端尚未接入。VT 模拟器覆盖常见
  CLI/TUI 所需子集，尚未支持终端文本选区、OSC 52 剪贴板、六宫格/Kitty 图形协议。
- 终端面板采用网格原生渲染而非 `LogicalBuffer`；其进程在关闭面板时终止，布局恢复会
  重新启动记录的终端命令。
- 依赖 Canvat 固定到 git rev `d34c23c4f408c2ea4f7c68332f9c9635efacd852`；更新时需显式更改 rev。
- 体积主要来自 `steel-core` Scheme 编译器/VM/数值库与内嵌 prelude；`canvat` 仅约
  200 KiB 代码。当前接受默认 release 配置形成的大约 8 MB 体积，不额外定制体积优化。
