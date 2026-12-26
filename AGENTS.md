# anything 项目指引

Windows 本地文件名极速搜索工具（类 Everything）：Rust + 原生 Win32，无需管理员权限，单个目录免安装运行，适合内网/离线机器。不用 NTFS MFT，靠多线程目录遍历建索引、`ReadDirectoryChangesExW` 做实时增量更新。

本文件面向在本仓库工作的 AI / 自动化助手。面向用户的搜索语法、快捷键、CLI 参数、管道协议和打包说明见 `README.md`；**改了用户可见行为（语法、快捷键、CLI 选项、管道字段、配置项）时必须同步更新 `README.md`**。

## 最高优先级

1. **搜索快、内存省**：热路径零多余分配，能用连续字节缓冲区 / 列式数据解决就不套 HashMap 大对象。
2. **界面线程绝不阻塞**：磁盘遍历、索引保存/序列化、图片解码、图标提取、重扫或重建监视都不能在 UI 线程同步等待。近期多个修复（0.3.2～0.3.5）都围绕“不卡 UI”和“大结果排序正确”，改动时不得回退这些性质。
3. **无需管理员、不污染用户数据**：不写 HKLM，不改系统全局设置；测试和调试不得覆盖用户真实的 `settings.ini` 或 `index.bin`。
4. **不擅自改版本号或发版**：用户没有明确说要发布新版本，绝不修改 `Cargo.toml` 的 `version`（含 `Cargo.lock` 对应版本）、不打包发布 zip、不以发布新版本名义提交或打 tag。版本号改动和正式发布必须先征得用户明确同意。

## 临时文件统一放在 `.local/`

- **AI 产生的所有临时文件一律放进仓库根目录的 `.local/` 目录**：临时脚本、从别处复制来参考的文件、调试日志、测试输出、临时测试数据目录、截图、压测样本、一次性实验代码等。
- 不要把这些临时文件放在仓库根目录、`src/` 或 `res/` 下，也不要留在工作区里成为未跟踪垃圾。
- `.local/` 已加入 `.gitignore`，绝不提交；需要隔离数据目录时优先用 `.local/test-data/<用途>/`。
- Cargo 自身的构建目录仍是 `target/`（不要为放临时文件去改 `.cargo/config.toml` 的 target 路径）；发布产物在 `dist/`。现有显式 UI 测试自建的数据在 `target/ui-validation/`（属于测试代码既有行为）。

## 构建、测试与打包

环境：Windows、Rust stable（MSVC 工具链）、VS Build Tools（含 Windows SDK）。

`.cargo/config.toml` 已固定：
- 默认目标 `x86_64-pc-windows-msvc`；产物在 `target\x86_64-pc-windows-msvc\release\`。
- 静态链接 C 运行库（`+crt-static`），可拷到无 VC++ 运行库的机器运行；`target-cpu=x86-64-v2`。

`build.rs` 在 MSVC 目标下用 `rc.exe`、在显式指定的 GNU 目标（`--target x86_64-pc-windows-gnu`）下用 `windres` 把图标、manifest、版本信息编进 `anything.exe` 和 `ae.exe`。**找不到对应工具会直接编译失败（这是故意的）**；分别用环境变量 `RC_EXE=<rc.exe 完整路径>`、`WINDRES=<windres.exe 完整路径>`（或 `windres` 放 PATH）指定。默认目标仍是 MSVC，不要改 `.cargo/config.toml` 的默认 target（会影响其他装了 MSVC 的机器）；无 Build Tools 的本机用 `--target x86_64-pc-windows-gnu` 编译，`build-dist.ps1` 的可选参数 `-Target` 默认 `x86_64-pc-windows-msvc`，不传参行为不变。

```bash
# 编译前先看有没有实例正在运行，exe 被锁会报 os error 5
tasklist | grep -i anything

cargo build --release
cargo test
```

### 显式启用的主进程 UI 测试（`#[ignore]`）

`src/ui_tests.rs` 里有两个默认忽略的真进程测试（冷启动/已有实例转交、百万级索引搜索清空压测）。运行条件：

1. 先 `cargo build --release`；
2. **确保没有其他 `anything.exe` 实例在运行**（测试会断言窗口类不存在；单实例管道也按用户名区分）；
3. 设置 `ANYTHING_UI_TEST_EXE` 指向刚构建的 exe 再跑 `--ignored`：

