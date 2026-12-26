# anything

无需管理员权限的本地文件名极速搜索（类似 Everything），单个 exe、无任何依赖，适合内网/离线机器。

## 0.3.7

- `ae` 与第三方程序的管道分页搜索提速：百万级命中只取前几十条时只排所需前缀而不做全量排序，同时首行命中总数仍为精确值；207 万索引下 `!tmp` 取前 20 服务端耗时从约 45ms 降到约 11ms。
- 路径条件搜索提速：`under:`、`-path`、`path:` 及含 `\` 的路径词改为按需拼接并记忆化本次搜索用到的父目录路径，省去每次为全表目录预建路径表；`D:\work` 下关键词搜索服务端从约 20ms 降到约 5ms。
- 排序结果、查询语法、`ae` 参数与退出码、管道协议与编码、`index.bin` 格式和常驻索引内存均未改变，覆盖升级无需重扫。

## 文件

| 文件 | 说明 |
|------|------|
| `anything.exe` | 主程序（图形界面 + 托盘 + 后台索引） |
| `ae.exe` | 命令行搜索工具（类似 Everything 的 `es.exe`），供脚本和第三方程序调用 |

两个程序文件放在同一目录即可，直接双击 `anything.exe` 运行。不需要安装，不需要管理员权限，不需要 .NET 或 VC++ 运行库。

主窗口首次打开居中显示；手动移动或调整大小后自动记住位置与尺寸，下次启动恢复上次位置（若保存的位置已不在当前显示器可视范围内，例如拔掉外接显示器后，则自动回到居中位置）。设置窗口每次都在主窗口居中弹出。

**便携模式**：发布包中的空文件 `portable.flag` 是便携模式标记，配置、索引和界面状态都保存在 exe 所在目录，可以整个文件夹拷走或放 U 盘。旧版目录已有的 `settings.ini` 也会继续启用便携模式。两种标记都没有时，数据保存在 `%LOCALAPPDATA%\anything\`。

数据文件（均不会包含在发布包中）：

- `settings.ini`：用户设置，在设置窗口点击“保存”时生成或更新
- `settings.ini.bak`：保存前的上一版设置，用于异常恢复
- `index.bin`：索引文件
- `ui.ini`：界面状态（主窗口位置与大小、预览面板开关与宽度），程序自动维护

**覆盖升级**：直接解压新版覆盖程序文件即可。发布包只更新 exe、README 和 `portable.flag`，不会覆盖上述用户数据。

## 工作原理

- **首次运行**：多线程遍历所有本地磁盘建立索引。固态盘约每秒 20～40 万个文件，机械盘慢得多；每个盘扫完就可以搜，不用等全部扫完
- **之后启动**：不到 1 秒加载上次的索引，马上可以搜；后台再低优先级重扫一遍，校正程序关闭期间的变化（可在设置里关闭）
- **运行期间**：实时监视文件变化（新建、删除、改名、移动、修改），索引随时最新
- 没有管理员权限读不了 NTFS 主文件表（MFT），所以首次建索引比 Everything 慢，但搜索速度相当

## 搜索语法

| 写法 | 含义 |
|------|------|
| `abc def` | 同时包含 abc 和 def（空格 = 并且） |
| `a\|b` | 包含 a 或 b |
| `!abc` | 不包含 abc |
| `*.psd`　`a?c` | 通配符，匹配完整文件名 |
| `xmwj` | 拼音首字母，可搜到“项目文件” |
| `work\`　`\src\ *.rs` | 含 `\` 的词在完整路径中匹配 |
| `path:abc` | 在完整路径中匹配 |
| `under:D:\Work` | 只搜这个目录下面（路径整体当字面量，可含空格等特殊字符） |
| `regex:^a.*\.rs$` | 正则表达式（`regex:path:...` 匹配完整路径） |
| `ext:png;jpg` | 按扩展名 |
| `file:`　`folder:` | 只要文件 / 只要文件夹 |
| `size:>10mb`　`size:1mb..1gb` | 按大小 |
| `dm:today`　`dm:week`　`dm:2026-10-01`　`dm:>2026-01-01`　`dm:2026-01..2026-06` | 按修改时间（today yesterday week month year） |
| `"a b"` | 引号包住含空格的词 |

## 快捷键

| 按键 | 作用 |
|------|------|
| `Ctrl+Alt+F`（可改） | 全局呼出 / 隐藏 |
| `↓` | 从搜索框进入结果列表 |
| `Enter` / `Ctrl+Enter` | 打开 / 打开所在文件夹并选中 |
| `F2` | 重命名选中项（列表内原地编辑，默认选中主文件名；`Enter` 确认，`Esc` 取消） |
| `Ctrl+C` / `Ctrl+Shift+C` | 复制完整路径 / 复制文件（可在资源管理器粘贴） |
| `Esc` | 清空搜索；再按一次隐藏窗口 |
| `F3` | 显示 / 隐藏右侧图片预览面板 |
| `F5` | 立即重建索引 |
| `F1` | 帮助 |

结果列表采用白色与浅灰色交替的斑马条纹背景，方便逐行查看，选中行保留系统高亮。点列标题可按名称、路径、大小、修改时间排序；结果可以直接拖到资源管理器或其他程序。默认四列自动铺满列表可视宽度（大小、修改时间固定宽，名称按结果文件名估宽、路径占剩余宽度），开启预览或缩放窗口时四列都保持可见；手动拖动过列宽后本次运行保持你的自定义宽度。`F2` 或右键菜单“重命名”可直接在列表里改名，文件名含非法字符或目标已存在时会提示失败且不覆盖已有文件；改名后由实时监视自动更新列表，选中状态不保留。关闭窗口只是隐藏到托盘，退出请用托盘菜单或“文件 → 退出”。

## 资源管理器右键菜单

菜单“文件 → 资源管理器右键菜单”勾选后，在资源管理器里右键文件夹、或在文件夹空白处点右键，会多出一项“在 anything 中搜索”，直接搜索这个目录下的内容。

- 只写当前用户的注册表（`HKCU\Software\Classes\Directory\shell\anything` 和 `...\Directory\Background\shell\anything`），不需要管理员权限，也不改系统全局设置
- 再点一次取消勾选，会删掉这两处注册表项
- 命令里记的是当前 exe 的完整路径，把程序挪了位置（比如便携版换个目录）之后重新勾选一次即可

## 启动参数（anything.exe）

```
anything.exe --path D:\Work    直接搜索这个目录（右键菜单就是这么调用的）
anything.exe /min              启动后隐藏到托盘
```

`--path` 把整个目录路径当字面量，目录名里带空格、`!` 之类的字符也不会被当成搜索语法。目录条件后会自动补一个空格，光标停在空格后，可以直接输入关键词继续搜索。已经在运行时，新的一次调用会把目录交给已有窗口，不会再开一个实例。

## 图片预览

右侧预览面板（`F3` 或“查看 → 图片预览面板”开关，拖动左边的分隔条调宽度）：选中图片立即显示，用 ↑↓ 在同名图片之间切换就能逐个对比。

- 小图按原尺寸 1:1 显示（不放大糊掉），大图按面板大小高质量缩小，下面标出缩放比例
- 透明区域显示灰白棋盘格，图片边界有细框，方便看清透明边缘
- 显示尺寸、格式、位深、是否含透明、文件大小、修改时间、所在目录
- 双击预览图打开文件，右键与列表右键菜单相同；文件被修改后自动刷新

支持的格式（全部用系统自带组件或内置解码，不需要安装任何东西）：

| 格式 | 说明 |
|------|------|
| PNG、JPG、BMP、GIF、TIFF、ICO | Windows 图像组件（GIF 显示第一帧，ICO 显示最大尺寸） |
| WebP、HEIC、AVIF | Windows 11 自带或安装了对应“图像扩展”时可用 |
| DDS | 支持 DXT1~5（BC1~3）、BC4、BC5、未压缩格式；BC6H/BC7 暂不支持 |
| TGA | 内置解码，支持 RLE 压缩、调色板、灰度、透明通道 |
| PSD、PSB | 内置解码文件中的合并图像，不需要 Photoshop（保存时需勾选“最大兼容”，这是默认设置）；支持 RGB/CMYK/灰度/索引色，8/16/32 位 |
| SVG | Direct2D 渲染（支持 SVG 常用子集，不支持文字和滤镜），按面板大小渲染 |
| 其他 | 尝试借用资源管理器的缩略图（装了对应缩略图扩展时可用） |

解码在后台线程进行，快速翻动时只解最后一张；最近看过的图会缓存，来回切换时立即显示。

## 命令行 ae.exe（供第三方程序调用）

```
ae [选项] 搜索词...
```

| 选项 | 说明 |
|------|------|
| `-n <N>` / `-o <N>` | 最多输出 N 条 / 跳过前 N 条 |
| `-s name\|path\|size\|date\|none`、`-desc` | 排序列、倒序 |
| `-path <目录>` | 只搜该目录下 |
| `-regex <正则>` | 正则匹配文件名 |
| `-count` | 只输出匹配数量 |
| `-size`、`-dm` | 附加输出大小（字节）、修改时间 |
| `-name` | 只输出文件名 |
| `-csv`、`-tsv`、`-json` | 输出格式（默认每行一个完整路径） |
| `-0` | 每条以 `\0` 结尾 |
| `-out <文件>` | 写入文件（UTF-8） |
| `-ansi` | 以系统代码页（GBK）输出，兼容老程序 |
| `-offline` | 不连接 anything，直接读索引文件 |
| `-status`、`-rescan` | 查看索引状态、让 anything 重建索引 |

例子：

```bat
ae -n 20 -s date -desc ext:log dm:today
ae -json -size *.psd > psd.json
ae -count file: size:>1gb
ae -path D:\Work -csv -size -dm ext:xlsx;docx -out list.csv
```

- anything 运行时，ae 通过命名管道 `\\.\pipe\anything-<用户名>` 查询，毫秒级、结果实时
- anything 未运行时，ae 自动读取上次保存的索引（stderr 会有提示）
- 输出到控制台时自动正确显示中文；重定向到文件或管道时默认是 UTF-8，老程序需要 GBK 时加 `-ansi`
- 退出码：0 成功，1 参数错误，2 无法获取索引

### 其他语言直接调用管道

不想启动 ae.exe 的话，也可以直接连接命名管道：发送若干行 `键\t值`，以空行结束；返回第一行 `OK\t总数\t耗时毫秒`，之后每行 `d或f\t大小\t修改时间(FILETIME)\t完整路径`。

```python
# Python 示例
import os
name = r"\\.\pipe\anything-" + os.environ["USERNAME"]
with open(name, "r+b", buffering=0) as p:
    p.write("q\t*.psd\nsort\tdate\ndesc\t1\nmax\t10\n\n".encode("utf-8"))
    for line in p.read().decode("utf-8").splitlines()[1:]:
        kind, size, mtime, path = line.split("\t", 3)
        print(path)
