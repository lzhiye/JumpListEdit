> 2026-12-28 晚精简重写：删去已解决的 Bug 叙事与验证日记，只保留仍然有效的功能状态与格式经验。

# JumpListEdit 跳转列表编辑工具 — 交接摘要

> 用途：把本摘要整体粘贴进新会话的第一条消息，即可无缝接手。

## 项目位置与技术栈

- 代码：E:\Rust Projects\JumpListEdit（Rust edition 2024；GUI 用 eframe 0.38 + rfd 0.18；依赖仅 eframe/rfd/chrono，无 LNK 解析库，格式全部手写手术）
- 构建依赖 winres 0.1.12（build.rs 嵌入 assets\icon.ico 为 exe 图标，纯 Rust 无需 rc.exe）；assets\ 存 icon-src.png（源图）、icon.ico（多尺寸）、icon64.rgba（64x64 非预乘 RGBA，main.rs include_bytes! 嵌入并经 ViewportBuilder::with_icon 设为窗口/任务栏图标）
- Git 仓库已初始化（2026-12-28）；约定：较大修改完成后必须 git commit 提交版本
- 发布二进制：target\release\JumpListEdit.exe；配置目录 %APPDATA%\JumpListEdit（首启自动迁移旧 %APPDATA%\jledit 设置）
- 测试夹具在项目 test\ 目录（CARGO_MANIFEST_DIR 相对定位）；辅助脚本在 E:\jumplist-tools\test\（lnkdump.js、lnkparse.js、cfb_dump.js、lnkpatch 等，Node v24.14.0）
- 实时跳转列表示例：C:\Users\lzhiy\AppData\Roaming\Microsoft\Windows\Recent\AutomaticDestinations\dfd251bedf84a8f9.automaticDestinations-ms

## 源码结构

- src/cfb.rs：CFB/OLE 复合文件读写（read_cfb / write_cfb，重建合法红黑树目录）
- src/destlist.rs：DestList 解析与 set_path
- src/lnk.rs（核心）：LNK 流目标手术——rename_target（变长改名 + 目录项手术/合成 + 跨盘符卷身份重写 + verify 自检）、current_target（LinkInfo LocalBasePath 优先，IDList 短名兜底）、sync_stream_target（统一入口，目录链一致性预检）
- src/main.rs：FileDoc、save_doc、confirm_edit、remove_entry_and_stream、sync_custom_destinations、批量修改、knownfolder 解析、灰色条目显示、批量修复卷身份、条目表 LNK路径列与列宽拖拽调整
- src/apps.rs、src/i18n.rs、src/settings.rs

## 当前功能状态（无遗留待办）

