# Engawa 使用指南

Engawa 是键盘优先、命令驱动的文件管理器：浏览文件、选择文件、执行命令都通过同一套面板和命令栏完成。

```powershell
cargo run --release
```

## 1. 界面与基本浏览

![主界面：目录面板与预览面板](images/01-overview.png)

- **三级命令栏**：顶部全局命令栏、每列顶部的列命令栏、每个面板标题行的面板命令栏。
- **USE / EDIT**：`Ctrl+E` 切换。USE 模式下直接点击命令；EDIT 模式下修改命令名，`Enter` 应用，`Ctrl+Space` 打开补全。
- **浏览目录**：方向键或鼠标移动；`Enter`/双击打开目录或文件；`Backspace` 返回上级；`Alt+Left` / `Alt+Right` 前进后退；`Ctrl+L` 输入路径跳转。
- **常用浏览命令**：`view` 切换紧凑/详细列表，`filter` 过滤，`hidden` 显示隐藏文件，`sort` 切换排序，`dirfirst` 目录优先，`F5` 刷新。
- **选择文件**：`Ctrl+Click` 多选，`Shift+Arrow` 范围选择，`Ctrl+Space` 切换当前项选中；`Space` 快速预览，`F2` 内联重命名。
- **布局**：`col` 新建列；列命令栏用 `dir` / `edit` / `repl` / `tasks` / `term` 创建面板；拖动面板右上角方块移动/交换，拖动分隔线调整大小。
- **面板状态**：每个面板支持 `Normal` / `Collapsed` / `Maximized`。`collapse` 或中键点击右上角 3×1 把手条（中间为 `■`）切换 **Collapsed**，只保留一行标题和命令栏（适合 Terminal、Tasks、REPL 等不常看的面板）；再次切换恢复原状态。`maximize`、`Ctrl+M` 或左键双击把手条切换 **Maximized**：面板在堆叠列中占满当前列，独立一列时占满整个工作区；只保留一个最大化面板。面板状态随布局持久化。

## 2. 命令选择器与 Scheme

![快速命令选择器](images/02-command-palette.png)

- `Ctrl+Shift+P` 或 `more` 打开快速命令选择器。输入关键字模糊过滤，`Up`/`Down` 选择，`Enter` 执行，`Esc` 取消；灰色命令是当前不可用的命令。
- `Ctrl+P` 或 `locate` 打开快速文件定位器；`F1` 打开当前上下文的 `help` 命令面板。
- `Ctrl+Shift+F`（Directory 中）搜索文件内容，`Ctrl+F` 搜索文件名；详见下一节。

![Scheme REPL 面板](images/03-scheme-repl.png)

- 点击列命令栏的 `repl` 打开共享 Scheme REPL；输入表达式按 `Enter` 执行，`Up`/`Down` 浏览历史，`Tab`/`Ctrl+Space` 补全。
- 在 REPL 里定义命令后，可直接把命令名加入任意命令栏：

```scheme
(define (hello) (displayln "Hello from Scheme"))
```

- 进入 EDIT 模式，在面板命令栏末尾添加 `hello`，回到 USE 模式点击即可执行。
- 常用内置接口：`(bind-key "Directory" "F6" "hash")` 绑定快捷键，`(file-set '("a.txt" "b.txt"))` 创建 File Set，`(context)` 查看当前上下文。

## 3. 搜索与 File Set

![搜索匹配结果与 File Set](images/04-search-fileset.png)

- **搜索**：`Ctrl+F` / `find` 搜索文件名，`Ctrl+Shift+F` / `grep` 搜索文件内容；输入模式后 `Enter` 开始。
- **切换视图**：`view` 在 Files 和 Matches 间切换；Matches 视图显示 `路径:行:列` 和匹配片段，`Enter`/点击直接跳到编辑器对应位置。
- **缩小结果**：`filter` 按文本过滤，`case` 切换大小写，`regex` 切换正则；`Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End` 移动结果光标。
- **收集为 File Set**：在 Directory、Search 或 File Set 中选中项目（无选择时使用光标项），执行 `collect` 或 `fset`；`all` 后 `collect` 可收集全部可见项。
- **File Set 操作**：`add` 添加路径或 `.fset` 文件，`remove` 只从集合移除，`union` / `intersect` / `exclude` 做集合运算，`export` 导出 `.fset` 文件。
- **对集合执行文件操作**：选中项目后可用 `cp` / `mv` / `rm` / `ren` / `hash` 等统一操作；未选中时只作用于光标项，不会隐式操作整个集合。

