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
- 依赖本地同级的 Canvat 源码（`../canvat`）以及纯 Rust 的 R7RS Scheme 实现
  `steel-core` 0.8.3。

## 界面与交互

- **列式工作空间**：横向排列的若干列；每列有自己的命令栏和纵向堆叠的面板。
  默认启动两栏：左栏打开当前目录的面板，右栏为空，等待用户打开内容。
- **三个层级的命令栏**：
  - 全局命令栏位于第 0 行左侧；
  - 列命令栏位于每列顶部；
  - 面板命令栏位于每个面板标题行，标题前缀与右上角拖动方块不参与编辑。
- **命令栏双状态**：顶部右侧的 `USE` / `EDIT` 按钮或 `Ctrl+E` 切换。
  - 编辑模式：普通单行文本编辑，可输入、删除、选择、复制、粘贴 Scheme 函数名；
  - 使用模式：函数名可点击调用；未定义/非法名称保留原文并用错误色下划线标记，
    点击不会执行。
  - 在编辑模式按 `Enter` 也会结束编辑并切回使用模式。
  - 调用时始终传入明确的执行上下文（全局 / 列 / 面板 / REPL）；Scheme 中可用
    `(context)` 查询，字符串形如 `panel:<column>:<panel>:<kind>:<path>`。
- **面板拖动方块**：每个面板右上角的 `█`。左键拖动：
  - 同列内越过其他面板中点时重新排序；
  - 拖到其他列时按落点插入到该列；
  - 下方面板方块在同一位置纵向拖动时调整它与上一个面板的高度；
  - 拖动中 `Esc` 取消并恢复布局。
- **列分隔线**：使用 Canvat 边界规则像素级绘制，不占用字符格；在分隔线附近按下拖动
  可调整列宽。
- **滚动条**：位于各面板内容右侧，使用 Canvat 矢量滚动条。
- **底部状态栏**：显示状态消息、活动后台任务数及快捷键提示。

### 快捷键

| 按键 | 作用 |
| --- | --- |
| `Ctrl+E` | 切换命令栏编辑/使用模式 |
| `Enter`（命令栏编辑模式） | 切回使用模式 |
| `Ctrl+S` | 保存当前聚焦的编辑器面板 |
| `Ctrl+W` | 关闭当前聚焦面板（有未保存修改时确认） |
| `Ctrl+Q` | 退出（有未保存修改时确认） |
| `Ctrl+C` / `Ctrl+X` | 复制/剪切编辑器、命令栏或 REPL 输入选区；REPL 无选区且正在求值时发送中断 |
| `Ctrl+V` | 粘贴（由 Canvat 窗口后端投递 `Event::Paste`） |
| `Ctrl+Z` / `Ctrl+Y` | 编辑器撤销 / 重做 |
| 目录面板 `↑/↓/PageUp/PageDown/Home/End` | 移动光标 |
| 目录面板 `Shift+方向键` | 范围选择 |
| 目录面板 `Space` / `Ctrl+单击` | 切换多选 |
| 目录面板 `Ctrl+A` | 选择全部 |
| 目录面板 `Enter` / 双击 | 进入目录或打开文本文件 |
| 目录面板 `Backspace` | 返回上级目录 |
| REPL `Enter` | 提交求值 |
| REPL `↑/↓` | 输入历史 |
| REPL `Ctrl+L` | 清空输出 |

### 默认命令栏

为了适配窄列，命令名保持简短。默认内容为：

- 全局：`col dir edit repl tasks find`
- 列：`dir edit repl tasks close`
- 目录面板：`cp mv rm ren mkdir touch ls`
- 编辑器面板：`save close`
- REPL 面板：`stop clear close`
- 任务面板：`clear close`
- 搜索面板：`find close`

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
| `save` | 保存编辑器面板 |
| `hidden` | 显示/隐藏点文件 |
| `sort` | 在名称 / 大小 / 时间排序间循环 |
| `filter` | 按名称包含过滤目录面板 |
| `find` | 在搜索面板中询问模式；在其它上下文中打开新的搜索面板 |
| `clear` | 目录清过滤、REPL 清输出、任务清已完成项、搜索清结果 |
| `close` | 关闭面板；在列命令栏中关闭整列（有未保存修改时确认） |
| `col` | 新增一列 |
| `dir` / `edit` / `repl` / `tasks` | 在当前列新增对应面板 |
| `stop` | 中断正在求值的 Scheme（也可在 REPL 中按 `Ctrl+C`） |

`cp`/`mv` 默认填入另一个目录面板路径（若存在）；目标文件已存在时弹出覆盖确认。
`rm` 先弹出确认对话框；`ren` / `mkdir` / `touch` 弹出输入提示并刷新目录。

## 共享 Scheme 内核