```powershell
$env:ANYTHING_UI_TEST_EXE = "D:\work\anything\target\x86_64-pc-windows-msvc\release\anything.exe"
cargo test --bin anything -- --ignored
```

压测条目数可用 `ANYTHING_UI_STRESS_ITEMS` 调整（默认 1,000,000）。测试数据由测试代码放在隔离目录，不碰真实配置。

### 性能/压测工具与打包

- `anything-bench` 用法：`scan [根目录...] | live | stress [条目数] | pic <图片...> [宽 高] [输出.bmp]`。自定义输出文件写到 `.local/` 下。
- 便携打包：`powershell -ExecutionPolicy Bypass -File build-dist.ps1`，产出 `dist\anything-<版本>-portable.zip`。
- 发布包只含 `anything.exe`、`ae.exe`、`README.md`、空文件 `portable.flag`。**绝不能打入用户数据**：`settings.ini`、`settings.ini.bak`、`index.bin`、`ui.ini`（脚本内有强制检查）。

## 数据目录与单实例（测试隔离必看）

`src/config.rs` 的 `data_dir()` 优先级：

1. 环境变量 `ANYTHING_DATA_DIR`（最高优先级）；
2. exe 同目录存在 `portable.flag` 或旧版 `settings.ini` → 便携模式，数据放 exe 目录；
3. 默认 `%LOCALAPPDATA%\anything\`。

**手动启动测试实例时，必须给子进程设置 `ANYTHING_DATA_DIR` 指向 `.local/test-data/...` 下的独立目录**，避免加载、重扫、保存覆盖用户正在用的索引和设置。

命名管道名为 `\\.\pipe\anything-<用户名>`（按 Windows 用户名区分，不是按数据目录区分）。已有实例运行时再次启动 `anything.exe` 会把 `--path` 等参数转交给已有窗口；测试冷启动前先确认旧实例已退出。

## 模块地图

| 文件 | 职责与要点 |
|------|-----------|
| `src/main.rs` | 原生 Win32 GUI、托盘、全局热键、虚拟列表、排序、右键菜单、拖拽/剪贴板、预览面板调度。全局 `App` 状态；改窗口行为先看这里的 `start_search` / `on_result` / `on_ui_timer` / `restore_selection`。 |
| `src/ui_tests.rs` | 原生控件回归测试 + `#[ignore]` 主进程集成/压测；同时覆盖设置窗口、右键菜单 `--path`、热键解析等。 |
| `src/settings.rs` | 原生设置窗口（浏览加目录、热键、自启、右键菜单、重扫与线程数），保存后回调应用配置。 |
| `src/config.rs` | `Config` 与 `Rescan`、索引/排除规则、数据目录与便携判定、注册表 HKCU 自启/右键菜单集成。 |
| `src/engine.rs` | 核心调度：加载 `index.bin` → 开监视 → 按配置重扫；事件批处理与后台 I/O 预取（`plan_io`/`run_io`/`preload`/`apply`）；拼音与排序名次异步构建（`spawn_rank`）；重扫期间事件用 `replay` 缓冲补回；`Notice::Replaced`（ID 全失效）与 `Notice::Changed`（ID 仍有效）区分通知界面。 |
| `src/index.rs` | 列式内存 `Index`（SoA）与开放寻址查找表、预计算排名 `rank_name`/`rank_path` 和有序视图 `order_name`/`order_path`。 |
| `src/scan.rs` | 多线程目录枚举、reparse point/链接与排除目录判断、SSD/机械盘识别与线程数、子树重扫 `scan_subtree`/`insert_subtree`。 |
| `src/watch.rs` | 每根目录一个线程跑 `ReadDirectoryChangesExW`（不支持时退回 `ReadDirectoryChangesW`）；事件含属性/大小/mtime；溢出产生 `Ev::Overflow` 触发重扫。 |
| `src/query.rs` | 查询解析与并行执行（rayon + memchr + regex）：AND/OR/NOT、通配符、`path:`/`under:`、`regex:`、`ext:`、`size:`、`dm:`、拼音首字母，以及 `SortCol` 排序。 |
| `src/store.rs` | `index.bin` 二进制编解码；带边界/段偏移校验。改字段布局时要考虑旧文件加载失败后的回退（重新扫描）或版本兼容。 |
| `src/ipc.rs` | 命名管道服务端，供 `ae.exe` 和外部程序查询 `status` / `search` / `rescan`。 |
| `src/picture.rs` | 预览图后台解码与缓存：WIC、SVG（Direct2D）、DDS、TGA、PSD/PSB 内置解码，兜底 Shell 缩略图。 |
| `src/util.rs` | 宽字符转换、小写折叠 `fold`、拼音首字母 `pinyin_initials`、哈希、FILETIME 转换、`long_path`、管道名。 |
| `src/bin/ae.rs` | 命令行工具：参数解析、`quote_term`、输出格式（txt/csv/tsv/json）、UTF-8 / `-ansi`、管道优先 `-offline` 回退读文件。 |
| `src/bin/bench.rs` | 开发用扫描/实时更新/百万压力/图片解码基准工具。 |