## 4. 预览与属性

![预览面板与属性面板](images/05-preview-properties.png)

- **预览**：`F3` 或 `preview` 打开持久 Preview 面板；目录光标移动时自动跟随（Follow）。`pin` 固定当前文件，`follow` 恢复跟随。
- 预览支持文本、十六进制、目录概览、JSON、CSV/TSV、图片元数据和 ZIP 目录等；`Space` 仍可快速预览当前文件。
- **属性**：选中文件或目录后执行 `props` 打开 Properties 面板。单文件显示完整路径、类型、大小、创建/修改时间、权限、编码、哈希和 Git 仓库根；多选显示分类计数、总大小和摘要。
- 目录不会递归计算大小；文件哈希只对不超过 8 MiB 的文件计算；在 Properties 面板再次执行 `props` 可原地刷新。

## 5. 文件与目录比较

![比较两个文本文件](images/06-compare.png)

- 在 Directory、File Set 或 Search 中选中恰好两个项目，执行 `cmp` 打开 Compare 面板。
- `mode` 循环切换 content / size / time 模式；`diff` 只显示差异；`next` / `prev` 在差异间循环跳转；方向键、Page、Home/End 或点击移动光标。
- **选择性同步**：光标移到差异项后，`left` 从右侧复制到左侧，`right` 从左侧复制到右侧，`sync` 只复制缺失的一侧。覆盖已有文件会走冲突确认；类型不同或目标是目录时会拒绝。
- `export` 把全部差异路径导出为新的 File Set 面板。

![比较两个目录](images/07-compare-tree.png)

- Compare 也支持目录结构比较：显示 `Equal`、`Modified`、`Left only`、`Right only`、`Type differs`；单文件同尺寸文本会显示行级差异预览，二进制或同尺寸差异文件显示首个不同字节偏移。

## 6. 文件操作与 Operation Plan

![Operation Plan 面板](images/08-operation-plan.png)

- 常用文件操作：`cp` 复制、`mv` 移动、`rm` 删除（Windows 下移入回收站）、`ren` 重命名、`bren` 批量重命名、`mkdir` / `touch` 新建目录/文件、`hash` 计算哈希、`run` 运行外部命令。
- 单项操作使用简洁的确认或冲突提示；多项操作打开 **Operation Plan** 面板，逐项检查源路径、目标路径、冲突和字节数。
- Operation Plan 命令：`apply` 执行，`skip` 跳过，`overwrite` 覆盖冲突，`rename` 修改目标路径，`cancel` 放弃；`Space` 切换当前项选中，`Ctrl`/`Shift` 点击可多选/范围选择。
- `undo` 可撤销重命名，以及目标未变化的非覆盖复制/移动；`log` 打开操作日志；`tasks` 打开后台任务面板，可暂停或取消任务。

## 常用快捷键

| 快捷键 | 作用 |
| --- | --- |
| `Ctrl+E` | 切换命令栏 USE / EDIT 模式 |
| `Ctrl+M` | 最大化/恢复当前面板 |
| 双击 / 中键点击面板右上角方块 | 最大化/恢复 / 折叠展开为仅标题栏 |
| `Ctrl+Space` | 命令栏或输入框补全；Directory 中切换多选 |
| `Ctrl+Shift+P` / `Ctrl+P` | 快速命令选择器 / 快速文件定位器 |
| `F1` / `F3` | 帮助 / 预览 |
| `Ctrl+F` / `Ctrl+Shift+F` | Directory 中搜索文件名 / 搜索文件内容 |
| `Ctrl+G` | 收集当前项为 File Set |
| `F2` / `F5` | 内联重命名 / 刷新目录 |
| `Ctrl+L` | 输入路径跳转 |
| `Ctrl+S` / `Ctrl+W` / `Ctrl+Q` | 保存编辑器 / 关闭面板 / 退出 |
| `Alt+Left` / `Alt+Right` | Directory 后退 / 前进 |
| `Tab` / `Shift+Tab` | 切换面板焦点 |
| 滚动条悬停 / 拖动 | 高亮滚动条；点击轨道跳转，拖动滑块滚动，`Esc` 取消拖动 |

---

本文截图全部由无头模式生成：运行 `cargo run --release --bin guide_screens -- --out-dir docs/images` 可重新生成 `docs/images/` 下的图片。