整个工作空间只有一个 Steel（R7RS Scheme）Engine，运行在独立的工作线程中。
UI 线程从不执行 Scheme 代码；Scheme 调用宿主 API 时通过请求/回复通道把明确的上下文
发给 UI 线程，UI 在处理事件时回复，后台线程通过 Canvat 的 `RepaintHandle` 唤醒重绘。
长计算（如死循环）可通过 `ThreadStateController::interrupt` 中断。

### 内置 Scheme API

零参数、按当前调用上下文执行的内置过程（与用户定义的命令使用同一套公开 API）：

```
ls up open cp mv rm ren mkdir touch save close
col dir edit repl tasks find hidden sort filter clear stop
```

带参数的内置过程：

```scheme
(context)                      ; 当前执行上下文描述字符串
(notify "message")             ; 设置状态栏消息
(open-path "relative/or/abs")  ; 在上下文中打开目录或文本文件
(fs-copy "src" "dst")          ; 提交后台复制任务，返回任务编号；目标存在时报错
(fs-copy-overwrite "src" "dst")
(fs-move "src" "dst")
(fs-move-overwrite "src" "dst")
(fs-delete "path")             ; 提交后台递归删除任务（程序化调用不弹确认框）
(task-cancel 3)                ; 取消任务，返回是否找到活动任务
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

`~/.engawa/init.scm` 如果存在，会在启动时于共享运行环境中求值一次。

## 架构说明

| 模块 | 职责 |
| --- | --- |
| `src/layout.rs` | 纯几何：列/面板矩形、标题前缀、命令栏、右上角拖动方块、分隔线命中区、比例分配 |
| `src/workspace.rs` | 工作空间模型：列、面板、聚焦、显式上下文、增删/移动/缩放、布局快照恢复 |
| `src/buffer.rs` | 统一逻辑字符缓冲区：封装 Canvat `TextInputState` 编辑核心，叠加语义样式区间、可执行热点、行选择、向量装饰与自绘渲染 |
| `src/commands.rs` | 命令栏词法切分（仅函数名）、已定义/未定义标记、执行上下文表示 |
| `src/panels.rs` | 目录、编辑器、REPL、任务、搜索面板状态及对应逻辑缓冲区内容生成 |
| `src/fs_ops.rs` | 同步文件原语：冲突检查、分块复制进度、取消/暂停、递归复制/删除、目录列举 |
| `src/tasks.rs` | 后台任务队列：任务句柄、进度、取消、暂停/恢复、独立于任务面板的共享状态 |
| `src/scheme.rs` | Steel Scheme 工作线程、宿主请求桥、内置过程注册、中断与已定义过程枚举 |
| `src/app.rs` | Canvat `App`：事件路由、命令栏编辑/使用状态、提示与确认模态框、拖动预览、绘制与模态框 |

### 关键技术选择

- **Canvat 复用**：`View` 网格、边界规则（列分隔线）、`ScrollState` 矢量滚动条、
  `TextInputState` 编辑/选区/IME 基础、`VectorCanvas` 进度条、`Theme::orange()`、
  无边框窗口集成控件与窗口拖动区。
- **逻辑 Buffer**：目录、文本文件、REPL 输出/输入、命令栏、任务列表、搜索输出全部是
  `LogicalBuffer`，不按面板类型另起 GUI 控件系统。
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
- 文件复制/移动的多选冲突采用“全部覆盖或取消”，没有逐文件跳过/重名单选。
- 批量重命名、文件比较、哈希任务尚未实现（任务类型枚举与基础设施已预留）。
- 搜索面板按名称包含递归查找，结果尚不能直接双击打开；后台搜索由临时线程执行，
  尚未并入统一任务队列的进度/取消句柄。
- 任务面板的删除/搜索进度只在阶段点刷新，复制任务为分块实时刷新；任务并发数无上限。
- 编辑器撤销为轻量快照实现；未提供语法高亮、搜索替换 UI 或编码转换。
- 尚未实现外部进程调用 API、IPC/插件接口与持久化工作空间布局；只实现了本地的显式
  上下文与 Scheme 宿主请求边界，供后续 IPC 复用。
- 目录面板一次同步读取整个目录；超大目录首次列目录可能短暂停顿。
- 编辑器与 REPL 的 `LogicalBuffer` 自绘光标暂未接入 Canvat 的 IME 组合文本绘制
  （`Event::Composition` 目前忽略）。
- 依赖本地同级 Canvat 路径；发布前可改为固定 git rev 或 crates.io 版本。
- 体积主要来自 `steel-core` Scheme 编译器/VM/数值库与内嵌 prelude；`canvat` 仅约
  200 KiB 代码。`[profile.release]` 已启用 `opt-level = "z"`、thin LTO、单 codegen
  unit、panic=abort 与 strip，可把 exe 从约 8.3 MB 压到约 3.4 MB。