官网静态站源码在 `site/`（React + Vite，`base: './'`），由 `.github/workflows/pages.yml` 在推送 `main` 且改动 `site/**` 时自动部署到 GitHub Pages；与根目录 Rust 程序的 `dist/` 打包目录互不相关。官网只展示真实界面实拍与功能说明，**不要把概念界面混进介绍页**；未来深色 UI 概念交互原型单独放在 `docs/ui-concept-preview.html`（零外部依赖单文件，双击可离线打开，页面内已注明非当前软件界面）。改官网文案时以真实代码/README 为准，不要把测试截图数据当真实承诺。项目许可证为根目录 `LICENSE`（MIT）。

## 关键不变量与易踩的坑

1. **SoA 索引对齐**：`names`（每项带尾部 0）与 `folded` 逐字节对齐，`off` 长度为 `len() + 1`；`parent`、`flags`、`size`、`mtime` 与条目下标一一对应。删除走 `F_DEL` 标记并累计 `deleted`，保存或重建时才清理压缩，不要在遍历时随手改下标。
2. **排名可能滞后于条目数、旧路径名次可能部分失效**：`rank_name`/`rank_path` 可能比 `len()` 短（实时新增条目尚未完成后台排名）。`push` 不再清空 `rank_path`；只有目录改名/移动（`repoint_children`）会改变老子孙路径，这些老条目标进 `path_dirty` 位图（`path_dirty_count` 计数，`set_ranks` 清零）。按名称/路径排序用 `sort_partial` 把未排名项与 `path_dirty` 项单独排序后与未失效名次归并，不能直接拿 `rank[id]` 当有效名次。兜底路径比较器 `compare_paths` 必须与 `compute_ranks` 的 `rank_path` 同序（所在目录完整路径字符串序 + 折叠名 + ID），改动时要跑对拍测试。`engine` 的 `spawn_rank` 是单飞合并（`ranking`/`rank_again`），不要绕过它并发调用全量 `compute_ranks` 排名。查询热路径中全表顺序扫描走 `test`，驱动词随机候选过滤走 `test_cand`（无 `dm:` 时不读 `mtime` 列），两者过滤语义必须保持一致。IPC 分页走 `engine.search_top_k` / `query::sort_top_k`：只保证 `ids[..min(k, len)]` 与完整 `sort` 前缀逐元素相同，`ids.len()` 仍是精确总数；比较器必须严格全序（ID tie-break），`desc` 对应完整 `sort` 后的整体 `reverse()`；小窗口阈值外或 Path 存在未排名/`path_dirty` 项时回退完整 `sort`；界面 `Engine::search` 必须保持全量排序供虚拟列表滚动，不得改成分页排序。
3. **结果恢复按条目 ID，不按行号**：实时更新会改变行位置。界面刷新用 `selection_snapshot` / `restore_selection` 按 ID 恢复选中，并区分 `generation` 是否变化；不要退化成全选或按旧行号恢复。
4. **锁与线程边界**：`index` 是 `RwLock`；`replay` 锁兼作“应用变更”的串行锁；`watch_gate` 只用于串行化“停旧监视、开新监视”，注释明确要求**不在界面线程上等待它**。持锁期间不要发会回调 UI 的通知或做磁盘 I/O。`apply` 内的 `BatchResolver`（目录解析缓存和复用缓冲）**只在单次 apply 批次内有效**：`dirs` 缓存必须在任何非 `Mod` 事件（`Add`/`Del`/`Ren`）处理后清空（`Mod` 只写 size/mtime 不改路径映射可复用）；`apply` 仍在批次末尾统一 `propagate_deletes`，不能拿“逐条调用 apply”当批次等价 oracle（要用同批次旧逻辑对照）。紧邻纯 `Mod` 跳过的前提是两条都 `info: Some` 且中间无任何事件。`run_io` 预读与 `scan_subtree_with_cancel` 只跑在专用受限线程池 `subtree_pool`（2～4 个低优先级线程）上，**不要把阻塞型目录枚举放到全局 rayon 池**（会占满搜索并行工作线程）；`scan_subtree`/`scan_subtree_with_cancel` 非取消时的 `SubEntry` 顺序与 `parent_local` 必须保持原 LIFO DFS 顺序（`insert_subtree` 要求父项先于子项出现）；取消时 `scan_subtree_with_cancel` 返回 `None`，`run_io` 必须整项丢弃不得合并半个子树，`shutting_down` 置位后 `apply_batch` 直接跳过。
5. **查询语义兼容**：
   - 含 `\` 的词在完整路径中匹配；`under:` 和 `--path` 是字面路径（不能当通配符或 `|` 解析），目录名含空格、`!` 也不能坏。
   - 驱动词分两类（`pick_driver`）：`SubExact`（单子串精确候选，验证时可 `skip=k` 跳过驱动词本身）与 `Filtered`（glob 最长字面量片段 `longest_literal` 长度需 >=2，或全 `Sub` 多候选 OR；候选取并集去重，`t.py` 为真时必须同时合并 `py_buf` 候选，验证时 `test_cand` 必须用 `skip=usize::MAX` 完整检查所有词包括驱动词本身）。路径条件的 `PathCache` 是单次 `search` 内每工作线程独享的惰性目录路径缓存（`map_init` 创建，`new()` 必须零堆分配，无路径词命中时不得分配哈希表/arena），拼出的 `full()` 字节须与「根项 `name + '\'`，其余 `父项折叠路径 + '\' + name`」逐字节一致；**不得跨查询缓存**（实时更新会改目录树/名字，`generation` 不随普通更新变化，跨查询缓存会拿到陈旧路径）。
   - `ae` 的多个 argv 由 `quote_term` 处理：含空白且不含引号的参数会被包成 `"..."` 短语再拼成一个查询串。改参数拼接规则时务必考虑含空格目录、含空格关键词和 `--`（之后全当搜索词）。