- 设计原则（用户拍板）：编辑必须同步修改 .ms 内对应编号 .lnk 流，绝不允许静默跳过；曾实装过「更深层静默跳过」，已被撤销。
- save_doc 流程：备份 .bak（存在不覆盖）→ 重写 DestList → 应用 pending_renames 三元组（条目号,旧路径,新路径）同步各 LNK 流 → write_cfb → 就地写回 → sync_custom_destinations 同步 sibling 固定项文件（存在才处理）。返回 (bak 路径, 警告列表)。
- .lnk 同步能力（lnk.rs，均经用户实测或回归测试）：同目录改名、盘符变化（需同步重写 0x2f 卷项盘符字节 + VolumeID 驱动器类型/序列号，12-28 深夜修复并经用户实测通过）、跨目录同深度（目录项逐层改短名+长名）、新路径更浅（删末尾目录项）、新路径更深（克隆最深目录项合成，保持原编码与偶数对齐；旧路径在盘根无目录项时以文件项做模板，class 转目录 (c & !0x03)|0x01、flag 0x20→0x10）、8.3 短名别名、share-link 布局。CustomDestinations 固定项直调 rename_target，同获全部能力。
- 守卫：盘符/跨卷编辑防御已于 12-28 移除（crosses_volume 卷序列号比对守卫已删）；深夜实测发现仅改字符串后任务栏仍显示旧盘符，根因是 shell 按卷身份解析目标，已补实装 rewrite_volume_identity（跨盘符移动时重写卷项与 VolumeID），用户实测盘符修改成功；lnk_dir_chain_mismatch（链接目录链与其自身目标不符，如 UNC/共享链接）保留。
- 已错位列表的重触发技巧：批量修改路径 旧文=新文=当前盘符 → 修改 → 保存文件，可重新触发 .lnk 同步。
- 编辑对话框键盘导航：EditDialog 带 focus 状态机（0=路径输入框、1=确定、2=取消），对话框内 Tab 循环前进、Shift+Tab 循环后退（(focus+N)%3）、Enter 在输入框/确定上提交（焦点在取消时不触发）、Esc 取消关闭；每帧按 focus 对目标控件 request_focus()，焦点框用 Painter::rect(rect.expand(2.0), 4.0, TRANSPARENT, Stroke::new(1.5, rgb(90,160,240)), Outside) 高亮（注意 egui 0.38 的 rect 是 5 参数签名）；提示文案含键盘说明。已经 GUI 实测：Tab 焦点框 输入框→确定→取消→输入框 循环、Shift+Tab 回退、Esc 关闭不提交。
- 批量修改对话框键盘导航：BatchDialog 带 focus 索引（每规则行 3 站：旧文本、新文本、删除按钮，后接 添加规则、确定、取消，total = n_rows*3+3）；Tab/Shift+Tab 循环、Enter 仅在输入框或确定上应用（删除/添加/取消按钮上的 Enter 留给按钮自身激活）、Esc 取消；蓝色焦点框同编辑对话框。GUI 实测：Tab 前进循环、真实 Shift+Tab 回退、Esc 关闭不应用规则。
- 删除：GUI 删除按钮与 CLI --remove 均为文件手术，同时删 DestList 条目和对应 .lnk 流；另有批量修改路径；knownfolder（GUID 类）条目列表显示「GUID {解析后路径}」，编辑结果等于 GUID 解析目标时保留原 knownfolder 引用不降级。
- cargo test 不刷新主二进制——CLI/GUI 验证前务必 cargo build --release。
- 批量修复卷身份：工具栏与编辑菜单「一键修复卷身份」按钮——对灰色条目（流卷身份与路径盘符序列号不一致）批量调 lnk::align_volume_identity 重写 0x2f 卷项盘符 + VolumeID 类型/序列号为该盘当前身份，改动留在内存待保存；典型场景是盘符曾挂过其他卷的陈旧链接（如 Notepad4 的 E:\按键精灵日志.log 记录序列号 0x346D0BAF 而当前 E: 为 0x9DF45B7F）。用户实测通过：点击修复后灰行全部恢复正常。灰行判定 find_volume_mismatches 跳过 scheme/opaque/knownfolder 引用。按钮默认禁用，仅当列表中存在灰行（mismatch_rows 非空）时激活。
- 条目表列：条目#、有效、DestList路径、LNK路径（每行按编号流现算 lnk::current_target，无流/解析失败留空）、最近使用、交互；表头兼作列宽拖拽手柄（边界 ±5px 内悬停显示水平调整光标，drag_started 锁定列、drag_delta 改宽、drag_stopped 存盘），显式宽度持久化于 settings.ini 的 col_widths（全 0 = 自动布局：两个路径列均分剩余宽度）；未拖过前保持旧的自动拉伸布局。
- 条目表实时筛选：表格上方筛选框（App.item_filter），大小写不敏感匹配条目#/DestList路径/LNK路径/最近使用/交互列，过滤时显示 命中数/总数；可见行携带原条目索引（draw_item_table 收 (usize, 行) 对），选中/勾选/编辑始终绑定原 DestList 条目；表头全选复选框只切换当前可见行（隐藏行勾选状态保留，批量删除不会误伤）。两个筛选框（程序/条目）尾部均有 ✕ 清除按钮：筛选为空时灰色禁用，有内容时可用，点击即清空。
- 窗口位置记忆：settings.ini 新增 win_rect = x,y,w,h（外框左上角位置 + 内容尺寸）；每帧变化超过 1px 即写盘，最大化/最小化/全屏时不保存（避免存下临时矩形）；启动时全 0 = 未保存过则用默认 [1150,720] 且不设位置，否则 with_position + with_inner_size 恢复（位置存外框坐标、尺寸存内容尺寸，避免窗口逐次变大）。
- 测试状态：cargo test --release 17 项全过；警告基线 1（lnk.rs short_end dead_code）；release exe 2026-12-28 22:07（含图标、筛选、对话框键盘导航、光标位置修复、编辑对话框加宽版本）。
- 待用户实测更深层手术：GUI 把条目改到更深目录保存后，点击应打开新位置，--dump 核对目录项名。若 shell 拒绝（条目消失/点击不可用），排查优先级：① 目录项 BEEF 块 +20 MFT 引用号（克隆项保留模板旧值）② 末尾 2B 块链偏移 ③ DOS 时间/FILETIME；可 GetFileInformationByHandleEx(FileIdInfo) 取新目录真实文件引用号回填再试。

## 格式要点与坑（持久经验）