```

可用的键：`cmd`（search / status / rescan）、`q`、`sort`（name / path / size / date / none）、`desc`（0/1）、`offset`、`max`。

## 设置

菜单“文件 → 设置”打开原生设置窗口，可以修改：

- 索引目录与排除规则，支持浏览并添加文件夹；索引目录留空表示所有本地固定磁盘
- 全局呼出快捷键、拼音首字母搜索
- 开机自动启动、资源管理器右键菜单（仅当前用户，不需要管理员权限）
- 启动时重扫方式、固态盘和机械盘扫描线程数（1～64）

点击“保存”后立即应用；索引范围不变时不会重扫。“恢复默认”先恢复窗口中的配置值，再点保存才会写入。“取消”不修改任何文件。

旧版 `settings.ini` 可以直接使用。以后新增配置项时，旧文件缺少的项目自动使用程序内置默认值，无需手工补文本。仍可手工编辑 `settings.ini`，然后在菜单选择“重新加载设置文件并重建索引”或重启。

## 编译

需要 Rust（stable，`x86_64-pc-windows-msvc` 目标）和 VS Build Tools（含 Windows SDK）。

图标、manifest、版本信息由 `build.rs` 调用 Windows SDK 的 `rc.exe` 编进 exe，**找不到 `rc.exe` 会直接编译失败**——避免发出没有图标、没有版本号的包。SDK 不在默认位置时用环境变量指定：

```
set RC_EXE=C:\Program Files (x86)\Windows Kits\10\bin\10.0.22621.0\x64\rc.exe
```

```
cargo build --release
```

产物在 `target\x86_64-pc-windows-msvc\release\`，静态链接 C 运行库，可直接拷到其他 Win10/11 机器运行。

打包便携版：

```powershell
powershell -ExecutionPolicy Bypass -File build-dist.ps1
```

生成 `dist\anything-<版本>-portable.zip`。打包脚本会检查压缩目录中不含 `settings.ini`、`settings.ini.bak`、`index.bin` 和 `ui.ini`，避免升级覆盖用户数据。

### 没有 VS Build Tools 的机器（可选 MinGW 路线）

默认编译目标仍是上面的 MSVC。没装 VS Build Tools、但装有 MinGW-w64（含 `windres`）的电脑可改用下面的 MinGW 方式构建；0.3.7 便携发布包即用此方式构建（仅依赖 Win10/11 系统 DLL）：

```
cargo build --release --target x86_64-pc-windows-gnu
```

需要 `windres` 在 `PATH` 中，或用环境变量 `WINDRES=<windres.exe 完整路径>` 指定。GNU 目标下 `build.rs` 同样会嵌入图标、manifest 和版本信息，找不到 `windres` 会直接编译失败。产物在 `target\x86_64-pc-windows-gnu\release\`，仅依赖系统自带 DLL，可直接拷到 Win10/11 运行。

用 MinGW 打便携包给打包脚本加 `-Target` 参数即可（不传 `-Target` 时默认仍是 MSVC）：

```powershell
powershell -ExecutionPolicy Bypass -File build-dist.ps1 -Target x86_64-pc-windows-gnu
```
