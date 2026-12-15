# VibePlan Studio

**VibePlan Studio** 是一个本地运行的多 AI Coding Agent 协同调度与进度管理中枢。它通过标准 MCP 协议与 REST/CLI 接口，将 **Claude Code**、**Codex App**、**Gemini CLI** 以及 **Ollama / 自研本地 Agent** 的真实执行计划、量化进度、供应商实测配额与跨端通信统一收拢管理。

<p align="center">
  <img src="docs/screenshots/sidebar-preview.png" alt="VibePlan Studio Preview" width="380" />
</p>

## 解决什么痛点

1. **长任务黑盒、过程思考刷屏**
   Agent 执行复杂任务时经常输出大量中间思考，却很难一眼看清整体做到哪一步、后台命令是否卡死。VibePlan 强制只同步**最终结论**与**客观量化进度（`0/15/50/80/100%`）**，并在后台长耗时命令执行期间通过 **0 Token 进程/日志监听**自动统计已完成单元数、耗时与预计剩余时间（ETA）。
2. **多 Agent 并行与返修阶段混乱**
   同时使用多个主控 Agent（如 Claude Code 与 Codex 并行开发/复审），或测试打回需要返修时，任务容易混杂失控。VibePlan 按主控 Agent 严格隔离任务线，返修/进行中阶段自动置顶并保持步骤编号有序，已完成前置阶段自动折叠归档。
3. **各家配额盲用、简单任务浪费高价 Token**
   不知道当前各供应商还剩多少额度，简单任务也直接跑旗舰模型。VibePlan **0 Token** 读取本机真实供应商限额与消耗（OpenAI Codex 官方 `rate_limits` 实返剩余 %、Anthropic / Gemini 实测 5h/1h 用量及 API `ratelimit` 响应头），支持按任务难度分级选用 Sub-Agent 模型，并可一键开启 **「平衡额度」** 自动把后续 Sub-Agent 路由到剩余额度最充足的供应商或本地模型。
4. **不同公司 Agent 之间无法协作**
   Claude、Codex、Gemini 与本地 Ollama 各自孤立运行，无法直接交接与互相复审。内置 **`vibeplan_bus` 跨端通信总线**支持定向发信、未读收件箱、全员广播以及 CLI / HTTP 自动唤醒，让不同厂商的 Agent 可以直接互相派活、复审与回传结论。
5. **外部看板与原会话割裂**
   支持与本地 Claude Code 原会话双向同步（自动剥离 `thinking` 与工具调用噪音，仅同步提问与结论；原会话空闲时可通过 `claude --resume` 在同一上下文续聊，忙碌时自动转入消息总线防冲突）。
6. **未对齐需求直接动手返工**
   开发新功能时直接开写往往导致理解偏差与返工。VibePlan 强制执行**先通俗复述 → 逐项澄清 → 全部明确后再开工**的需求对齐门禁，所有不明确之处逐一确认后再生成计划并调度执行。

---

## 核心功能与特性

- **需求对齐门禁（先对齐再开工）**：收到新功能或新任务描述时，主控 Agent 先用通俗语言复述预期效果，再把不明确点逐项追问确认（附推荐方案），全部明确后才建单执行。
- **真实主控驱动的动态架构**：完全根据主控 Agent 实际调用动态生成组织与分工，无虚构占位角色；支持单主控直属执行及 Sub-Agent 动态开启/关闭（`closeAgents` / `reopenAgents`）。
- **返修分层与版本分叉**：支持条线版本分叉（Fork）、作废与恢复（Restore），以及一键导出完整路线图 Markdown。
- **0 Token 后台任务监听**：支持绑定后台 `pid`、输出日志 `logPath` 与总单元数 `total`，实时计算完成百分比、ETA 并在进程退出时即时提醒，同时记录同名任务历史耗时。
- **供应商实测额度、缓存感知自动调度与平衡路由**：不猜虚假剩余百分比，按供应商真实能力展示实返 % 或实测 Token 消耗；内置基于本机日志 0 Token 自适应标定的 **v4 缓存成本决策器**，自动权衡主控当前上下文重读成本与 Sub-Agent 冷/热前缀成本，返回 `solo`（主控吃热缓存）或 `spawn_*`（降级/本地 Sub-Agent）调度建议；开启「平衡额度」后自动优先调度高余量供应商或本地模型。
- **低 Token 精简 MCP 协议**：将常规多工具 Schema 整合为 5 个精简工具并支持批量合并更新与紧凑返回值，大幅降低 Agent 上下文 Token 占用。
- **三方 + 本地 Agent 通用接入**：除标准 MCP 客户端外，通过 `data/peers.json` 即可接入 Ollama / LM Studio / OpenAI 兼容接口及自定义本地 CLI（支持 `wake: true` 自动唤醒）。

---

## 快速开始

### 0. 直接下载使用（Mac，推荐）

不用装 Node、Rust 或任何命令行工具：