- IDList 末尾 2 字节 0x0000 终止符（计入总 size，遍历要跳过、重建要补回）；目录链与路径分量 1:1；卷项（0x2f "X:\"）盘符字节（项偏移 +3，即 data[0]）在跨盘符移动时重写，This PC（0x1f）与 GUID 卷项（0x2e）不动。
- 目录项/文件项布局：[size:2][class:1][5×00][4B DOS 时间][2B flag（目录 0x10、文件 0x20）][短名 NUL 结尾、偶数对齐][BEEF0004 扩展块链]。class bit0 区分目录/文件、bit 0x04 定短名编码（置位 UTF-16、清零 ANSI 代码页，替换短名时按编码往返）。
- BEEF0004 块内布局：+0 size、+2 ver、+4 签名、+8 8B FILETIME、+16 u32 长名偏移、+20 8B MFT 引用号、长名 UTF-16+NUL、末尾 2B 块链在项内起始偏移（blocks_at 是 item 相对偏移，转 new_data 偏移减 2）。长名偏移随版本：v9=46、v8=42、v7=38、v3..6=20。
- 扩展块链必须从偶数 item 偏移开始（at += at % 2）：短名长度奇偶翻转时旧填充必须重算，替换区域 12..blocks_at-2；解析 BEEF0004 块时带奇偶回退，兼容被旧代码写坏的文件。
- 目标项匹配三级优先：① BEEF0004 长名==旧名 ② 项短名==GetShortPathNameW(旧路径) 的文件名（大小写不敏感）③ IDList 恰一个文件项。GetShortPathNameW 对磁盘不存在的路径返回 0——查新名 8.3 失败就回退新长名（shell 对无别名文件本就如此存）。
- LinkInfo：LocalBasePath 是系统 ANSI 代码页（本机 936/GBK），current_target 优先取它（只取 IDList 短名会丢目录信息）；字符串区变长后按原偏移顺序重排并回写各 off 字段；重建后必须把新长度回写开头 LinkInfoSize 字段——漏写的症状是该条目从菜单消失但文件整体被接受（与整文件拒绝的「整列表清空」症状可区分）；原版流 LinkInfo 内 NUL 后多余的 1 字节填充可丢弃，shell 接受。
- 卷块：LinkInfo +12 偏移指向，+4 驱动器类型、+8 卷序列号；shell 按卷标识解析目标——仅改字符串不生效（12-28 深夜实测：E:\... 改 D:\... 后任务栏仍显示 E:\，目录部分已生效），跨盘符移动必须同步重写 VolumeID +4/+8 与 0x2f 卷项盘符字节（已实装于 rewrite_volume_identity：用 GetVolumeInformationW/GetDriveTypeW 查新盘身份；新盘查不到时保守跳过，症状是显示仍为旧盘符）。
- share-link 型 LNK：LinkInfo +8 dword 为存在标志（bit0=VolumeID、bit1=网络共享），置位时 +20 是 share 块偏移（CommonPathSuffix 在 +24）；share 块 +8 u32=UNC netname 偏移，netname NUL 后紧跟相对路径（CommonPathSuffix 常指向同段）；LocalBasePath 只存基础目录，文件名在相对路径里。LBP 仅在等于旧路径或以 反斜杠+旧文件名 结尾时才改写；current_target 在 bit1 置位时拼接还原完整路径（LBP 为空则拼 UNC）。
- shell 会自行重写编号 .lnk 流（点击后约 9 字节 diff：时间戳/VolumeID 刷新，目录项结构与名称保留）——验证时区分「shell 重写」与「我们的重建」。
- 同卷下菜单点击解析不严格依赖 LNK 滞留目标（点击实测落到新位置，候选解释：shell 同卷按文件名回退查找），但这不豁免 LNK 同步的设计原则要求。
- CFB：链尾 ENDOFCCHAIN=0xFFFFFFFE（0xFFFFFFFF 是空闲扇区）；目录必须是合法红黑树，非法时 shell 整文件拒绝而 StgOpenStorage 仍返回 S_OK（ole32 通过不代表 shell 接受）。
- CFB 文件最后一个扇区可能不满 512 字节（shell 重写后常见）；read_cfb 必须钳制读取实际存在的字节，丢弃会截短流、DestList 解析失败（12-28 Notepad4 消失事故：2106024 % 512 = 168，DestList 短 168 字节解析报错，叠加 hide_empty=1 整个条目被隐藏）；回归测试 cfb::tests::read_cfb_partial_last_sector / read_cfb_partial_directory_tail。
- edition 2024：extern "system" 块必须写成 unsafe extern "system"。
- 辅助脚本缺陷：test/cfb_dump.js 自带 ENDOFCCHAIN bug（0xFFFFFFFF，解析正确文件会越界崩）；lnkdump.js 的 flag 表不可靠。

