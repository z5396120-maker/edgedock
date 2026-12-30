# EdgeDock

[English](README.md) · **简体中文**

<p align="center">
  <a href="https://github.com/z5396120-maker/edgedock/releases/latest"><img alt="下载 Mac 版" src="https://img.shields.io/github/v/release/z5396120-maker/edgedock?label=%E4%B8%8B%E8%BD%BD%20Mac%20%E7%89%88&logo=apple&color=0a84ff"></a>
  <img alt="macOS 13+ · Apple silicon" src="https://img.shields.io/badge/macOS-13%2B%20%C2%B7%20Apple%20silicon-333">
  <img alt="Works with Claude Code, Codex, Antigravity" src="https://img.shields.io/badge/works%20with-Claude%20Code%20%C2%B7%20Codex%20%C2%B7%20Antigravity-d97757">
  <img alt="MCP server" src="https://img.shields.io/badge/MCP-server-6e56cf">
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-2ea44f"></a>
</p>

## 轻松做 Agents 的领导

EdgeDock 是 Mac 上的**多线程 AI 编程控制台**。Claude Code、Codex、Antigravity 同时开工，你在屏幕边的一条侧栏里看住全部、拍板、派活、验收。

<p align="center">
  <img src="docs/media/zh/overview.webp" alt="依次看书签、查看额度、打开会话" width="640" />
</p>

AI 开到三个、五个以后，慢的往往不是它们，是你在窗口之间来回找：谁做完了、谁停下来等你、谁和谁在改同一个项目。EdgeDock 把这些收到一处，让你专心做决定。

- **它不是又一个写代码的 AI**，也不替换你的工具。你照常用原来的 App，EdgeDock 自己找到这些会话。
- **适合**：同时开着好几个 AI 编程会话，或者几家 AI 一起用的人。