1. 到 [Releases 发布页](https://github.com/z5396120-maker/vibeplan-studio/releases/latest) 下载 `VibePlan-Studio-…-mac-apple-silicon.dmg`（Apple 芯片 M 系列，macOS 13 及以上）。
2. 打开后把「VibePlan Studio」拖进「应用程序」。
3. 第一次打开会被 macOS 拦一下（本 App 没有付费的苹果签名），App 看起来像没反应。两种办法任选：
   - 关掉提示框 →「系统设置 → 隐私与安全性」拉到最底 → 点「仍要打开」→ 输入密码 → 点「打开」；
   - 或在「终端」里运行一行：`xattr -dr com.apple.quarantine "/Applications/VibePlan Studio.app"`，再双击打开。
4. 弹出「接入 AI 编程工具」时点「一键接入」，自动接入本机的 Claude Code / Codex / Antigravity（会先备份原设置）。之后重新打开这些工具即可。以后可从菜单栏 VibePlan 图标 →「接入 AI 编程工具…」重新接入。

端口默认 3456，被占用时自动换一个空闲端口；数据保存在 `~/Library/Application Support/VibePlan Studio`。

### 1. 从源码安装、构建并启动（开发者）

```bash
git clone https://github.com/z5396120-maker/vibeplan-studio.git
cd vibeplan-studio
npm install
npm run build
npm start
```

后端是一个 Rust 程序（`backend/`，需要本机装有 Rust 工具链），`npm start` 会先编译再启动；Node 只用于构建前端界面。服务默认监听 `http://127.0.0.1:3456/`，且只接受看板自身页面和本机命令行/MCP 客户端的请求，其他网页无法调用接口。如需打包为独立 macOS 桌面应用，可运行：

```bash
npm run build:app
open "dist-app/VibePlan Studio.app"
```

---

## 多端 Agent 配置指南

### 1. Claude Code / Codex App / Gemini (Antigravity) 一键接入

```bash
npm run install:mcp
```

脚本会自动检测本机已安装的客户端并安全合并注册 `vibeplan` 标准 stdio MCP（不覆盖原有配置），同时同步量化进度与仅结论规范（[docs/VIBEPLAN_AGENT_RULES.md](docs/VIBEPLAN_AGENT_RULES.md)）：
- **Claude Code**：注册至 `~/.claude.json`（用户级全局可用）并同步 `~/.claude/CLAUDE.md`
- **Codex App**：注册至 `~/.codex/config.toml` 并同步 `~/.codex/AGENTS.md`
- **在侧栏批准操作**：给 Claude Code（`~/.claude/settings.json`）和 Codex（`~/.codex/config.toml`）各加一个 `PermissionRequest` 钩子。它们要你批准时，侧栏书签亮起，可直接点「允许 / 拒绝 / 以后都允许」，原 App 里的提示照常保留、谁先回答算谁的；看板没开时钩子立即让开。Codex 只运行你信任过的钩子：接入时会像 Vibe Island、cmux 一样，按 Codex 自己给出的指纹写入对 VibePlan 这一个钩子的信任（其余钩子仍由你在 Codex 里审核）；Codex 升级后若失效，看板会自动重试，不行就提示你去「设置 → Hooks」点一次
- **Gemini / Antigravity**：合并注册至 `~/.gemini/config/mcp_config.json`

### 2. Cursor / Windsurf / Cline / Continue 等 MCP 客户端

在客户端的 MCP 配置文件中添加标准 stdio 配置（替换为实际克隆路径）：

```json
{
  "mcpServers": {
    "vibeplan": {
      "command": "/path/to/vibeplan-studio/backend/target/release/vibeplan",
      "args": ["mcp"]
    }
  }
}
```

### 3. 本地模型与自研 Agent 接入（Ollama / LM Studio / vLLM / Aider / Python）

- **接入 `vibeplan_bus` 并支持自动唤醒**：复制 [docs/peers.example.json](docs/peers.example.json) 为 `data/peers.json`，配置本地模型 HTTP 端点（`ollama` / `openai` 兼容接口，密钥支持 `${ENV_VAR}`）或自定义 `cli` 命令，也可通过 `POST /api/bus/peers` 动态写入。
- **HTTP REST API / CLI 直连（无需 MCP）**：
  - 同步计划：`POST /api/plans/quick-start`
  - 上报进度：`POST /api/tasks/:id/progress` 或 `./backend/target/release/vibeplan report-task <taskId> --status done --progress 100 --summary "完成"`
  - 跨端发信/收信：`POST /api/bus/send`、`POST /api/bus/inbox`、`GET /api/bus/messages`
  - 额度路由与平衡开关：`GET /api/routing`、`POST /api/quota-balance/toggle`
  - 导出 Markdown：`GET /api/export?format=md`

---

## 精简 5 工具 MCP 清单

- `vibeplan_start_plan`：立项并同步真实主控、动态 Sub-Agent、有序步骤及当前路由建议
- `vibeplan_update`：支持单步或 `updates[]` 批量更新进度、动态追加步骤、汇报、开关 Sub-Agent（`closeAgents` / `reopenAgents`）及绑定 `watch: { pid, logPath, total }`
- `vibeplan_fork_plan`：变更方案时分叉新版本条线
- `vibeplan_state`：获取精简状态、轮询人工回复、查看路由建议或导出 Markdown
- `vibeplan_bus`：跨端消息总线（`send` / `inbox` / `list`，支持 `wake: true` 唤醒目标 CLI 或本地模型）

---

## 运行测试

```bash
npm test
```

先跑 Rust 单元测试，再用 Node 原生测试运行器对编译好的 `vibeplan` 程序执行隔离端到端测试（[tests/e2e-verify.mjs](tests/e2e-verify.mjs)，独立端口 3469），不会影响本机真实数据或外部会话。

## License

[PolyForm Noncommercial 1.0.0](LICENSE)：可以自由查看、修改、转发，个人、学习、研究和公益用途都可以；**不允许商用**，商用请先联系作者授权。

本仓库此前按 MIT 发布的旧版本仍适用 MIT；从本版本起改用上述协议。