## CustomDestinations 固定项文件

- 格式（非 CFB）：42 字节 preamble（含疑似记录数的 u32 与 CLSID 16B）+ 裸 LNK 记录直接拼接（无长度前缀），记录用 LNK 头签名 4C 00 00 00 01 14 02 00 定位；改名不改记录数，preamble 无需动。
- sibling 定位规则：目录分量 AutomaticDestinations→CustomDestinations、文件名后缀 .ms→.customDestinations-ms。Excel 右键菜单读 cust 固定项而非 DestList（Notepad3/4 无 cust 文件，纯 DestList 驱动）。
- 回归测试 cust_twin_sync_renames_record（夹具 test/cust_e2e_src.customDestinations-ms）。

## 参考资料

- libyal Jump Lists 格式：https://raw.githubusercontent.com/libyal/dtformats/main/documentation/Jump lists format.asciidoc
- MS-SHLLINK 规范：https://learn.microsoft.com/zh-cn/openspecs/windows_protocols/ms-shllink/
- 本地权威参考：E:\jumplist-tools\shell\src\lnk.rs + item.rs（sootmark-shell，shell item/PIDL 格式）

## 近期改动（简）

- 12-27：变长改名同步、8.3 别名匹配、share-link、LinkInfoSize 回写。
- 12-28 白天：CFB 红黑树/ENDOFCCHAIN 修复、偶数块链对齐、cust 固定项同步、盘符变化、跨卷守卫、跨目录同深度/更浅手术。
- 12-28 晚：更深层目录项合成实装（撤销「更深静默跳过」）。
- 12-28 深夜：移除盘符编辑防御（crosses_volume 守卫删除）；修复 CFB 读取丢弃不完整尾扇区（Notepad4 从程序列表消失）；新增 2 项回归测试。
- 12-28 深夜（续）：跨盘符移动实装卷身份重写——0x2f 卷项盘符字节 + VolumeID 驱动器类型/序列号（新增 drive_identity/rewrite_volume_identity，FFI 增 GetVolumeInformationW/GetDriveTypeW）；新增回归测试 cross_drive_move_rewrites_volume_identity（夹具 lnk_cad_sample.lnk，E→D 盘符重写、同盘改名不动卷身份、D→E 移回恢复）；用户实测盘符修改成功。
- 12-28 深夜（再续）：新增「修复卷身份」批量功能（lnk::align_volume_identity + 工具栏/菜单按钮 + i18n），批量修正陈旧链接的卷身份；灰行提示文案更新；新增回归测试 align_volume_identity_repairs_stale_identity；用户实测通过。
- 12-28 深夜（续2）：条目表新增 LNK路径列（原「路径」表头改为「DestList路径」）、表头拖拽调列宽（settings.ini col_widths 持久化）；egui 0.38 拖拽 API 为 drag_started()/drag_delta()→Vec2/drag_stopped()（无 drag_released，drag_delta 不返 Option）。
- 12-28 深夜（续3）：修复按钮改名「一键修复卷身份」且默认禁用、仅列表有灰行时激活；新增窗口位置/尺寸记忆（settings.ini win_rect，最大化时不保存）。
- 12-28 深夜（续4）：新增应用图标（用户提供的剪贴板图 → assets\icon.ico 七尺寸 + icon64.rgba 窗口图标；build.rs 接 winres）；条目表新增实时筛选框（匹配计数、全选仅作用可见行）。
- 12-28 深夜（续5）：两个筛选框尾部加 ✕ 清除按钮（空时禁用）；GUID 条目显示格式改为「GUID {解析后路径}」。
- 12-28 深夜（续6）：编辑小对话框支持键盘操作——Tab/Shift+Tab 在 输入框/确定/取消 间循环切换（蓝色焦点框高亮当前控件）、Enter 确定、Esc 取消；修复用户报告的「无法用 TAB 选择控件」问题；GUI 实测通过。
- 12-28 深夜（续7）：批量修改路径对话框支持键盘操作——Tab/Shift+Tab 循环切换（焦点序：每行 旧文本→新文本→删除，再 添加规则→确定→取消，蓝色焦点框高亮）、Enter 应用、Esc 取消；提示文案含键盘说明；GUI 实测通过（cua pressKey 的 shift+Tab 不被 egui 识别为 Shift，验证真实组合键需用系统级 keybd_event 模拟）。
- 12-28 深夜（续8）：修复批量修改路径对话框鼠标点击无法切换焦点的问题——原实现每帧对焦点索引处控件强制 request_focus()，鼠标点击刚给新文本框的焦点下一帧就被抢回；改为边沿触发：仅 Tab 切换帧与对话框首帧主动 request_focus()（新增 BatchDialog.focus_set 持久化标志），其余帧按控件实际 has_focus() 反向同步 focus 索引，鼠标点击可在输入框/按钮间自由移动焦点且高亮框跟随。GUI 实测：点击新文本框焦点与光标即入框、点击回旧文本框正常、点击后 Tab 照常前进到删除按钮、Esc 关闭不应用。
- 12-28 深夜（续9）：修复对话框焦点循环回绕后高亮与真实焦点脱节的问题——egui 0.38 自带 Tab/方向键焦点遍历（begin_pass 按持焦控件 EventFilter 决定方向，释放焦点置 give_to_next 交下一个 interested_in_focus 控件接管；Shift+Tab 经 widget_next_frame 下帧生效），与我们的 request_focus 打架：批量对话框从取消回绕到旧文本框时 give_to_next 残留，下一帧被新文本框抢走焦点（高亮在旧框但光标/输入在新框）；编辑对话框 Shift+Tab 回绕时 widget_next_frame 覆盖 request_focus。修复：每帧对实际持焦控件 set_focus_lock_filter(tab/方向键/escape 全 true) 压制内置遍历（TextEdit 自身每帧会重设锁，必须在其布局后设置）；编辑对话框升级为边沿触发+has_focus 同步模式（EditDialog.focus_set）。GUI 实测：批量对话框 Tab 6 次回绕输入正常、编辑对话框 Tab 3 次回绕输入正常、Esc 取消不提交。
- 12-28 深夜（续10）：修复编辑/批量对话框打开时光标停留在旧位置的问题——egui TextEdit 状态（含光标字符位置）按控件 id 持久化，未显式指定 id 时用 next_auto_id（按界面布局位置生成），对话框每次打开布局相同→同一 id→上次点击/输入的光标位置被恢复；cursor_at_end（默认开）只在无历史光标状态时生效（events 里 state.cursor.range(galley).unwrap_or(default)）。修复：App 增加 dlg_seq 计数器，open_edit/open_batch_fix 各 +1，输入框显式 .id(ui.make_persistent_id((salt, dlg_seq[, ri])))，每次打开获得全新状态，光标默认回到文末。注意 egui 0.38 的 Id::new 已弃用（提示用 Id::unique/IdSalt::new），用 make_persistent_id 替代；TextEdit 自身每帧会用 builder 的 event_filter 重设 focus lock，锁过滤器必须在其布局之后设置。GUI 实测：中部点光标→关闭→重开，光标回到文末。
- 12-28 深夜（续11）：编辑路径对话框加宽——输入框 desired_width 560→1120，并给编辑对话框 Window 加 .default_width(1160.0)。根因：egui 新窗口首帧 sizing pass 以默认尺寸 340x420 起算，TextEdit 的 desired_width 被 at_most(available_width) 钳制（text_edit/builder.rs），输入框实际仅 ~333px 且窗口宽随内容锁定；批量对话框此前已用 default_width(680.0) 同理规避。像素实测输入框 1127px（含描边），deepseek-harness 长路径完整显示；GUI 验证通过，cargo test 17 项全过。
- 12-28 深夜（续12）：项目发布到 GitHub 公开仓库 https://github.com/lzhiye/JumpListEdit（remote origin 已配置，master 分支已推送并建立跟踪；推送凭据来自 Windows 凭据管理器中 gh CLI 条目，令牌未落盘未回显）。
- 12-29（续14）：新增「批量修复Lnk路径」功能——后台有效性检测同时找出 DestList 路径有效（盘符/UNC 绝对路径且目标存在）但 .lnk 目标与之不一致的条目；工具栏与编辑菜单新增按钮（仅当存在此类条目时激活），一键把 DestList 路径同步写回对应 .lnk 流（复用 sync_stream_target，含目录链与跨盘符卷身份处理），保存文件时落盘；i18n 中英双语。cargo test 17 项全过。

- 12-29（续15）：Shell 命名空间引用支持——控制面板等跳转列表里的 :::{CLSID} 条目按内置常见 CLSID 中英对照表解析为友好名称显示（此电脑/回收站/桌面/控制面板/设备和打印机/网络等，未知名显示 Shell{CLSID}），有效性检测整体跳过不再标红；同时修复 path_root 把 ":::" 的第二个冒号误当盘符根导致整组条目标红的问题。cargo test 18 项全过。
## 可选方向

- 合成目录项回填真实 MFT 引用号/时间戳（GetFileInformationByHandleEx FileIdInfo）。
- GUI 增加「预览 LNK 目标」列。

