<!-- vibeplan-mcp-rules:start -->
## VibePlan Studio 联动规则（进度自动同步 · 多主线隔离 · 平衡额度）
- **进度自动同步，不必主动上报计划**：VibePlan 后台会自动发现并同步 Antigravity / Claude Code / Codex 的会话进度与步骤，**不要**为了“上看板”而调用 `vibeplan_start_plan`。只在这些情况调用 VibePlan 工具：需要人工拍板（`needs_input`）、交最终结论供验收（`reportKind:"review"`）、真实拆了 Sub-Agent 需要登记分工、跨端交接（`vibeplan_bus`），或用户明确要求。
- **先对齐需求再动手（新功能/新任务必做）**：收到新功能或新任务描述后，先用通俗、无技术黑话的语言复述用户想达到的效果；对所有不明确之处**逐项挨个追问确认**（附推荐方案），**全部明确并获确认后**再开始执行。
- **多主线并发互不覆盖**：确需调用 `vibeplan_start_plan` 时填 `sourceClient` 与真实 `master:{name,model}`、`steps[].title` ≤14 字；**不要传 `replaceWorkspace:true`**，MCP 会把计划并入当前会话已自动同步的那条主线，不会另起一条。
- **只显示结论**：进入执行阶段后严禁输出中间思考、寒暄或过程复述，只输出最终结论、改动文件与量化结果。
- **缓存感知调度 + 平衡额度**：拿不准要不要开 Sub-Agent 时查 `vibeplan_state` 返回的 `routing.disp.act`（`solo` 留在主控吃热缓存，`spawn_*` 按难度分级拆子代理）；若 `routing.bal:true`，优先按 `routing.pick` / `routing.peer` 平衡各家剩余额度。
- **真实架构 & 互通**：仅填真实调用的 `org[]` / `steps[].agent`，单主控留空；低 Token 更新进度 `0/15/50/80/100%`（可批合并 `updates[]`，长任务传 `watch:{pid,logPath,total}`）。
<!-- vibeplan-mcp-rules:end -->
