# TokTakenWin

TokTakenWin 是 [TokTaken](https://github.com/Hanmo123/TokTaken) 的 Windows x64 客户端，使用 Rust、Tauri 2 和 [Cloudflare Kumo](https://github.com/cloudflare/kumo) 构建。在本机离线记录 Token、请求次数和回合数，登录后可选择向 TokTaken 同步哪些项目。

[下载正式版](https://github.com/gggxbbb/TokTakenWin/releases/latest) · [更新记录](RELEASE.md)

## 安装与使用

1. 在 Windows 10 或 11 x64 上运行 `TokTakenWin-<版本>-x64-setup.exe`。主窗口使用 Microsoft Edge WebView2 运行时。安装位置为 `%LOCALAPPDATA%\TokTakenWin`，作用范围为当前用户。
2. 安装程序会为已识别的应用安装或接管用量统计钩子。打开「同步与工具 → 应用钩子」可分别安装、更新和卸载。首次使用 Codex 时，在 Codex 的钩子设置里核对四条指向本机 `TokTakenWin.exe` 的命令并逐项信任，然后打开新会话。
3. 客户端会在首次启动时导入本机历史。点击「更新用量」可再次扫描。关闭主窗口后可从系统托盘重新打开，右键托盘图标可退出。偏好设置可以控制静默自启、检查并安装签名更新。收到新的采集事件时，钩子会静默唤醒后台。
4. 需要同步时，使用「登录」在浏览器中授权设备，也可填写设备密钥或导入本机 TokTaken CLI 的设备。「同步与工具」可管理多套服务。旧客户端已有独立的后台上报设置，迁移时请检查其暂停状态。

| 应用 | 实时采集 | 历史来源 |
| --- | --- | --- |
| Codex App、CLI 和 IDE | 四个生命周期事件 | JSONL 和 Zstandard 归档 |
| Antigravity 桌面版和 CLI | PostInvocation、Stop | 各自的会话数据库和步骤详情 |
| Claude Code | PostToolUse、Stop、SubagentStop、SessionEnd | 主会话及子会话记录 |
| OpenCode | 事件插件 | SQLite |
| Pi | 会话扩展 | JSONL |
| OpenClaw | Gateway 插件 | SQLite 和 JSONL |
| DeepSeek Harness | 仅历史记录 | Zstandard 会话文件 |

Antigravity 桌面版和 CLI 共用一组钩子。客户端根据回调路径和会话编号选择对应的数据目录，分别统计两种应用的用量。「同步活动」会显示每次采集及后续同步所涉及的应用和钩子事件。批量导入的历史记录只显示来源应用。

更新 TokTakenWin 时，已加载的钩子命令会在下次触发时调用原路径下的新版程序。首次安装、修改命令或更新宿主已载入的扩展脚本时，请重新加载对应的会话或扩展。OpenClaw 首次安装需要在「应用钩子」单独开启，插件会申请读取会话的权限。

## 项目权限

- 初始状态只在本机统计。登录、导入设备、添加服务均保留默认关闭的项目权限。
- 在「项目管理」选择目标服务，编辑本机别名或生成随机别名。单项授权会包含项目已记录的历史和后续用量。
- 「全部允许」授权全部现有项目。「默认允许全部上传」还会自动授权此后识别到的新项目。已手动撤销的单项权限会保留到下一次明确授权。关闭自动授权保留现有选择，全部撤销同时关闭自动授权。
- 每个服务为项目分配独立的随机编号。项目路径、名称和别名仅在本机使用。无法确定项目归属的记录只参与本地统计。上传字段包括随机项目编号、匿名会话及请求标识、应用、模型、用量、状态与时间信息。
- 更换设备或服务地址会重置对应的项目授权和编号。撤销授权会停止后续发送。服务端已收到的数据由相应服务管理。

用量、权限、发送回执和诊断记录保存在 `usage.sqlite`。设备密钥和本机匿名标识密钥由 Windows DPAPI 加密。卸载时会恢复接管前的钩子配置，保留本机数据库。原有统计钩子可能按原客户端的授权规则运行。

## 命令行

安装目录下的 `ttw.exe` 支持 PowerShell 和脚本。直接运行可打开主窗口，`--help` 显示详细参数。

`ttw index agy` 和 `ttw sync agy` 同时读取 Antigravity 桌面版和 CLI。单独处理时，桌面版使用 `antigravity-app`，CLI 使用 `antigravity-cli`。

```powershell
$ttw = "$env:LOCALAPPDATA\TokTakenWin\ttw.exe"
& $ttw status --offline --json
& $ttw list
& $ttw index all
& $ttw sync codex --since 7d --dry-run
& $ttw projects list
& $ttw doctor
```

| 命令 | 用途 |
| --- | --- |
| `setup`、`init`、`configure` | 登录、安装钩子并导入历史 |
| `login [--api-url URL]` | 浏览器设备授权 |
| `config show`、`config path`、`config set` | 查看设置、数据位置、暂停状态、调试日志及请求超时 |
| `upstream list\|add\|set\|enable\|disable\|remove\|import` | 管理多个服务。使用 `--device-key -` 可从标准输入读取密钥 |
| `install\|update\|uninstall <应用或 all>` | 管理钩子。安装时可用 `--dir` 指定单个应用的配置目录 |
| `index\|sync <应用或 all>` | 本地导入或扫描后同步。支持 `--since`、`--session`、`--data-dir`、`--concurrency 1..16`、`--dry-run` |
| `sync all --upstream default --include-reported` | 重新发送指定服务已授权范围的历史记录 |
| `projects alias <编号> <别名>`、`projects alias <编号> --random` | 设置或生成本机别名 |
| `projects allow\|revoke <编号或 all> [--upstream 名称]` | 修改指定服务的项目权限 |
| `projects allow all --future`、`projects stop-default` | 开启全部授权或停止新项目自动授权 |
| `flush [--upstream 名称] [--max 条数] [--quiet]` | 发送待处理记录 |
| `status [--json] [--offline]` | 查看后台、钩子、队列和服务连接状态 |
| `relay status\|serve\|stop` | 查看、启动或停止常驻后台 |
| `doctor [--repair] [--upstream 名称]` | 检查数据库和队列，按需将仍获授权且格式正确的失败记录重新加入队列 |
| `app settings`、`app autostart true\|false` | 查看设置或切换静默自启 |
| `app check-update`、`app update <版本>` | 检查更新并按确认的版本号安装 |

后台按设备复用 WebSocket 连接，手动同步使用并发 HTTPS 批量请求。两种方式都会核对回执，并在每批发送前重新读取授权状态。

## 构建与发布

在 Windows x64 上安装 Visual Studio C++ 构建工具、Windows SDK、Rust MSVC、Node.js 24 或更高版本和 PowerShell 7。

```powershell
npm ci
npm run installer
```

输出目录为 `src-tauri\target\release`。安装器构建脚本按 SHA-256 验证 NSIS 3.13 工具包。已有 NSIS 时，可在 `npm run build` 之后运行 `./tools/Build-Installer.ps1 -MakeNsis <makensis.exe 路径>`。

在主分支手动运行 GitHub Actions 的 **Windows release**。默认完成构建、签名和验签，勾选发布选项可创建正式 Release。仓库 Secret `TAURI_SIGNING_PRIVATE_KEY` 只传入签名步骤。发布附件包括安装程序、独立签名和 `latest.json`，客户端使用内置公钥验证安装程序。