6. **`ae.exe` 与管道是公开接口**：
   - 退出码固定：`0` 成功、`1` 参数错误、`2` 无法获取索引；错误写 stderr。
   - 重定向到文件/管道默认 UTF-8，控制台自动正确显示中文，`-ansi` 才走系统代码页（GBK）。
   - 管道请求为若干行 `键\t值` 加空行，返回首行 `OK\t总数\t耗时毫秒`（总数始终为精确命中条数，与 `offset`/`max` 无关），后续 `d或f\t大小\tFILETIME\t完整路径`。第三方程序（例如同机的 MxRun 启动器用 `ae.exe` 做 `@` 文件搜索兜底）依赖这些行为，不要无兼容地改格式或默认编码。
7. **PowerShell 5.1 编码坑（本机真实踩过）**：
   - 所有源码/文档用 UTF-8；`.ps1` 脚本必须保存为 **UTF-8 with BOM**（`build-dist.ps1` 注释也强调了这点），否则 PS 5.1 按 GBK 解析中文会乱码。
   - **不要用 PowerShell 5.1 的 `Get-Content` / `Set-Content` 文本管道改源码**，它们默认按 ANSI 读写，会把中文变成 `?`（且结果可能不再是合法 UTF-8）。改文件直接用编辑工具。
   - PS 5.1 里抓取 `git log`、`cargo` 等原生命令的 UTF-8 输出时，先设 `[Console]::OutputEncoding = New-Object Text.UTF8Encoding($false)` 并在 `finally` 还原，`git log` 加 `-c i18n.logOutputEncoding=utf-8`，避免中文提交说明/发版说明变乱码。
8. **资源管理器右键菜单与自启**：只写当前用户 `HKCU`（`Software\Classes\Directory\shell\anything`、`Directory\Background\shell\anything`、`HKCU\...\Run`），不需要管理员权限。测试时不要给真实用户留下指向临时 exe 的右键菜单或自启项。
9. **Git 提交**：沿用仓库现有的简洁中文提交说明；提交前跑 `git status` 确认没有混入 `.local/`、用户数据（`settings.ini`、`index.bin` 等）或本地测试二进制。