[下载 Mac 版](#下载使用mac) · 装之前可以先看[它会改哪些设置](#一键接入改了什么)和[怎么恢复](#不想用了怎么恢复) · 用过了？[来提意见](#用着不顺手来说一声)

<p align="center">
  <img src="docs/media/zh/01-rail.png" alt="EdgeDock 侧栏停在屏幕右边，旁边是代码编辑器" width="900" />
</p>

## 做领导，就四件事

### 1. 看得全：谁在做什么，扫一眼就知道

| | |
|---|---|
| **每个会话一个书签**：自动找到 Claude Code、Codex、Antigravity 的会话，显示做到第几步、此刻在做什么、是不是在等你。 | <img src="docs/media/zh/02-bookmark.png" width="420" /> |
| **各家额度一目了然**：OpenAI、Google、Anthropic 的 5 小时和 7 天额度，直接读各工具自己的数据，带重置时间。 | <img src="docs/media/zh/07-quota.png" width="420" /> |

- **同一个项目，合成一组**：几个会话在同一个文件夹里干活时，会收进同一个书签，用一排头像显示各自的状态。点哪个头像，就跟哪个会话聊。
- **滑过就切换**：打开一个会话后，鼠标停到另一个书签上，详情就切过去；点一下别的软件或桌面，自动收起。
- **自己来，自己走**：新会话自动出现；在原 App 里归档或删除后，侧栏上也随之消失。
- **不用时让开**：鼠标离开后侧栏缩进屏幕边，每个会话只留一条状态颜色的细条，有会话在等你时会慢慢闪。可以在菜单栏 EdgeDock 图标里关掉「不用时缩进屏幕边」。

### 2. 只拍板：需要你的时候才找你

| | |
|---|---|
| **批准操作**：Claude Code 或 Codex 要运行命令、改文件时，直接在侧栏点「允许 / 拒绝」（Claude 还有它自己的「以后都允许」）。原 App 里的提示照常保留，谁先回答算谁的。 | <img src="docs/media/zh/04-approval.png" width="420" /> |
| **回答问题**：会话问你的选择题，会变成一张带选项的卡片，就地选。 | <img src="docs/media/zh/05-question.png" width="420" /> |

Claude 做完一轮并附带「下一步」建议时，输入框会用灰字显示，按 Tab 填入，改好再发，不额外花额度。

<p align="center"><img src="docs/media/zh/approve.webp" alt="Codex 会话请求运行命令，在侧栏里点允许" width="640" /></p>

### 3. 带队伍：让几家 AI 一起做一个任务

跟正在做事的会话说一句「把 Codex 拉进来一起做」，它就成了**主会话**，由它拉人、派活、管权限。也可以在侧栏里点「拉人协作」。

- **跨厂商组队**：成员可以是 Codex、Claude 或 Antigravity，各有自己的会话，你随时可以点开单独聊。
- **三种做法**：分工合作、各干各的，或者同一道题各做一遍再讨论出最好的结果。
- **互不覆盖**：项目用 Git 管理时，每个成员在自己的一份副本里改，合并什么由主会话和你决定。没用 Git 的项目，大家改的是同一个文件夹，会先互相说明要动哪些文件。
- **权限不越级**：成员的权限不会超过主会话。Claude 和 Codex 成员的普通请求先由主会话处理；删除、发布、动到项目外的文件这类请求，仍然交给你。

### 4. 验得了收：做完了什么，一看就清楚

| | |
|---|---|
| **小结和下一步**：一轮做完后，显示它的小结和建议的下一步。 | <img src="docs/media/zh/06-next-step.png" width="420" /> |
| **会话面板**：步骤清单、带格式的对话、当前动作（如「正在运行：npm test」），还能直接给真实会话发消息。打开先看最近三轮。 | <img src="docs/media/zh/03-session.png" width="420" /> |

- **成果一点就开**：对话里的网址和文件路径可以直接点开；右键可以复制完整路径，或在访达中显示。

界面有中文和英文，自动跟随 Mac 的系统语言。*所有截图和视频用的都是虚构的演示数据。*

## 下载使用（Mac）

> **装之前先知道**
> - **第一次打开会被 macOS 拦一下**：这个 App 没有付费的苹果签名，按[下载使用](#下载使用mac)第 3 步放行就行。
> - **「一键接入」会改 AI 工具的设置**：给 Claude Code、Codex、Antigravity 登记 EdgeDock，加一个批准钩子和一小段协作规则。具体改了哪几个文件见[这里](#一键接入改了什么)。改之前先把原文件备份成 `原文件名.edgedock.bak`。
> - **数据只在你这台 Mac 上**：看板只开在本机 `127.0.0.1`，不上传任何东西，数据在 `~/Library/Application Support/EdgeDock`。
> - **它叫起的 AI 用自己的身份运行**：AI 要系统权限时，弹窗上写的是那个工具的名字，EdgeDock 自己的权限不会转给它。EdgeDock 会要求它们只在项目里找东西；对 Claude，还会直接拦下常见的「搜索整个个人文件夹」命令。
> - **随时可以撤销**：见[不想用了怎么恢复](#不想用了怎么恢复)。

不用装 Node、Rust，也不用打开终端。

1. 到 [Releases 发布页](https://github.com/z5396120-maker/edgedock/releases/latest) 下载 `EdgeDock-…-mac-apple-silicon.dmg`（Apple 芯片，macOS 13 及以上）。
2. 打开后把「EdgeDock」拖进「应用程序」。
3. 第一次打开会被 macOS 拦一下（本 App 没有付费的苹果签名），看起来像没反应。两种办法任选：
   - 关掉提示框 →「系统设置 → 隐私与安全性」拉到最底 → 点「仍要打开」→ 输入密码 → 点「打开」；
   - 或在「终端」里运行一行：`xattr -dr com.apple.quarantine "/Applications/EdgeDock.app"`，再双击打开。
4. 弹出「把看板接入你的 AI 编程工具？」时点「一键接入」。它会找到这台 Mac 上的 Claude Code、Codex、Antigravity，改动前先备份原设置。之后重开这些工具（或新开一个会话），它们就会出现在侧栏上。以后随时可以从菜单栏 EdgeDock 图标 →「接入 AI 编程工具…」重新接入。

看板运行在 `http://127.0.0.1:3456/`（被占用时自动换一个空闲端口），只接受它自己的页面和本机工具的请求。数据保存在 `~/Library/Application Support/EdgeDock`。

装好后第一次打开，EdgeDock 会先说明要用哪些权限（「文稿」「桌面」「下载」文件夹、麦克风、语音识别）和各自的用途，再一次申请完。用不到的可以不允许。因为没有苹果的付费签名，每次更新后 macOS 会要求重新确认。之后可以从菜单里的「权限说明与申请…」再打开。

有新版本时，菜单栏图标上会出现一个小圆点，点开菜单可以去下载，也可以跳过这个版本。EdgeDock 每天最多向 GitHub 查一次最新版本号，不发送你的任何信息，也不会自动下载；可以在菜单里关掉「有新版本时提醒」。

### 「一键接入」改了什么

- **Claude Code**：在 `~/.claude.json` 登记 `edgedock` MCP 服务；在 `~/.claude/settings.json` 加一个状态栏（用来读官方额度）和一个 `PermissionRequest` 钩子；在 `~/.claude/CLAUDE.md` 加一小段协作规则。
- **Codex**：在 `~/.codex/config.toml` 登记 MCP 服务和 `PermissionRequest` 钩子，在 `~/.codex/AGENTS.md` 加协作规则。Codex 只运行你信任过的钩子。EdgeDock 会像 Codex 的 `/hooks` 界面那样，用 Codex 自己给出的钩子指纹，信任 EdgeDock 自己这一个钩子，你其他的钩子仍由你在 Codex 里审核。Codex 升级后如果又要确认，看板会自动修好；修不好就提醒你一次去哪里点。
- **Antigravity**：在 `~/.gemini/config/mcp_config.json` 登记 MCP 服务，在 `~/.gemini/GEMINI.md` 加协作规则。

你自己的状态栏、钩子和其他服务都会保留。看板没开时，钩子立即让开，各 App 照常自己问你。

### 不想用了怎么恢复

钩子、状态栏和 MCP 服务都指向 App 里的程序，所以先清设置，再删 App。

1. 打开上面列的那几个文件，删掉名字带 `edgedock` 的那几项、`# >>> edgedock` 到 `# <<< edgedock` 之间的内容，以及 `<!-- edgedock-mcp-rules:start -->` 到 `<!-- edgedock-mcp-rules:end -->` 之间的规则。
   - 也可以用备份 `原文件名.edgedock.bak` 整个换回去。备份是第一次接入前的样子，之后你自己对这个文件的改动会一起丢掉。
2. 退出 EdgeDock，把它从「应用程序」拖进废纸篓。
3. 删掉数据：`~/Library/Application Support/EdgeDock`。

只是暂时不用的话，退出 EdgeDock 就行：看板没开时，钩子立即让开，各 App 照常自己问你。

## 用着不顺手？来说一声

EdgeDock 还很新，接下来先改什么，看大家的意见。**[点这里留言](https://github.com/z5396120-maker/edgedock/issues/new)**，写一两句就行，中文英文都可以。比如：

- 你平时同时开几个会话？最烦的是什么？
- 哪里不好用、看不懂，或者出错了？能带上 EdgeDock 和 macOS 的版本号更好。
- 你还希望它能做什么？

留言需要 GitHub 账号，而且是公开的。截图里如果有私人代码或项目名，请先遮一下。

## 从源码构建

```bash
git clone https://github.com/z5396120-maker/edgedock.git
cd edgedock
npm install
npm run build
npm start            # 先编译 Rust 后台，再启动看板
npm run build:app    # 打包 Mac App：dist-app/EdgeDock.app
npm test             # Rust 单元测试 + 独立端口上的端到端测试
```

后台是一个 Rust 程序（`backend/`），Node 只用来构建页面。

## 给 AI 和其他工具用

EdgeDock 同时是一个 MCP 服务，只有 7 个精简工具。AI 可以用它组队、互相派活、上报计划和进度，或者查哪家额度还多：

- `edgedock_team`：拉其他 AI 进来组队，派活、处理成员的请求、收尾
- `edgedock_crew`：看同一项目里还有谁在干活，说明自己的角色，把事情交给对方
- `edgedock_start_plan`：建一个计划，含真实步骤和子代理
- `edgedock_update`：更新进度、追加步骤、汇报结论（`updates[]` 批量；`watch: { pid, logPath, total }` 零 Token 跟踪长命令）
- `edgedock_fork_plan`：方案变了就分出一个新版本
- `edgedock_state`：看板状态、等待 AI 处理的回复、调度建议
- `edgedock_bus`：Claude、Codex、Antigravity 和本地模型之间互发消息（Ollama、LM Studio、任意命令行工具，见 [docs/peers.example.json](docs/peers.example.json)）

任何 MCP 客户端（Cursor、Windsurf、Cline…）都能接：

```json
{ "mcpServers": { "edgedock": { "command": "/Applications/EdgeDock.app/Contents/MacOS/edgedock", "args": ["mcp"] } } }
```

另有 HTTP 接口（`POST /api/plans/quick-start`、`POST /api/tasks/:id/progress`、`/api/bus/*`、`GET /api/export?format=md`）和命令行（`edgedock report-task …`）。

## 许可协议

[MIT](LICENSE)：完全开源。可以自由使用、修改、转发，包括商用，只需保留版权声明。
