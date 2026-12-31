# JumpListEdit 跳转列表编辑器 / Jump List Editor

**中文** | [English](#english)

![JumpListEdit](assets/screenshot.png)

## 中文

Windows 跳转列表（Jump List）编辑工具：解析并编辑跳转列表文件（.ms）中的 DestList 数据，保存时同步修复对应编号 .lnk 流的目标路径。解决「程序被移动、改名或更换盘符后，任务栏右键菜单里的条目点击失效」的问题。

### 功能

- 打开 AutomaticDestinations / CustomDestinations 跳转列表文件，解析全部 DestList 条目（编号、路径、最近使用、交互次数、固定状态）；控制面板、设备管理器这类 shell 引用按本地化名称显示
- 编辑条目路径：同目录改名、盘符变化、跨目录与跨深度移动均支持；保存时同步修改对应 .lnk 流的目标（含卷身份重写，跨盘符移动后任务栏立即生效）
- 批量修改路径：按「旧前缀 → 新前缀」规则行批量替换
- 一键修复卷身份：批量修正链接的陈旧卷身份（列表中灰色条目即卷身份不匹配）
- 批量修复 Lnk 路径：DestList 路径有效但和 .lnk 路径不符时，把有效的 DestList 路径批量复制到 .lnk 路径（仅盘符路径与 UNC 路径）
- 有效路径探测：自动标记目标已不存在的条目；网址（http/https 等 scheme）、knownfolder 引用等非文件路径自动跳过
- 程序列表与条目列表实时筛选、表头拖拽调整列宽、窗口尺寸与位置记忆
- knownfolder（GUID）条目显示为「GUID {解析后路径}」，编辑结果等于解析目标时保留原引用不降级
- 「隐藏无跳转程序」开关：条目删光的程序在保存文件前仍保留在列表，保存后才隐藏
- 每次保存自动备份：写入前生成带时间戳的 .bak 备份，每个程序最多保留 50 份，超出删最旧
- 备份管理：右键程序名弹出备份列表（显示备份时间与条目数），可恢复到任意历史状态；恢复前自动快照当前文件（内容相同则跳过），单份备份可删除
- 命令行工具：--dump 解析列出条目、--scan 扫描本机全部跳转列表、--remove 删除匹配条目、--roundtrip 解析重写自检

### 使用方法

1. 从 Releases 下载 JumpListEdit.exe，直接运行（单文件免安装）
2. 在左侧程序列表点击目标程序，或「文件 → 打开文件」手动选择 .ms 文件
   - 跳转列表文件位置：%APPDATA%\Microsoft\Windows\Recent\AutomaticDestinations\（实时列表）与 CustomDestinations\（固定项）
3. 选中条目后点「编辑路径」修改单条，或用「批量修改路径」处理多条
4. 点「保存文件」写回，到任务栏右键菜单验证效果
5. 需要回退时：右键程序名打开备份菜单，点击备份条目确认恢复；条目旁的 ✕ 可删除单份备份

### 从源码构建

需要 Windows 与 Rust 工具链（edition 2024）：

```powershell
cargo build --release
```

产物：target\release\JumpListEdit.exe

### 技术栈

Rust + eframe (egui) 0.38 + rfd + chrono。不依赖第三方 Jump List / LNK 解析库，CFB/OLE 复合文件、DestList 与 MS-SHLLINK 格式均为手写实现。

### 注意

- 每次保存都会在同目录生成带时间戳的 .bak 备份（每个程序最多保留 50 份）；需要撤销时也可把某份备份改名回 .ms 手动恢复
- 程序配置保存在 %APPDATA%\JumpListEdit

## English

A Windows Jump List editor: it parses and edits the DestList data inside Jump List files (.ms) and, when saving, synchronizes the target path of the corresponding numbered .lnk streams. It fixes the problem where taskbar right-click menu entries stop working after the target program is moved, renamed, or switched to another drive.

### Features

- Open AutomaticDestinations / CustomDestinations jump list files and parse every DestList entry (id, path, last used time, interaction count, pinned state); shell references such as Control Panel and Device Manager are shown with localized names
- Edit entry paths: in-place rename, drive letter changes, and moves across directories and depths are all supported; saving updates the corresponding .lnk stream target, including volume identity rewrite, so the taskbar reflects a drive move immediately
- Batch path rewriting: bulk replace by "old prefix -> new prefix" rule rows
- One-click volume identity repair: batch-fix stale volume identities of links (gray entries in the list indicate a volume identity mismatch)
- Batch Lnk path repair: when a DestList path is valid but differs from the .lnk path, copy the valid DestList path to the .lnk in bulk (drive-letter and UNC paths only)
- Valid-path detection: entries whose targets no longer exist are marked automatically; non-file paths such as URLs (http/https and other schemes) and knownfolder references are skipped
- Live filtering for both the program list and the entry list, drag-to-resize column headers, and window size/position memory
- knownfolder (GUID) entries are shown as "GUID {resolved path}"; if the edited result equals the resolved target, the original reference is kept
- "Hide programs without jump lists" toggle: a program whose entries were all deleted stays in the list until the file is saved, then gets hidden
- Automatic backup on every save: a timestamped .bak backup is written before each save; up to 50 backups are kept per program, oldest pruned beyond that
- Backup management: right-click a program to open its backup list (with backup time and entry count) and restore any historical state; the current file is snapshotted before a restore (skipped when identical), and single backups can be deleted
- Command-line tools: --dump parses and lists entries, --scan enumerates all jump lists on the machine, --remove deletes matching entries, --roundtrip runs a parse/rewrite self-check

### Usage

1. Download JumpListEdit.exe from Releases and run it directly (single file, no installation)
2. Click the target program in the left program list, or use "File -> Open File" to pick a .ms file manually
   - Jump list files live in %APPDATA%\Microsoft\Windows\Recent\AutomaticDestinations\ (live lists) and CustomDestinations\ (pinned items)
3. Select an entry and use Edit Path to modify a single entry, or Batch Edit Paths for multiple entries
4. Click Save File to write back, then verify from the taskbar right-click menu
5. To roll back: right-click the program to open its backup menu, click a backup entry and confirm the restore; the X next to an entry deletes that backup

### Build from source

Requires Windows and the Rust toolchain (edition 2024):

```powershell
cargo build --release
```

Output: target\release\JumpListEdit.exe

### Tech stack

Rust + eframe (egui) 0.38 + rfd + chrono. No third-party Jump List / LNK parsing libraries are used; the CFB/OLE compound file, DestList and MS-SHLLINK formats are all hand-written implementations.

### Notes

- Every save creates a timestamped .bak backup in the same directory (up to 50 kept per program); to undo manually you can also rename a backup back to .ms
- App settings are stored in %APPDATA%\JumpListEdit
