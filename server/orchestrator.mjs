import { uid, nowIso } from './store.mjs';
import { createSeedState } from './seed.mjs';
import { recordTaskDuration } from './task-watcher.mjs';
import { recommendSubAgentRouting } from './model-router.mjs';
import { forwardChatToClaudeSession } from './session-sync.mjs';
import { sendBusMessage } from './agent-bus.mjs';

const AVATAR_COLORS = ['#3b82f6', '#06b6d4', '#10b981', '#f59e0b', '#ec4899', '#6366f1'];

const TIER_DEFAULT_MODEL = {
  flagship: 'Claude Opus 4.6',
  balanced: 'Claude Sonnet 4.6',
  fast: 'Gemini 3 Flash',
};

function pickAgentForTier(state, preferredTier) {
  const subs = state.agents.filter((a) => a.role === 'sub');
  const match = subs.find((a) => a.tier === preferredTier && a.status === 'idle')
    || subs.find((a) => a.tier === preferredTier)
    || subs[0];
  return match || state.agents[0];
}

export function captureProviderRateLimitHeaders(store, modelName, headers) {
  if (!store || !modelName || !headers) return false;
  const getH = (name) => (typeof headers.get === 'function' ? headers.get(name) : headers[name]);
  const remRaw =
    getH('anthropic-ratelimit-tokens-remaining') ?? getH('x-ratelimit-remaining-tokens');
  const limitRaw =
    getH('anthropic-ratelimit-tokens-limit') ?? getH('x-ratelimit-limit-tokens');
  const resetRaw =
    getH('anthropic-ratelimit-tokens-reset') ?? getH('x-ratelimit-reset-tokens');

  const rem = Number(remRaw);
  const limit = Number(limitRaw);
  if (!Number.isFinite(rem) || !Number.isFinite(limit) || limit <= 0) return false;

  const remainingPct = Math.max(0, Math.min(100, Math.round((rem / limit) * 100)));
  const state = store.getState();
  state.modelQuotas = state.modelQuotas || [];
  const nextEntry = {
    model: modelName,
    provider: 'API 供应商实返',
    quotaKind: 'provider',
    remainingPct,
    remainingLabel: `${Math.round(rem / 1000)}K / ${Math.round(limit / 1000)}K tok`,
    resetLabel: resetRaw ? String(resetRaw) : '按供应商窗口重置',
    usageLastHourTokens: 0,
    usageLastHourCalls: 0,
    hourlyBuckets: [0, 0, 0, 0, 0, 0],
    source: 'provider-header',
  };

  const idx = state.modelQuotas.findIndex((q) => q.model === modelName);
  if (idx >= 0) {
    state.modelQuotas[idx] = {
      ...state.modelQuotas[idx],
      ...nextEntry,
      usageLastHourTokens: state.modelQuotas[idx].usageLastHourTokens || 0,
      usageLastHourCalls: state.modelQuotas[idx].usageLastHourCalls || 0,
      hourlyBuckets: state.modelQuotas[idx].hourlyBuckets || nextEntry.hourlyBuckets,
    };
  } else {
    state.modelQuotas.unshift(nextEntry);
  }
  return true;
}

async function generatePlanViaLLM(llmConfig, prompt, agents, store) {
  const endpoint = `${llmConfig.baseUrl.replace(/\/+$/, '')}/chat/completions`;
  const subList = agents
    .filter((a) => a.role === 'sub')
    .map((a) => `${a.name}(${a.title}, tier=${a.tier}, model=${a.model})`)
    .join('; ');

  const systemPrompt = `你是主控架构师 Agent。请把用户的产品需求拆解为一个大计划(Epic)、一条初始执行条线(Track)以及 3-4 个小计划(Tasks)。
可用 Sub-Agent: ${subList}
请严格返回纯 JSON（不要 markdown 代码块），格式如下：
{
  "epicTitle": "简短大计划标题",
  "epicGoal": "一句话目标",
  "trackTitle": "方案 v1：...",
  "trackDescription": "技术路线说明",
  "tasks": [
    { "title": "小计划标题", "detail": "具体交付内容", "tier": "flagship|balanced|fast" }
  ]
}`;

  const modelName = llmConfig.models?.flagship || 'gpt-4o';
  const res = await fetch(endpoint, {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${llmConfig.apiKey}`,
    },
    body: JSON.stringify({
      model: modelName,
      temperature: 0.3,
      messages: [
        { role: 'system', content: systemPrompt },
        { role: 'user', content: prompt },
      ],
    }),
  });

  if (!res.ok) {
    throw new Error(`LLM HTTP ${res.status}`);
  }
  captureProviderRateLimitHeaders(store, modelName, res.headers);
  const data = await res.json();
  const content = data?.choices?.[0]?.message?.content?.trim() || '';
  const cleaned = content.replace(/^```json\s*/i, '').replace(/```$/i, '').trim();
  return JSON.parse(cleaned);
}

function buildLocalFeaturePlan(prompt) {
  const shortTitle = prompt.trim().slice(0, 26) + (prompt.trim().length > 26 ? '…' : '');
  return {
    epicTitle: shortTitle || '新功能模块规划',
    epicGoal: `围绕「${prompt.trim()}」完成设计、前后端联调与自动化验证`,
    trackTitle: `方案 v1：${shortTitle} 标准实现路线`,
    trackDescription: `主控 Atlas 基于需求「${prompt.trim()}」拆解的初始执行条线，按架构设计 → 核心实现 → 前端集成 → 回归验证推进。`,
    tasks: [
      {
        title: '核心数据模型与接口契约设计',
        detail: `梳理「${shortTitle}」的实体关系、边界条件与 API Schema`,
        tier: 'balanced',
      },
      {
        title: '服务端核心逻辑与状态流转实现',
        detail: '完成业务服务层编码、异常兜底与关键日志埋点',
        tier: 'balanced',
      },
      {
        title: '交互界面联调与状态反馈接入',
        detail: '接入接口数据、加载态/错误态提示与响应式布局',
        tier: 'balanced',
      },
      {
        title: '边界用例测试与文档更新',
        detail: '补充单元/冒烟测试并更新接口说明文档',
        tier: 'fast',
      },
    ],
  };
}

export async function createFeaturePlan(store, { prompt, milestoneId, autoSpawnSubAgent }) {
  const state = store.getState();
  const cleanPrompt = (prompt || '').trim();
  if (!cleanPrompt) {
    throw new Error('请输入功能需求描述');
  }

  const targetMilestone =
    state.milestones.find((m) => m.id === milestoneId) || state.milestones[0];
  const master = state.agents.find((a) => a.role === 'master') || state.agents[0];

  let spawnedAgent = null;
  if (autoSpawnSubAgent) {
    const idx = state.agents.length + 1;
    const names = ['Vega', 'Orion', 'Koda', 'Lyra', 'Zed', 'Echo'];
    const name = names[(idx - 1) % names.length] + (idx > names.length ? `-${idx}` : '');
    const model = state.llmConfig?.models?.balanced || TIER_DEFAULT_MODEL.balanced;
    spawnedAgent = {
      id: uid('agent'),
      name,
      role: 'sub',
      title: '专项功能执行体',
      model,
      tier: 'balanced',
      status: 'working',
      avatarColor: AVATAR_COLORS[idx % AVATAR_COLORS.length],
      createdAt: nowIso(),
    };
    state.agents.push(spawnedAgent);
  }

  let planData;
  let usedLLM = false;
  if (state.llmConfig?.enabled && state.llmConfig?.apiKey) {
    try {
      planData = await generatePlanViaLLM(state.llmConfig, cleanPrompt, state.agents, store);
      usedLLM = true;
    } catch {
      planData = buildLocalFeaturePlan(cleanPrompt);
    }
  } else {
    planData = buildLocalFeaturePlan(cleanPrompt);
  }

  const epicCountInMs = state.epics.filter((e) => e.milestoneId === targetMilestone.id).length;
  const epicId = uid('epic');
  const epicCode = `E${targetMilestone.order}.${epicCountInMs + 1}`;
  const newEpic = {
    id: epicId,
    milestoneId: targetMilestone.id,
    code: epicCode,
    title: planData.epicTitle,
    goal: planData.epicGoal,
    ownerAgentId: master.id,
    order: epicCountInMs + 1,
  };
  state.epics.push(newEpic);

  const trackId = uid('track');
  const trackCode = `T${state.tracks.filter((t) => t.version === 1).length + 1}`;
  const now = nowIso();
  const newTrack = {
    id: trackId,
    epicId,
    code: trackCode,
    title: planData.trackTitle,
    description: planData.trackDescription,
    version: 1,
    lineageId: uid('lineage'),
    status: 'running',
    modifiedBy: `${master.name} (主控)`,
    createdAt: now,
    updatedAt: now,
    logs: [
      {
        id: uid('log'),
        timestamp: now,
        agentId: master.id,
        type: 'supervisor',
        message: `${master.name} (${master.model}) ${usedLLM ? '通过大模型' : '已完成'}需求拆解，生成大计划 ${epicCode} 与执行条线 v1，共分配 ${(planData.tasks || []).length} 个小计划。`,
      },
    ],
  };

  if (spawnedAgent) {
    newTrack.logs.push({
      id: uid('log'),
      timestamp: now,
      agentId: master.id,
      type: 'info',
      message: `主控已派生新 Sub-Agent「${spawnedAgent.name} (${spawnedAgent.model})」加入本条线协同执行。`,
    });
  }

  state.tracks.push(newTrack);

  const rawTasks = Array.isArray(planData.tasks) && planData.tasks.length > 0
    ? planData.tasks
    : buildLocalFeaturePlan(cleanPrompt).tasks;

  rawTasks.forEach((t, idx) => {
    const tier = ['flagship', 'balanced', 'fast'].includes(t.tier) ? t.tier : 'balanced';
    const assignee = idx === 0 && spawnedAgent
      ? spawnedAgent
      : pickAgentForTier(state, tier);

    state.tasks.push({
      id: uid('task'),
      trackId,
      title: t.title || `子任务 ${idx + 1}`,
      detail: t.detail || '',
      assignedAgentId: assignee.id,
      status: idx === 0 ? 'running' : 'todo',
      progress: idx === 0 ? 15 : 0,
      order: idx + 1,
    });
  });

  store.pushMasterMessage({
    role: 'master',
    kind: 'brief',
    relatedTrackId: trackId,
    content: `已拆解新需求「${newEpic.title}」（${epicCode} · ${trackCode} v1），共 ${rawTasks.length} 步，已分派给对应 Sub-Agent 开始执行。`,
  });

  store.consumeModelQuota(master.model, 2);
  store.syncAgentStatuses();
  store.broadcastState();
  return { epic: newEpic, track: newTrack, usedLLM };
}

export function spawnAgent(
  store,
  { name, title, model, tier, departmentId, reportsToAgentId }
) {
  const state = store.getState();
  const cleanName = (name || '').trim();
  if (!cleanName) throw new Error('请输入 Agent 名称');
  const validTier = ['flagship', 'balanced', 'fast'].includes(tier) ? tier : 'balanced';
  const master = state.agents.find((a) => a.role === 'master') || state.agents[0];
  const dept = state.departments?.find((d) => d.id === departmentId);
  const agent = {
    id: uid('agent'),
    name: cleanName,
    role: 'sub',
    title: (title || '专项 Sub-Agent').trim(),
    model: (model || TIER_DEFAULT_MODEL[validTier]).trim(),
    tier: validTier,
    status: 'idle',
    avatarColor: dept?.color || AVATAR_COLORS[state.agents.length % AVATAR_COLORS.length],
    departmentId: departmentId || undefined,
    reportsToAgentId: reportsToAgentId || master?.id,
    createdAt: nowIso(),
  };
  state.agents.push(agent);
  store.broadcastState();
  return agent;
}

export function forkTrack(store, trackId, { title, description, changeReason, tasks, modifiedBy }) {
  const state = store.getState();
  const oldTrack = state.tracks.find((t) => t.id === trackId);
  if (!oldTrack) throw new Error('未找到目标计划条线');

  const master = state.agents.find((a) => a.role === 'master') || state.agents[0];
  const actor = modifiedBy || `${master.name} (主控 · ${master.model})`;
  const now = nowIso();

  // Compute max version across the entire lineage so restore/fork never collides
  const sameLineage = state.tracks.filter((t) => t.lineageId === oldTrack.lineageId);
  const maxVersion = Math.max(...sameLineage.map((t) => t.version), oldTrack.version);
  const nextVersion = maxVersion + 1;

  const newTrackId = uid('track');
  const oldTasks = state.tasks.filter((t) => t.trackId === oldTrack.id);

  // Mark old track superseded and freeze unfinished tasks
  oldTrack.status = 'superseded';
  oldTrack.supersededAt = now;
  oldTrack.supersededByTrackId = newTrackId;
  oldTrack.updatedAt = now;
  oldTrack.pendingPrompt = undefined;
  oldTrack.logs.push({
    id: uid('log'),
    timestamp: now,
    agentId: master.id,
    type: 'fork',
    message: `条线已作废并分叉为 v${nextVersion}。原因：${changeReason || '计划调整'}`,
  });

  for (const ot of oldTasks) {
    if (ot.status !== 'done') {
      ot.status = 'cancelled';
      ot.outputSummary = ot.outputSummary || `随 v${oldTrack.version} 条线作废而终止`;
    }
  }

  const incomingTasks = Array.isArray(tasks) && tasks.length > 0
    ? tasks
    : oldTasks.map((ot) => ({
        title: ot.title,
        detail: ot.detail,
        assignedAgentId: ot.assignedAgentId,
      }));

  const newTrack = {
    id: newTrackId,
    epicId: oldTrack.epicId,
    code: oldTrack.code,
    title: (title || `${oldTrack.title} (v${nextVersion})`).trim(),
    description: (description ?? oldTrack.description).trim(),
    version: nextVersion,
    lineageId: oldTrack.lineageId,
    status: 'running',
    supersedesTrackId: oldTrack.id,
    changeReason: (changeReason || '根据最新进展调整实施路径').trim(),
    modifiedBy: actor,
    createdAt: now,
    updatedAt: now,
    logs: [
      {
        id: uid('log'),
        timestamp: now,
        agentId: master.id,
        type: 'fork',
        message: `从 v${oldTrack.version} 分叉创建新条线 v${nextVersion}。变更原因：${changeReason || '计划调整'}`,
      },
    ],
  };
  state.tracks.push(newTrack);

  incomingTasks.forEach((nt, idx) => {
    const assignee = state.agents.find((a) => a.id === nt.assignedAgentId)
      || pickAgentForTier(state, 'balanced');
    state.tasks.push({
      id: uid('task'),
      trackId: newTrackId,
      title: (nt.title || `步骤 ${idx + 1}`).trim(),
      detail: (nt.detail || '').trim(),
      assignedAgentId: assignee.id,
      status: idx === 0 ? 'running' : 'todo',
      progress: idx === 0 ? 10 : 0,
      order: idx + 1,
    });
  });

  // Compute structured task diff for changelog
  const oldTitleSet = new Set(oldTasks.map((t) => t.title.trim()));
  const newTitleSet = new Set(incomingTasks.map((t) => (t.title || '').trim()));
  const keptTasks = [...newTitleSet].filter((t) => oldTitleSet.has(t));
  const addedTasks = [...newTitleSet].filter((t) => !oldTitleSet.has(t));
  const removedTasks = [...oldTitleSet].filter((t) => !newTitleSet.has(t));

  state.revisions.unshift({
    id: uid('rev'),
    timestamp: now,
    epicId: oldTrack.epicId,
    oldTrackId: oldTrack.id,
    newTrackId: newTrack.id,
    oldVersion: oldTrack.version,
    newVersion: nextVersion,
    reason: newTrack.changeReason,
    actor,
    addedTasks,
    removedTasks,
    keptTasks,
  });

  store.resolveTrackNotifications(oldTrack.id);
  store.pushNotification({
    trackId: newTrack.id,
    agentId: master.id,
    kind: 'plan_forked',
    title: `${master.name} 汇报：${newTrack.code} 已分叉为 v${nextVersion}`,
    message: `旧条线 v${oldTrack.version} 已作废归档，新条线「${newTrack.title}」已开始执行。`,
  });
  store.pushMasterMessage({
    role: 'master',
    kind: 'fork',
    relatedTrackId: newTrack.id,
    content: `我已将 ${newTrack.code} 从 v${oldTrack.version} 分叉为 v${nextVersion}（「${newTrack.title}」），旧条线已作废保留。变更原因：${newTrack.changeReason}`,
  });

  store.syncAgentStatuses();
  store.broadcastState();
  return newTrack;
}

export function restoreTrack(store, supersededTrackId) {
  const state = store.getState();
  const target = state.tracks.find((t) => t.id === supersededTrackId);
  if (!target) throw new Error('未找到要恢复的历史条线');

  // Find currently active (non-superseded) track in the same lineage, if any
  const activeInLineage = state.tracks.find(
    (t) => t.lineageId === target.lineageId && t.status !== 'superseded'
  );
  const baseToSupersede = activeInLineage || target;
  const targetTasks = state.tasks
    .filter((t) => t.trackId === target.id)
    .sort((a, b) => a.order - b.order);

  const cleanTitle = target.title.replace(/\s*\(已恢复自 v\d+\)$/, '');
  return forkTrack(store, baseToSupersede.id, {
    title: `${cleanTitle} (已恢复自 v${target.version})`,
    description: target.description,
    changeReason: `人工决策：从历史作废条线 v${target.version} 恢复方案并重新激活执行。`,
    modifiedBy: '人工恢复操作',
    tasks: targetTasks.map((t) => ({
      title: t.title,
      detail: t.detail,
      assignedAgentId: t.assignedAgentId,
    })),
  });
}

export function respondToTrack(store, trackId, { action, message, selectedOption }) {
  const state = store.getState();
  const track = state.tracks.find((t) => t.id === trackId);
  if (!track) throw new Error('未找到计划条线');

  const master = state.agents.find((a) => a.role === 'master') || state.agents[0];
  const now = nowIso();
  const trackTasks = state.tasks
    .filter((t) => t.trackId === track.id)
    .sort((a, b) => a.order - b.order);

  if (action === 'reply') {
    const decisionText = [selectedOption, message].filter(Boolean).join(' — ') || '已确认继续执行';
    track.logs.push({
      id: uid('log'),
      timestamp: now,
      agentId: master.id,
      type: 'decision',
      message: `人工反馈已确认：「${decisionText}」。主控已通知相关 Sub-Agent 恢复执行。`,
    });
    track.pendingPrompt = undefined;
    track.status = 'running';
    track.updatedAt = now;

    const blockedTask = trackTasks.find((t) => t.status === 'blocked');
    if (blockedTask) {
      blockedTask.status = 'running';
      blockedTask.progress = Math.max(blockedTask.progress, 50);
    } else {
      const nextTodo = trackTasks.find((t) => t.status === 'todo');
      if (nextTodo) {
        nextTodo.status = 'running';
        nextTodo.progress = 10;
      }
    }
    store.resolveTrackNotifications(track.id);
  } else if (action === 'approve') {
    track.status = 'done';
    track.pendingPrompt = undefined;
    track.updatedAt = now;
    for (const t of trackTasks) {
      if (t.status !== 'cancelled') {
        t.status = 'done';
        t.progress = 100;
      }
    }
    track.logs.push({
      id: uid('log'),
      timestamp: now,
      agentId: master.id,
      type: 'decision',
      message: `人工验收通过！${message ? `备注：${message}` : '本条线已归档为已完成。'}`,
    });
    store.resolveTrackNotifications(track.id);
  } else if (action === 'reject') {
    track.status = 'running';
    track.pendingPrompt = undefined;
    track.updatedAt = now;
    const lastTask = trackTasks[trackTasks.length - 1];
    if (lastTask) {
      lastTask.status = 'running';
      lastTask.progress = 70;
    }
    track.logs.push({
      id: uid('log'),
      timestamp: now,
      agentId: master.id,
      type: 'warning',
      message: `验收打回修改：${message || '请补充边界测试与交互细节后重新提交。'}`,
    });
    store.resolveTrackNotifications(track.id);
  } else {
    throw new Error(`未知操作: ${action}`);
  }

  store.syncAgentStatuses();
  store.broadcastState();
  return track;
}

export function stepSimulation(store) {
  const state = store.getState();
  const master = state.agents.find((a) => a.role === 'master') || state.agents[0];
  const runningTracks = state.tracks.filter((t) => t.status === 'running');
  const now = nowIso();
  let changed = false;

  for (const track of runningTracks) {
    const tasks = state.tasks
      .filter((t) => t.trackId === track.id)
      .sort((a, b) => a.order - b.order);

    let activeTask = tasks.find((t) => t.status === 'running');
    if (!activeTask) {
      activeTask = tasks.find((t) => t.status === 'todo');
      if (activeTask) {
        activeTask.status = 'running';
        activeTask.progress = 15;
        changed = true;
      }
    }

    if (!activeTask) continue;

    const prevProgress = activeTask.progress;
    activeTask.progress = Math.min(100, activeTask.progress + 30);
    track.updatedAt = now;
    changed = true;

    const agent = state.agents.find((a) => a.id === activeTask.assignedAgentId);
    if (agent) {
      store.consumeModelQuota(agent.model, 1);
    }

    // Trigger an interactive human decision once on the middle task if not yet prompted
    const alreadyPrompted = track.logs.some((l) => l.type === 'decision');
    if (
      !alreadyPrompted &&
      activeTask.order === 2 &&
      prevProgress < 60 &&
      activeTask.progress >= 60
    ) {
      activeTask.status = 'blocked';
      track.status = 'needs_input';
      track.pendingPrompt = {
        id: uid('prompt'),
        agentId: master.id,
        kind: 'decision',
        title: `${activeTask.title} 需要确认实现细节`,
        message: `我已复核 ${agent?.name || 'Sub-Agent'} 在「${activeTask.title}」遇到的方案分支，请拍板：`,
        options: [
          '方案 A：优先保证低延迟与代码简洁度',
          '方案 B：增加严格校验与降级兜底策略',
        ],
        createdAt: now,
      };
      track.logs.push({
        id: uid('log'),
        timestamp: now,
        agentId: master.id,
        type: 'warning',
        message: `${master.name} 汇总上报：${track.pendingPrompt.title}`,
      });
      store.pushNotification({
        trackId: track.id,
        taskId: activeTask.id,
        agentId: master.id,
        kind: 'needs_input',
        title: `${master.name} 汇报：${track.code} 需要你拍板`,
        message: `${track.title} · ${activeTask.title}`,
      });
      store.pushMasterMessage({
        role: 'master',
        kind: 'decision',
        relatedTrackId: track.id,
        resolved: false,
        content: `【需要拍板 · ${track.code} ${track.title}】${track.pendingPrompt.message}`,
        options: track.pendingPrompt.options,
      });
      continue;
    }

    if (activeTask.progress >= 100) {
      activeTask.status = 'done';
      activeTask.outputSummary = activeTask.outputSummary || `由 ${agent?.name || 'Agent'} (${agent?.model || ''}) 完成交付`;
      track.logs.push({
        id: uid('log'),
        timestamp: now,
        agentId: agent?.id || master.id,
        type: 'info',
        message: `小计划「${activeTask.title}」已完成（执行者：${agent?.name || 'Agent'} · ${agent?.model || ''}）。`,
      });

      const nextTodo = tasks.find((t) => t.status === 'todo');
      if (nextTodo) {
        nextTodo.status = 'running';
        nextTodo.progress = 15;
        track.logs.push({
          id: uid('log'),
          timestamp: now,
          agentId: master.id,
          type: 'supervisor',
          message: `主控 ${master.name} 调度下一步：「${nextTodo.title}」已开始执行。`,
        });
      } else if (tasks.every((t) => t.status === 'done' || t.status === 'cancelled')) {
        track.status = 'review_ready';
        track.pendingPrompt = {
          id: uid('prompt'),
          agentId: master.id,
          kind: 'review',
          title: '全部小计划已完成，等待人类验收',
          message: `条线「${track.title}」所有子任务均已交付，请审查产出并确认验收。`,
          createdAt: now,
        };
        track.logs.push({
          id: uid('log'),
          timestamp: now,
          agentId: master.id,
          type: 'supervisor',
          message: `主控 ${master.name} 汇总确认：本条线所有子任务已完成，已弹出验收提示等待人类确认。`,
        });
        store.pushNotification({
          trackId: track.id,
          agentId: master.id,
          kind: 'review_ready',
          title: `${master.name} 汇报：${track.code} 已完成待验收`,
          message: `「${track.title}」全部小计划已交付，请确认验收。`,
        });
        store.pushMasterMessage({
          role: 'master',
          kind: 'review',
          relatedTrackId: track.id,
          resolved: false,
          content: `【已完成待验收 · ${track.code} ${track.title}】全部 ${tasks.length} 步小计划均已交付，请确认是否验收通过。`,
        });
      }
    }
  }

  if (changed) {
    store.syncAgentStatuses();
    store.broadcastState();
  }
  return { changed };
}

export function updateSettings(store, llmConfig) {
  const state = store.getState();
  state.llmConfig = {
    ...state.llmConfig,
    ...llmConfig,
    models: {
      ...(state.llmConfig?.models || {}),
      ...(llmConfig?.models || {}),
    },
  };
  store.broadcastState();
  return state.llmConfig;
}

function buildMasterStatusReport(state) {
  const agentsById = new Map(state.agents.map((a) => [a.id, a]));
  const activeTracks = state.tracks.filter((t) => t.status !== 'superseded');
  const lines = activeTracks.map((tr) => {
    const tTasks = state.tasks
      .filter((t) => t.trackId === tr.id && t.status !== 'cancelled')
      .sort((a, b) => a.order - b.order);
    const done = tTasks.filter((t) => t.status === 'done').length;
    const pct = tTasks.length
      ? Math.round(tTasks.reduce((s, t) => s + t.progress, 0) / tTasks.length)
      : 0;
    const current =
      tTasks.find((t) => t.status === 'blocked') ||
      tTasks.find((t) => t.status === 'running') ||
      tTasks.find((t) => t.status === 'todo');
    const worker = current ? agentsById.get(current.assignedAgentId) : undefined;
    const stepInfo = `第 ${Math.min(done + (current ? 1 : 0), tTasks.length)}/${tTasks.length} 步 · ${pct}%`;
    if (tr.status === 'needs_input') {
      return `• ${tr.code}「${tr.title}」（${stepInfo}）：【需你拍板】${tr.pendingPrompt?.title || ''}`;
    }
    if (tr.status === 'review_ready') {
      return `• ${tr.code}「${tr.title}」（100%）：【待验收】全部步骤已完成`;
    }
    if (tr.status === 'done') {
      return `• ${tr.code}「${tr.title}」：已完成`;
    }
    return `• ${tr.code}「${tr.title}」（${stepInfo}）：${worker?.name || 'Sub-Agent'} 正在做「${current?.title || ''}」`;
  });

  const supersededCount = state.tracks.filter((t) => t.status === 'superseded').length;
  return `当前共 ${activeTracks.length} 条生效计划（另有 ${supersededCount} 条已作废归档）：\n${lines.join('\n')}`;
}

function buildAlignmentDraft(rawPrompt) {
  const cleanedGoal = String(rawPrompt || '')
    .trim()
    .replace(/^(我想|帮我|请帮我|麻烦|请|需要|我要|准备|打算|想要|开发一个|新增一个|增加一个|做一个|加上一个|开发|新增|增加|做个|加上)+/, '')
    .replace(/(的新功能|的功能|功能|需求|任务)+$/, '')
    .trim();
  const goalText = cleanedGoal || String(rawPrompt || '').trim();
  const plainRestatement = `你的目标是让系统支持「${goalText}」，用起来顺手直观，并且不影响现有功能的正常使用。`;
  const questions = [
    `触发方式与使用场景：你希望在什么入口或时机触发「${goalText}」？（推荐：先提供明确的操作入口，同时支持按需自动触发）`,
    `异常与边界处理：遇到空数据、重复操作或执行失败时，希望如何提示和兜底？（推荐：保留原状不破坏数据，并给出清晰可读的提示）`,
    `验收标准与兼容范围：做到什么效果算达标？是否需要完全兼容现有历史数据与流程？（推荐：核心路径跑通且完全兼容现有流程）`,
  ];
  return { plainRestatement, questions };
}

function resolvePendingAlignmentMessages(state) {
  for (const m of state.masterMessages || []) {
    if (m.role === 'master' && m.kind === 'decision' && !m.relatedTrackId && m.resolved === false) {
      m.resolved = true;
    }
  }
}

export async function chatWithMaster(store, { message, trackId, selectedOption, action }) {
  const state = store.getState();
  const master = state.agents.find((a) => a.role === 'master') || state.agents[0];
  const cleanText = (message || selectedOption || '').trim();

  if (!cleanText && !trackId) {
    throw new Error('请输入与主控交流的内容');
  }

  const userDisplay = selectedOption && message
    ? `${selectedOption}（${message}）`
    : selectedOption || cleanText;

  store.pushMasterMessage({
    role: 'user',
    content: userDisplay,
    relatedTrackId: trackId,
  });

  // Case 1: Explicit action / decision reply on a track
  if (trackId && (action || selectedOption)) {
    const act = action || 'reply';
    const updated = respondToTrack(store, trackId, {
      action: act,
      selectedOption,
      message,
    });
    const replyMsg =
      act === 'approve'
        ? `收到，${updated.code}「${updated.title}」已验收通过并归档。`
        : act === 'reject'
        ? `明白，我已将 ${updated.code}「${updated.title}」打回并通知执行体按你的意见补充修改。`
        : `收到，我已安排团队按「${selectedOption || message}」继续推进 ${updated.code}，有进展再向你汇报。`;

    store.pushMasterMessage({
      role: 'master',
      kind: 'reply',
      relatedTrackId: trackId,
      content: replyMsg,
    });
    store.broadcastState();
    return { messages: state.masterMessages.slice(-2) };
  }

  // Case 1b: Active requirements alignment clarification gate
  if (state.pendingAlignment?.status === 'clarifying') {
    const pending = state.pendingAlignment;
    resolvePendingAlignmentMessages(state);

    if (/(取消|算了|重来|不用做了)/.test(cleanText)) {
      state.pendingAlignment = null;
      store.pushMasterMessage({
        role: 'master',
        kind: 'reply',
        content: '好的，已取消本次需求对齐与建单。有新想法随时告诉我。',
      });
      store.broadcastState();
      return { messages: state.masterMessages.slice(-2), alignmentCancelled: true };
    }

    const buildEnrichedPrompt = () => {
      const qaLines = pending.answers.map((item, i) => `${i + 1}. ${item.q} => ${item.a}`);
      return qaLines.length
        ? `${pending.rawPrompt}\n已确认需求细节：\n${qaLines.join('\n')}`
        : pending.rawPrompt;
    };

    if (/(跳过追问|直接开始|全部明确|都明确了|确认开始|开始做)/.test(cleanText)) {
      const enrichedPrompt = buildEnrichedPrompt();
      state.pendingAlignment = null;
      store.pushMasterMessage({
        role: 'master',
        kind: 'brief',
        content: '需求已全部明确，现在按确认后的效果开始制定计划并执行。',
      });
      const created = await createFeaturePlan(store, {
        prompt: enrichedPrompt,
        autoSpawnSubAgent: false,
      });
      return { messages: state.masterMessages.slice(-2), alignmentConfirmed: true, ...created };
    }

    const currentQ = pending.questions[pending.currentQuestionIdx] || '补充细节';
    pending.answers.push({ q: currentQ, a: cleanText });
    pending.currentQuestionIdx += 1;

    if (pending.currentQuestionIdx < pending.questions.length) {
      const total = pending.questions.length;
      const nextNum = pending.currentQuestionIdx + 1;
      const nextQ = pending.questions[pending.currentQuestionIdx];
      store.pushMasterMessage({
        role: 'master',
        kind: 'decision',
        resolved: false,
        options: ['按推荐方案', '全部明确，直接开始'],
        content: `收到（已确认 ${pending.currentQuestionIdx}/${total}）。\n接下来确认第 ${nextNum}/${total} 个不明确点：\n${nextQ}`,
      });
      store.broadcastState();
      return { messages: state.masterMessages.slice(-2), pendingAlignment: pending };
    }

    const enrichedPrompt = buildEnrichedPrompt();
    state.pendingAlignment = null;
    store.pushMasterMessage({
      role: 'master',
      kind: 'brief',
      content: `需求细节已全部明确（共 ${pending.questions.length} 项），现在按确认后的效果开始制定计划并执行。`,
    });
    const created = await createFeaturePlan(store, {
      prompt: enrichedPrompt,
      autoSpawnSubAgent: false,
    });
    return { messages: state.masterMessages.slice(-2), alignmentConfirmed: true, ...created };
  }

  const lower = cleanText.toLowerCase();

  // Case 2a: Quick approve/reply to latest pending track
  const pendingReview = state.tracks.find((t) => t.status === 'review_ready');
  const pendingDecision = state.tracks.find((t) => t.status === 'needs_input');

  if (/(通过|验收|同意)/.test(cleanText) && pendingReview) {
    respondToTrack(store, pendingReview.id, { action: 'approve', message: cleanText });
    store.pushMasterMessage({
      role: 'master',
      kind: 'reply',
      relatedTrackId: pendingReview.id,
      content: `收到，${pendingReview.code}「${pendingReview.title}」已验收通过。`,
    });
    store.broadcastState();
    return { messages: state.masterMessages.slice(-2) };
  }

  if (/(方案\s*[ab]|黑名单|版本号)/.test(lower) && pendingDecision) {
    const matchedOpt =
      pendingDecision.pendingPrompt?.options?.find((o) =>
        lower.includes('b') || lower.includes('版本号') ? o.includes('B') || o.includes('版本号') : true
      ) || cleanText;
    respondToTrack(store, pendingDecision.id, {
      action: 'reply',
      selectedOption: matchedOpt,
      message: cleanText,
    });
    store.pushMasterMessage({
      role: 'master',
      kind: 'reply',
      relatedTrackId: pendingDecision.id,
      content: `收到，我已按「${matchedOpt}」安排恢复执行 ${pendingDecision.code}。`,
    });
    store.broadcastState();
    return { messages: state.masterMessages.slice(-2) };
  }

  // Case 2b: Fork / change plan
  if (/(改计划|修改计划|换方案|分叉|作废)/.test(cleanText)) {
    const targetTrack =
      state.tracks.find((t) => t.status === 'running') ||
      state.tracks.find((t) => t.status !== 'superseded');
    if (targetTrack) {
      const forked = forkTrack(store, targetTrack.id, {
        title: `${targetTrack.title.replace(/方案 v\d+：/, '')}（优化版）`,
        description: targetTrack.description,
        changeReason: cleanText,
        modifiedBy: `${master.name} (主控 · 响应你的指令)`,
      });
      store.broadcastState();
      return { messages: state.masterMessages.slice(-2), track: forked };
    }
  }

  // Case 2c-pre: Forward directly to the SPECIFIC bound Harness session for this track (never cross-talk!)
  const targetTrackForChat = trackId
    ? state.tracks.find((t) => t.id === trackId) || null
    : null;
  const targetHarnessSession =
    targetTrackForChat?.harnessSession ||
    (targetTrackForChat?.sessionId
      ? (state.harnessSessions || []).find((s) => s.sessionId === targetTrackForChat.sessionId)
      : null) ||
    (targetTrackForChat?.cwd
      ? (state.harnessSessions || []).find((s) => s.cwd === targetTrackForChat.cwd)
      : null) ||
    (!targetTrackForChat ? state.harnessSession : null);

  if (
    targetHarnessSession?.provider === 'claude' &&
    targetHarnessSession?.sessionId &&
    !state.llmConfig?.enabled
  ) {
    const fwd = await forwardChatToClaudeSession(targetHarnessSession, cleanText);
    if (fwd.mode === 'resumed' && fwd.reply) {
      store.pushMasterMessage({
        role: 'master',
        kind: 'reply',
        source: 'harness-sync',
        sessionId: targetHarnessSession.sessionId,
        ...(targetTrackForChat ? { relatedTrackId: targetTrackForChat.id } : {}),
        content: fwd.reply,
      });
      store.broadcastState();
      return { messages: state.masterMessages.slice(-2), mode: 'resumed' };
    }
    if (fwd.mode === 'busy') {
      await sendBusMessage(store, {
        from: 'human',
        to: 'claude',
        content: cleanText,
        kind: 'chat',
        ...(targetTrackForChat ? { trackId: targetTrackForChat.id } : {}),
        pushToast: false,
      });
      store.pushMasterMessage({
        role: 'master',
        kind: 'brief',
        source: 'harness-sync',
        sessionId: targetHarnessSession.sessionId,
        ...(targetTrackForChat ? { relatedTrackId: targetTrackForChat.id } : {}),
        content: fwd.reason,
      });
      store.broadcastState();
      return { messages: state.masterMessages.slice(-2), mode: 'busy' };
    }
  }

  // Case 2c: New feature / task -> plain-language restatement + clarify one by one before creating plan
  if (/(新增|增加|开发|做个|加上|功能|需求|新任务)/.test(cleanText)) {
    const { plainRestatement, questions } = buildAlignmentDraft(cleanText);
    state.pendingAlignment = {
      id: uid('align'),
      rawPrompt: cleanText,
      plainRestatement,
      questions,
      answers: [],
      currentQuestionIdx: 0,
      status: 'clarifying',
      createdAt: nowIso(),
    };
    store.pushMasterMessage({
      role: 'master',
      kind: 'decision',
      resolved: false,
      options: ['按推荐方案', '跳过追问，直接开始'],
      content: `我先用通俗的话复述一下你想达到的效果：\n${plainRestatement}\n\n在动手前有 ${questions.length} 个细节想挨个和你确认，全部明确后再开始做。\n先确认第 1/${questions.length} 个问题：\n${questions[0]}`,
    });
    store.broadcastState();
    return { messages: state.masterMessages.slice(-2), pendingAlignment: state.pendingAlignment };
  }

  // Case 2e: Executive progress report (default fallback)
  const report = buildMasterStatusReport(state);
  store.consumeModelQuota(master.model, 1);
  store.pushMasterMessage({
    role: 'master',
    kind: 'brief',
    content: report,
  });
  store.broadcastState();
  return { messages: state.masterMessages.slice(-2) };
}

export function createDepartment(store, { name, kind, color, description }) {
  const state = store.getState();
  const cleanName = (name || '').trim();
  if (!cleanName) throw new Error('请输入部门名称');
  const dept = {
    id: uid('dept'),
    name: cleanName,
    kind: ['execution', 'review', 'custom'].includes(kind) ? kind : 'custom',
    color: color || '#7c3aed',
    description: (description || '').trim(),
  };
  state.departments = state.departments || [];
  state.departments.push(dept);
  store.broadcastState();
  return dept;
}

export function updateAgentOrg(
  store,
  agentId,
  { departmentId, reportsToAgentId, title, model, tier }
) {
  const state = store.getState();
  const agent = state.agents.find((a) => a.id === agentId);
  if (!agent) throw new Error('未找到目标 Agent');

  if (departmentId !== undefined) {
    agent.departmentId = departmentId || undefined;
    const dept = state.departments?.find((d) => d.id === agent.departmentId);
    if (dept && agent.role === 'sub') {
      agent.avatarColor = dept.color;
    }
  }
  if (reportsToAgentId !== undefined) {
    agent.reportsToAgentId = reportsToAgentId || undefined;
  }
  if (title !== undefined && title.trim()) {
    agent.title = title.trim();
  }
  if (model !== undefined && model.trim()) {
    agent.model = model.trim();
  }
  if (tier !== undefined && ['flagship', 'balanced', 'fast'].includes(tier)) {
    agent.tier = tier;
  }

  store.broadcastState();
  return agent;
}

export function createCommChannel(store, { fromId, toId, direction, rule }) {
  const state = store.getState();
  if (!fromId || !toId) throw new Error('请选择源节点与目标节点');
  const channel = {
    id: uid('ch'),
    fromId,
    toId,
    direction: direction === 'two_way' ? 'two_way' : 'one_way',
    rule: (rule || '协同汇报与结果流转').trim(),
    enabled: true,
  };
  state.commChannels = state.commChannels || [];
  state.commChannels.push(channel);
  store.broadcastState();
  return channel;
}

export function toggleCommChannel(store, channelId) {
  const state = store.getState();
  const ch = (state.commChannels || []).find((c) => c.id === channelId);
  if (!ch) throw new Error('未找到沟通渠道');
  ch.enabled = !ch.enabled;
  store.broadcastState();
  return ch;
}

export function deleteCommChannel(store, channelId) {
  const state = store.getState();
  state.commChannels = (state.commChannels || []).filter((c) => c.id !== channelId);
  store.broadcastState();
  return { deleted: channelId };
}

const ALLOWED_TASK_STATUSES = ['pending', 'running', 'blocked', 'done'];
const ALLOWED_REPORT_KINDS = ['report', 'decision', 'review', 'chat'];

function assertArrayField(payload, key) {
  if (payload[key] === undefined) return [];
  if (!Array.isArray(payload[key])) {
    throw new Error(`字段 ${key} 必须为数组`);
  }
  return payload[key];
}

export function initWorkspace(store, payload) {
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) {
    throw new Error('初始化载荷必须为 JSON 对象');
  }
  const projectName = typeof payload.projectName === 'string' ? payload.projectName.trim() : '';
  if (!projectName) {
    throw new Error('缺少有效的 projectName');
  }

  const prev = store.getState();
  const nextLlmConfig =
    payload.llmConfig && typeof payload.llmConfig === 'object'
      ? {
          ...(prev.llmConfig || {}),
          ...payload.llmConfig,
          models: {
            ...(prev.llmConfig?.models || {}),
            ...(payload.llmConfig.models || {}),
          },
        }
      : prev.llmConfig;

  const nextModelQuotas = Array.isArray(payload.modelQuotas)
    ? payload.modelQuotas
    : prev.modelQuotas || [];

  store.state = {
    projectName,
    simulationRunning: typeof payload.simulationRunning === 'boolean' ? payload.simulationRunning : false,
    llmConfig: nextLlmConfig,
    modelQuotas: nextModelQuotas,
    agents: payload.agents !== undefined ? assertArrayField(payload, 'agents') : prev.agents || [],
    departments:
      payload.departments !== undefined
        ? assertArrayField(payload, 'departments')
        : prev.departments || [],
    commChannels:
      payload.commChannels !== undefined
        ? assertArrayField(payload, 'commChannels')
        : prev.commChannels || [],
    milestones: assertArrayField(payload, 'milestones'),
    epics: assertArrayField(payload, 'epics'),
    tracks: assertArrayField(payload, 'tracks').map((t) => ({
      ...t,
      logs: Array.isArray(t.logs) ? t.logs : [],
    })),
    tasks: assertArrayField(payload, 'tasks'),
    revisions: assertArrayField(payload, 'revisions'),
    masterMessages: assertArrayField(payload, 'masterMessages'),
    notifications: assertArrayField(payload, 'notifications'),
  };

  store.syncAgentStatuses();
  store.broadcastState();
  return store.getState();
}

export function reportTaskProgress(store, taskId, payload = {}) {
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) {
    throw new Error('任务进度载荷必须为 JSON 对象');
  }
  const state = store.getState();
  const task = state.tasks.find((t) => t.id === taskId);
  if (!task) {
    throw new Error(`未找到任务: ${taskId}`);
  }

  let nextStatus = task.status;
  if (payload.status !== undefined) {
    if (!ALLOWED_TASK_STATUSES.includes(payload.status)) {
      throw new Error(`无效的任务状态: ${payload.status}`);
    }
    nextStatus = payload.status;
  }

  const prevProgress = Number(task.progress || 0);
  let nextProgress = prevProgress;
  if (payload.progress !== undefined) {
    if (typeof payload.progress !== 'number' || !Number.isFinite(payload.progress)) {
      throw new Error('progress 必须为数字');
    }
    nextProgress = Math.max(0, Math.min(100, Math.round(payload.progress)));
  }

  if (nextStatus === 'done' && payload.progress === undefined) {
    nextProgress = 100;
  }
  if (nextProgress === 100 && payload.status === undefined) {
    nextStatus = 'done';
  }

  task.status = nextStatus;
  task.progress = nextProgress;
  if (nextStatus === 'running' && !task.startedAt) {
    task.startedAt = nowIso();
  }
  if (payload.watch && typeof payload.watch === 'object') {
    const w = payload.watch;
    const pidNum = Number(w.pid);
    const totalNum = Number(w.total);
    task.watch = {
      ...(Number.isInteger(pidNum) && pidNum > 1 ? { pid: pidNum } : {}),
      ...(typeof w.logPath === 'string' && w.logPath.trim() ? { logPath: w.logPath.trim() } : {}),
      ...(Number.isFinite(totalNum) && totalNum > 0 ? { total: Math.round(totalNum) } : {}),
      ...(typeof w.pattern === 'string' && w.pattern.trim() ? { pattern: w.pattern.trim() } : {}),
    };
    task.watchState = 'watching';
  }
  if (nextStatus === 'done') {
    recordTaskDuration(state, task);
    task.liveEtaSeconds = undefined;
    if (task.watch) task.watchState = 'finished';
  }
  if (payload.outputSummary !== undefined) {
    if (typeof payload.outputSummary !== 'string') {
      throw new Error('outputSummary 必须为字符串');
    }
    task.outputSummary = payload.outputSummary;
  }
  task.updatedAt = nowIso();

  let tokensUsed = 0;
  if (payload.tokensUsed !== undefined) {
    if (typeof payload.tokensUsed !== 'number' || !Number.isFinite(payload.tokensUsed) || payload.tokensUsed < 0) {
      throw new Error('tokensUsed 必须为非负数字');
    }
    tokensUsed = payload.tokensUsed;
  }

  const targetAgentId = payload.agentId || task.assignedAgentId;
  const agent = state.agents.find((a) => a.id === targetAgentId);
  if (agent?.role === 'sub') {
    agent.lifecycle = 'active';
    agent.lastActiveTrackId = task.trackId;
  }
  if (agent?.model && (tokensUsed > 0 || nextProgress > prevProgress)) {
    const addedTokens = tokensUsed > 0 ? Math.round(tokensUsed) : 15000;
    const deltaPct = Math.max(1, Math.round(addedTokens / 15000));
    store.consumeModelQuota(agent.model, deltaPct, addedTokens);
  }

  const track = state.tracks.find((tr) => tr.id === task.trackId) || null;
  if (track && track.status !== 'superseded') {
    const prevTrackStatus = track.status;
    const activeTasks = state.tasks.filter((t) => t.trackId === track.id && t.status !== 'cancelled');
    const master = state.agents.find((a) => a.role === 'master') || state.agents[0];

    if (activeTasks.length > 0 && activeTasks.every((t) => t.status === 'done')) {
      track.status = 'review_ready';
      if (prevTrackStatus !== 'review_ready') {
        track.pendingPrompt = {
          id: uid('prompt'),
          agentId: master?.id,
          kind: 'review',
          title: '验收确认：' + track.title,
          message: '所有子任务已交付，请确认是否验收通过。',
          options: ['确认验收通过', '退回继续修改'],
        };
        store.pushNotification({
          kind: 'review_ready',
          title: `${master?.name || '主控'} 汇报：${track.code} 已完成待验收`,
          message: track.title,
          trackId: track.id,
        });
      }
    } else if (activeTasks.some((t) => t.status === 'blocked')) {
      track.status = 'needs_input';
      if (prevTrackStatus !== 'needs_input') {
        store.pushNotification({
          kind: 'needs_input',
          title: `${track.code} 需要人工介入`,
          message: task.outputSummary || task.title,
          trackId: track.id,
        });
      }
    } else if (activeTasks.some((t) => t.status === 'running')) {
      track.status = 'running';
    }
    track.updatedAt = nowIso();
  }

  store.syncAgentStatuses();
  store.broadcastState();
  return { task, track };
}

export function postMasterReport(store, payload = {}) {
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) {
    throw new Error('汇报载荷必须为 JSON 对象');
  }
  const content = typeof payload.content === 'string' ? payload.content.trim() : '';
  if (!content) {
    throw new Error('汇报内容 content 不能为空');
  }
  const kind = payload.kind || 'report';
  if (!ALLOWED_REPORT_KINDS.includes(kind)) {
    throw new Error(`无效的汇报类型: ${kind}`);
  }

  const options =
    payload.options !== undefined
      ? Array.isArray(payload.options) && payload.options.every((o) => typeof o === 'string')
        ? payload.options
        : (() => {
            throw new Error('options 必须为字符串数组');
          })()
      : undefined;

  const msg = store.pushMasterMessage({
    role: 'master',
    kind,
    content,
    relatedTrackId: payload.relatedTrackId || undefined,
    options,
    resolved: kind === 'decision' ? false : undefined,
  });

  if (payload.pushToast) {
    const master = store.getState().agents?.find((a) => a.role === 'master') || store.getState().agents?.[0];
    const masterLabel = master?.name || '主控';
    store.pushNotification({
      kind: kind === 'decision' ? 'needs_input' : 'info',
      title: kind === 'decision' ? `${masterLabel} 请求决策` : `${masterLabel} 进度汇报`,
      message: content.slice(0, 120),
      trackId: payload.relatedTrackId || undefined,
    });
  }

  store.broadcastState();
  return msg;
}

export function exportWorkspaceMarkdown(state) {
  const agentsById = new Map((state.agents || []).map((a) => [a.id, a]));
  const deptsById = new Map((state.departments || []).map((d) => [d.id, d]));
  const activeTrackIds = new Set(
    (state.tracks || []).filter((t) => t.status !== 'superseded').map((t) => t.id)
  );
  const activeTasks = (state.tasks || []).filter(
    (t) => activeTrackIds.has(t.trackId) && t.status !== 'cancelled'
  );
  const overallPct = activeTasks.length
    ? Math.round(activeTasks.reduce((sum, t) => sum + Number(t.progress || 0), 0) / activeTasks.length)
    : 0;

  const lines = [];
  lines.push(`# ${state.projectName || 'VibePlan Workspace'}`);
  lines.push('');
  lines.push(`- 整体进度：**${overallPct}%**（有效子任务 ${activeTasks.length} 个）`);
  lines.push(`- 导出时间：${nowIso()}`);
  lines.push('');

  lines.push('## 组织架构与 Agent');
  lines.push('');
  const masters = (state.agents || []).filter((a) => a.role === 'master');
  for (const m of masters) {
    lines.push(`- **Master**: ${m.name}（${m.title || '总控'}）· 模型 \`${m.model || '-'}\` · 状态 \`${m.status || 'idle'}\``);
  }
  for (const dept of state.departments || []) {
    lines.push(`- **部门：${dept.name}**（${dept.kind || 'custom'}）${dept.description ? `— ${dept.description}` : ''}`);
    const members = (state.agents || []).filter((a) => a.departmentId === dept.id);
    for (const member of members) {
      lines.push(
        `  - ${member.name}（${member.title || '执行体'}）· 模型 \`${member.model || '-'}\` · 状态 \`${member.status || 'idle'}\``
      );
    }
  }
  const unassigned = (state.agents || []).filter(
    (a) => a.role !== 'master' && (!a.departmentId || !deptsById.has(a.departmentId))
  );
  for (const a of unassigned) {
    lines.push(`- **未编组 Agent**: ${a.name}（${a.title || '执行体'}）· 模型 \`${a.model || '-'}\` · 状态 \`${a.status || 'idle'}\``);
  }
  lines.push('');

  lines.push('## 路线图与任务明细');
  lines.push('');
  const milestones = [...(state.milestones || [])].sort((a, b) => (a.order || 0) - (b.order || 0));
  for (const ms of milestones) {
    lines.push(`### ${ms.code || ''} ${ms.title}`.trim());
    if (ms.summary) {
      lines.push(`> ${ms.summary}`);
    }
    lines.push('');

    const epics = (state.epics || [])
      .filter((e) => e.milestoneId === ms.id)
      .sort((a, b) => (a.order || 0) - (b.order || 0));
    for (const epic of epics) {
      lines.push(`#### ${epic.code || ''} ${epic.title}`.trim());
      if (epic.goal) {
        lines.push(`目标：${epic.goal}`);
      }
      lines.push('');

      const tracks = (state.tracks || []).filter((tr) => tr.epicId === epic.id);
      for (const tr of tracks) {
        const supersededNote =
          tr.status === 'superseded'
            ? ` *(已作废${tr.supersededByTrackId ? `，替代条线: ${tr.supersededByTrackId}` : ''})*`
            : '';
        lines.push(`- **${tr.code || ''} ${tr.title}** [${tr.status}]${supersededNote}`.trim());
        if (tr.description) {
          lines.push(`  - 说明：${tr.description}`);
        }
        const tasks = (state.tasks || [])
          .filter((t) => t.trackId === tr.id)
          .sort((a, b) => (a.order || 0) - (b.order || 0));
        for (const t of tasks) {
          const assignee = agentsById.get(t.assignedAgentId)?.name || t.assignedAgentId || '未指派';
          const summary = t.outputSummary ? ` — ${t.outputSummary}` : '';
          lines.push(`  - [${t.status}] ${t.title} (${t.progress ?? 0}% · @${assignee})${summary}`);
        }
      }
      lines.push('');
    }
  }

  lines.push('## 模型额度与近 1 小时用量');
  lines.push('');
  if ((state.modelQuotas || []).length === 0) {
    lines.push('- 暂无模型额度数据');
  } else {
    lines.push('| 模型 | 提供商 | 剩余额度 | 近 1 小时 Tokens | 近 1 小时调用数 | 重置策略 |');
    lines.push('| --- | --- | --- | --- | --- | --- |');
    for (const q of state.modelQuotas || []) {
      lines.push(
        `| ${q.model} | ${q.provider || '-'} | ${q.remainingPct ?? '-'}% (${q.remainingLabel || '-'}) | ${q.usageLastHourTokens ?? 0} | ${q.usageLastHourCalls ?? 0} | ${q.resetLabel || '-'} |`
      );
    }
  }
  lines.push('');

  return lines.join('\n');
}

const MASTER_COLORS = ['#3b82f6', '#8b5cf6', '#10b981', '#f59e0b'];

function makeMasterId(name) {
  const slug = String(name || '')
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-|-$/g, '');
  return slug ? `agent-master-${slug}` : uid('agent-master');
}

function inferModelForClient(name, modelQuotas = []) {
  const lower = String(name || '').toLowerCase();
  if (/claude|fable|opus|sonnet|haiku/.test(lower)) {
    const match = modelQuotas.find((q) => /claude|fable|opus|sonnet/i.test(q.model));
    if (match) return match.model;
  }
  if (/codex|gpt|openai/.test(lower)) {
    const match = modelQuotas.find((q) => /gpt|codex/i.test(q.model));
    if (match) return match.model;
  }
  return modelQuotas[0]?.model || 'unknown';
}

function buildRealOrgForPlan(payload, modelQuotas) {
  const masterName =
    (typeof payload.master?.name === 'string' && payload.master.name.trim()) ||
    (typeof payload.sourceClient === 'string' && payload.sourceClient.trim()) ||
    '主控 Agent';
  const masterTitle =
    (typeof payload.master?.title === 'string' && payload.master.title.trim()) ||
    '主控 · 规划与调度';
  const masterModel =
    (typeof payload.master?.model === 'string' && payload.master.model.trim()) ||
    inferModelForClient(masterName, modelQuotas);

  const masterAgent = {
    id: makeMasterId(masterName),
    name: masterName,
    role: 'master',
    title: masterTitle,
    model: masterModel,
    tier: 'flagship',
    status: 'planning',
    avatarColor: MASTER_COLORS[0],
    createdAt: nowIso(),
  };

  const agents = [masterAgent];
  const departments = [];
  const commChannels = [];

  if (Array.isArray(payload.org) && payload.org.length > 0) {
    payload.org.forEach((deptSpec, dIdx) => {
      const deptName = typeof deptSpec?.dept === 'string' ? deptSpec.dept.trim() : '';
      if (!deptName) return;
      const kind =
        deptSpec.kind === 'review' || deptSpec.kind === 'execution' || deptSpec.kind === 'custom'
          ? deptSpec.kind
          : /审|review|qa|质检/i.test(deptName)
          ? 'review'
          : 'execution';
      const color =
        (typeof deptSpec.color === 'string' && deptSpec.color.trim()) ||
        (kind === 'review' ? '#f59e0b' : kind === 'execution' ? '#10b981' : '#3b82f6');
      const deptId = uid('dept');
      let leadAgentId;

      const specAgents = Array.isArray(deptSpec.agents) ? deptSpec.agents : [];
      specAgents.forEach((agSpec, aIdx) => {
        const agName = typeof agSpec?.name === 'string' ? agSpec.name.trim() : '';
        if (!agName) return;
        const agId = uid('agent');
        if (aIdx === 0) leadAgentId = agId;
        agents.push({
          id: agId,
          name: agName,
          role: 'sub',
          title:
            (typeof agSpec.title === 'string' && agSpec.title.trim()) ||
            (kind === 'review' ? '协作成员 · 复审' : '协作成员 · 执行'),
          model:
            (typeof agSpec.model === 'string' && agSpec.model.trim()) ||
            inferModelForClient(agName, modelQuotas),
          tier: kind === 'review' ? 'fast' : 'balanced',
          status: 'idle',
          avatarColor: color,
          departmentId: deptId,
          ownerMasterId: masterAgent.id,
          lifecycle: 'active',
          reportsToAgentId: aIdx === 0 ? masterAgent.id : leadAgentId,
          createdAt: nowIso(),
        });
      });

      departments.push({
        id: deptId,
        name: deptName,
        kind,
        color,
        leadAgentId,
        description: `${deptName}（由 ${masterName} 实时调度）`,
      });
      commChannels.push({
        id: uid('ch'),
        fromId: masterAgent.id,
        toId: deptId,
        direction: 'two_way',
        rule: '计划调度与结果回传',
        enabled: true,
      });
      if (dIdx > 0 && departments[0]?.kind === 'execution' && kind === 'review') {
        commChannels.push({
          id: uid('ch'),
          fromId: departments[0].id,
          toId: deptId,
          direction: 'one_way',
          rule: '执行产出移交复审',
          enabled: true,
        });
      }
    });

    return { masterAgent, agents, departments, commChannels };
  }

  // Derive real departments/sub-agents purely from steps[].agent
  const subMap = new Map();
  const deptMap = new Map();
  const masterLower = masterName.toLowerCase();

  for (const step of payload.steps || []) {
    const rawAgent = typeof step?.agent === 'string' ? step.agent.trim() : '';
    if (!rawAgent) continue;
    const agLower = rawAgent.toLowerCase();
    if (agLower === masterLower || agLower === 'master' || agLower === '主控') continue;
    if (subMap.has(agLower)) continue;

    const rawDept = typeof step?.dept === 'string' ? step.dept.trim() : '';
    let deptName = '协作执行';
    let kind = 'execution';
    let color = '#10b981';

    if (rawDept === 'review') {
      deptName = '复审验收';
      kind = 'review';
      color = '#f59e0b';
    } else if (rawDept === 'execution') {
      deptName = '执行协作';
      kind = 'execution';
      color = '#10b981';
    } else if (rawDept) {
      deptName = rawDept;
      kind = /审|review|qa/i.test(rawDept) ? 'review' : 'custom';
      color = kind === 'review' ? '#f59e0b' : '#3b82f6';
    }

    if (!deptMap.has(deptName)) {
      const deptId = uid('dept');
      deptMap.set(deptName, {
        id: deptId,
        name: deptName,
        kind,
        color,
        leadAgentId: undefined,
        description: `${deptName}（由 ${masterName} 实时调度）`,
      });
    }
    const dept = deptMap.get(deptName);
    const agId = uid('agent');
    if (!dept.leadAgentId) dept.leadAgentId = agId;

    const agObj = {
      id: agId,
      name: rawAgent,
      role: 'sub',
      title: kind === 'review' ? '协作成员 · 复审' : '协作成员 · 执行',
      model: inferModelForClient(rawAgent, modelQuotas),
      tier: kind === 'review' ? 'fast' : 'balanced',
      status: 'idle',
      avatarColor: color,
      departmentId: dept.id,
      ownerMasterId: masterAgent.id,
      lifecycle: 'active',
      reportsToAgentId: masterAgent.id,
      createdAt: nowIso(),
    };
    subMap.set(agLower, agObj);
    agents.push(agObj);
  }

  for (const dept of deptMap.values()) {
    departments.push(dept);
    commChannels.push({
      id: uid('ch'),
      fromId: masterAgent.id,
      toId: dept.id,
      direction: 'two_way',
      rule: '计划调度与结果回传',
      enabled: true,
    });
  }

  return { masterAgent, agents, departments, commChannels };
}

function resolveAssigneeForStep(state, step, preferredMasterId) {
  const master =
    (preferredMasterId && (state.agents || []).find((a) => a.id === preferredMasterId)) ||
    (state.agents || []).find((a) => a.role === 'master') ||
    state.agents?.[0];
  if (step.assignedAgentId) {
    const byId = (state.agents || []).find((a) => a.id === step.assignedAgentId);
    if (byId) return byId.id;
  }
  if (step.agent && typeof step.agent === 'string') {
    const q = step.agent.trim().toLowerCase();
    const scopedMatch = (state.agents || []).find(
      (a) =>
        (a.name.toLowerCase() === q || a.id.toLowerCase() === q) &&
        (!preferredMasterId || a.id === preferredMasterId || a.ownerMasterId === preferredMasterId || a.reportsToAgentId === preferredMasterId)
    );
    if (scopedMatch) return scopedMatch.id;
    const byName = (state.agents || []).find(
      (a) => a.name.toLowerCase() === q || a.id.toLowerCase() === q
    );
    if (byName) return byName.id;
  }
  return master?.id || 'agent-master';
}

function recomputeTrackStatusFromTasks(state, track) {
  if (!track || track.status === 'superseded') return;
  const activeTasks = (state.tasks || []).filter(
    (t) => t.trackId === track.id && t.status !== 'cancelled'
  );
  if (activeTasks.length === 0) return;
  if (activeTasks.every((t) => t.status === 'done')) {
    track.status = 'review_ready';
  } else if (activeTasks.some((t) => t.status === 'blocked')) {
    track.status = 'needs_input';
  } else if (activeTasks.some((t) => t.status === 'running')) {
    track.status = 'running';
  } else {
    track.status = 'pending';
  }
  track.updatedAt = nowIso();
}

export function quickStartPlan(store, payload = {}) {
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) {
    throw new Error('quickStartPlan 载荷必须为 JSON 对象');
  }
  const planTitle = typeof payload.planTitle === 'string' ? payload.planTitle.trim() : '';
  if (!planTitle) {
    throw new Error('planTitle 不能为空');
  }
  if (!Array.isArray(payload.steps) || payload.steps.length === 0) {
    throw new Error('steps 必须为非空数组');
  }

  const prev = store.getState();
  const seed = createSeedState();
  const incomingSessionKey =
    typeof payload.sessionKey === 'string' && payload.sessionKey.trim()
      ? payload.sessionKey.trim()
      : undefined;
  const incomingSessionId =
    typeof payload.sessionId === 'string' && payload.sessionId.trim()
      ? payload.sessionId.trim()
      : undefined;
  const incomingCwd =
    typeof payload.cwd === 'string' && payload.cwd.trim() ? payload.cwd.trim() : undefined;

  // Smart multi-thread protection: NEVER wipe another active session's concurrent main thread
  // unless replaceWorkspace: true is explicitly requested!
  const hasOtherActiveSessionTrack = Boolean(
    incomingSessionKey &&
      (prev.tracks || []).some(
        (tr) =>
          (tr.status === 'running' || tr.status === 'needs_input' || tr.status === 'pending') &&
          tr.sessionKey &&
          tr.sessionKey !== incomingSessionKey
      )
  );
  const replace =
    payload.replaceWorkspace === true
      ? true
      : payload.replaceWorkspace === false
      ? false
      : !hasOtherActiveSessionTrack;
  const projectName =
    typeof payload.projectName === 'string' && payload.projectName.trim()
      ? payload.projectName.trim()
      : replace
      ? planTitle
      : prev.projectName || planTitle;

  const modelQuotas = prev.modelQuotas?.length ? prev.modelQuotas : seed.modelQuotas;
  const llmConfig = prev.llmConfig || seed.llmConfig;

  let agents;
  let departments;
  let commChannels;
  let master;

  if (replace) {
    const realOrg = buildRealOrgForPlan(payload, modelQuotas);
    master = realOrg.masterAgent;
    if (incomingSessionKey) master.sessionKey = incomingSessionKey;
    if (incomingSessionId) master.sessionId = incomingSessionId;
    if (incomingCwd) master.cwd = incomingCwd;
    agents = realOrg.agents;
    departments = realOrg.departments;
    commChannels = realOrg.commChannels;

    if (prev.quotaBalanceEnabled) {
      const routing = recommendSubAgentRouting(prev, { difficulty: 'medium' });
      const balancedModel = routing.recommended?.model;
      if (balancedModel) {
        for (const ag of agents) {
          if (ag.role === 'sub') {
            ag.model = balancedModel;
          }
        }
      }
    }

    store.state = {
      projectName,
      simulationRunning: false,
      quotaBalanceEnabled: Boolean(prev.quotaBalanceEnabled),
      harnessSession: prev.harnessSession || null,
      harnessSessions: prev.harnessSessions || [],
      taskDurations: prev.taskDurations || {},
      agentMessages: prev.agentMessages || [],
      llmConfig,
      modelQuotas,
      agents,
      departments,
      commChannels,
      milestones: [],
      epics: [],
      tracks: [],
      tasks: [],
      revisions: [],
      masterMessages: [],
      notifications: [],
    };
  } else {
    store.state.agents = prev.agents?.length ? prev.agents : [];
    store.state.departments = prev.departments || [];
    store.state.commChannels = prev.commChannels || [];

    const incomingMasterName =
      (typeof payload.master?.name === 'string' && payload.master.name.trim()) ||
      (typeof payload.sourceClient === 'string' && payload.sourceClient.trim()) ||
      store.state.agents.find((a) => a.role === 'master')?.name ||
      '主控 Agent';
    const incomingMasterModel =
      (typeof payload.master?.model === 'string' && payload.master.model.trim()) ||
      inferModelForClient(incomingMasterName, modelQuotas);

    // Match Master by exact (sessionKey/sessionId + client name) first so:
    // (a) 2 concurrent windows of the SAME client (different sessionKeys) get separate Master threads;
    // (b) a single MCP test/client explicitly starting a different Master (e.g., Codex App) creates a 2nd Master!
    const masterNameMatches = (a) => {
      const an = (a.name || '').toLowerCase();
      const inc = incomingMasterName.toLowerCase();
      return an === inc || an.startsWith(`${inc} ·`) || an.startsWith(`${inc} #`);
    };
    master =
      (incomingSessionKey &&
        store.state.agents.find(
          (a) => a.role === 'master' && a.sessionKey === incomingSessionKey && masterNameMatches(a)
        )) ||
      (incomingSessionId &&
        store.state.agents.find(
          (a) => a.role === 'master' && a.sessionId === incomingSessionId && masterNameMatches(a)
        )) ||
      (!incomingSessionKey
        ? store.state.agents.find((a) => a.role === 'master' && masterNameMatches(a))
        : store.state.agents.find(
            (a) => a.role === 'master' && !a.sessionKey && masterNameMatches(a)
          )) ||
      null;

    if (!master) {
      const masterCount = store.state.agents.filter((a) => a.role === 'master').length;
      const sameNameCount = store.state.agents.filter(
        (a) => a.role === 'master' && a.name.toLowerCase().startsWith(incomingMasterName.toLowerCase())
      ).length;
      const folderTag =
        sameNameCount > 0 && incomingCwd
          ? incomingCwd.split(/[\\/]/).filter(Boolean).pop()
          : '';
      const displayName =
        sameNameCount > 0
          ? folderTag && !incomingMasterName.includes(folderTag)
            ? `${incomingMasterName} · ${folderTag}`
            : `${incomingMasterName} #${sameNameCount + 1}`
          : incomingMasterName;
      const baseId = makeMasterId(displayName);
      const uniqueId = store.state.agents.some((a) => a.id === baseId) ? uid('agent-master') : baseId;
      master = {
        id: uniqueId,
        name: displayName,
        role: 'master',
        title:
          (typeof payload.master?.title === 'string' && payload.master.title.trim()) ||
          '主控 · 规划与调度',
        model: incomingMasterModel,
        tier: 'flagship',
        status: 'planning',
        avatarColor: MASTER_COLORS[masterCount % MASTER_COLORS.length],
        ...(incomingSessionKey ? { sessionKey: incomingSessionKey } : {}),
        ...(incomingSessionId ? { sessionId: incomingSessionId } : {}),
        ...(incomingCwd ? { cwd: incomingCwd } : {}),
        createdAt: nowIso(),
      };
      store.state.agents.push(master);
    } else {
      if (typeof payload.master?.model === 'string' && payload.master.model.trim()) {
        master.model = payload.master.model.trim();
      }
      if (incomingSessionKey && !master.sessionKey) master.sessionKey = incomingSessionKey;
      if (incomingSessionId && !master.sessionId) master.sessionId = incomingSessionId;
      if (incomingCwd && !master.cwd) master.cwd = incomingCwd;
    }

    // Collect sub-agents requested for this task segment
    const requestedSubNames = new Set();
    if (Array.isArray(payload.org)) {
      for (const d of payload.org) {
        for (const a of d?.agents || []) {
          if (typeof a?.name === 'string' && a.name.trim()) {
            requestedSubNames.add(a.name.trim().toLowerCase());
          }
        }
      }
    }
    for (const s of payload.steps || []) {
      if (typeof s?.agent === 'string' && s.agent.trim()) {
        const nm = s.agent.trim().toLowerCase();
        if (nm !== master.name.toLowerCase() && nm !== 'master' && nm !== '主控') {
          requestedSubNames.add(nm);
        }
      }
    }

    // Close idle sub-agents owned by this Master that are NOT used in the new task segment
    const runningTaskAgentIds = new Set(
      (store.state.tasks || []).filter((t) => t.status === 'running').map((t) => t.assignedAgentId)
    );
    for (const ag of store.state.agents) {
      if (
        ag.role === 'sub' &&
        (ag.ownerMasterId === master.id || ag.reportsToAgentId === master.id) &&
        !runningTaskAgentIds.has(ag.id) &&
        !requestedSubNames.has(ag.name.toLowerCase())
      ) {
        ag.lifecycle = 'closed';
      }
    }

    // Reopen or create sub-agents needed for this task segment
    const ensureSubForMaster = (name, deptHint, titleHint, modelHint) => {
      const existing = store.state.agents.find(
        (a) =>
          a.role === 'sub' &&
          a.name.toLowerCase() === name.toLowerCase() &&
          (a.ownerMasterId === master.id || a.reportsToAgentId === master.id)
      );
      if (existing) {
        existing.lifecycle = 'active';
        return existing;
      }
      const isRev = deptHint === 'review' || /审|review|qa/i.test(deptHint || '');
      const deptName =
        deptHint === 'review'
          ? '复审验收'
          : deptHint === 'execution'
          ? '执行协作'
          : deptHint || '协作执行';
      let dept = store.state.departments.find((d) => d.name === deptName);
      if (!dept) {
        const color = isRev ? '#f59e0b' : '#10b981';
        dept = {
          id: uid('dept'),
          name: deptName,
          kind: isRev ? 'review' : 'execution',
          color,
          description: `${deptName}（由 ${master.name} 实时调度）`,
        };
        store.state.departments.push(dept);
        store.state.commChannels.push({
          id: uid('ch'),
          fromId: master.id,
          toId: dept.id,
          direction: 'two_way',
          rule: '计划调度与结果回传',
          enabled: true,
        });
      }
      const ag = {
        id: uid('agent'),
        name,
        role: 'sub',
        title: titleHint || (isRev ? '协作成员 · 复审' : '协作成员 · 执行'),
        model: modelHint || inferModelForClient(name, modelQuotas),
        tier: isRev ? 'fast' : 'balanced',
        status: 'idle',
        avatarColor: dept.color,
        departmentId: dept.id,
        ownerMasterId: master.id,
        lifecycle: 'active',
        reportsToAgentId: master.id,
        createdAt: nowIso(),
      };
      if (!dept.leadAgentId) dept.leadAgentId = ag.id;
      store.state.agents.push(ag);
      return ag;
    };

    if (Array.isArray(payload.org)) {
      for (const d of payload.org) {
        for (const a of d?.agents || []) {
          if (typeof a?.name === 'string' && a.name.trim()) {
            ensureSubForMaster(a.name.trim(), d.dept || d.kind, a.title, a.model);
          }
        }
      }
    }
    for (const s of payload.steps || []) {
      if (typeof s?.agent === 'string' && s.agent.trim()) {
        const nm = s.agent.trim();
        if (
          nm.toLowerCase() !== master.name.toLowerCase() &&
          nm.toLowerCase() !== 'master' &&
          nm.toLowerCase() !== '主控'
        ) {
          ensureSubForMaster(nm, s.dept);
        }
      }
    }

    agents = store.state.agents;
    departments = store.state.departments;
    commChannels = store.state.commChannels;
    store.state.projectName = projectName;
    store.state.simulationRunning = false;
  }

  const state = store.getState();
  const nextMsOrder = (state.milestones?.length || 0) + 1;
  const msId = uid('ms');
  const msCode = `M${nextMsOrder}`;
  state.milestones.push({
    id: msId,
    code: msCode,
    title: planTitle,
    summary:
      typeof payload.planSummary === 'string' && payload.planSummary.trim()
        ? payload.planSummary.trim()
        : payload.sourceClient
        ? `由 ${payload.sourceClient} 通过 MCP 实时同步`
        : '通过 MCP 实时同步的工程计划',
    order: nextMsOrder,
  });

  const epicId = uid('epic');
  const epicCode = `E${nextMsOrder}.1`;
  state.epics.push({
    id: epicId,
    milestoneId: msId,
    code: epicCode,
    title: planTitle,
    goal:
      typeof payload.planSummary === 'string' && payload.planSummary.trim()
        ? payload.planSummary.trim()
        : `共拆解 ${payload.steps.length} 个执行步骤`,
    ownerAgentId: master?.id || 'agent-atlas',
    order: 1,
  });

  const nextTrackNum = (state.tracks?.length || 0) + 1;
  const trackId = uid('track');
  const matchedLiveSession =
    (incomingSessionId &&
      (state.harnessSessions || []).find((s) => s.sessionId === incomingSessionId)) ||
    (incomingCwd && (state.harnessSessions || []).find((s) => s.cwd === incomingCwd)) ||
    null;
  const track = {
    id: trackId,
    epicId,
    code: `T${nextTrackNum}`,
    version: 1,
    status: 'running',
    title: planTitle,
    description:
      typeof payload.planSummary === 'string' && payload.planSummary.trim()
        ? payload.planSummary.trim()
        : payload.sourceClient
        ? `来源：${payload.sourceClient}`
        : planTitle,
    ownerAgentId: master?.id || 'agent-atlas',
    ...(incomingSessionKey ? { sessionKey: incomingSessionKey } : {}),
    ...(incomingSessionId ? { sessionId: incomingSessionId } : {}),
    ...(incomingCwd ? { cwd: incomingCwd } : {}),
    ...(matchedLiveSession ? { harnessSession: matchedLiveSession } : {}),
    createdAt: nowIso(),
    updatedAt: nowIso(),
    logs: [
      {
        id: uid('log'),
        timestamp: nowIso(),
        author: payload.sourceClient ? `${payload.sourceClient} (MCP)` : master?.name || '主控',
        message: `创建计划「${planTitle}」，共 ${payload.steps.length} 个子任务`,
      },
    ],
  };
  state.tracks.push(track);

  const createdTasks = payload.steps.map((step, idx) => {
    if (!step || typeof step.title !== 'string' || !step.title.trim()) {
      throw new Error(`steps[${idx}].title 不能为空`);
    }
    const status =
      step.status && ALLOWED_TASK_STATUSES.includes(step.status)
        ? step.status
        : idx === 0
        ? 'running'
        : 'pending';
    const rawProgress =
      typeof step.progress === 'number' && Number.isFinite(step.progress)
        ? Math.max(0, Math.min(100, Math.round(step.progress)))
        : status === 'done'
        ? 100
        : status === 'running'
        ? 10
        : 0;

    const task = {
      id: uid('task'),
      trackId,
      title: step.title.trim(),
      detail: typeof step.detail === 'string' ? step.detail.trim() : step.title.trim(),
      assignedAgentId: resolveAssigneeForStep(state, step, master?.id),
      status,
      progress: rawProgress,
      order: idx + 1,
      ...(status === 'running' ? { startedAt: nowIso() } : {}),
      createdAt: nowIso(),
      updatedAt: nowIso(),
    };
    state.tasks.push(task);
    return task;
  });

  recomputeTrackStatusFromTasks(state, track);

  for (const ag of state.agents || []) {
    if (
      ag.role === 'sub' &&
      ag.ownerMasterId === master?.id &&
      ag.lifecycle !== 'closed'
    ) {
      ag.lastActiveTrackId = trackId;
    }
  }

  const sourceTag = payload.sourceClient ? `[${payload.sourceClient}] ` : '';
  store.pushMasterMessage({
    role: 'master',
    kind: 'report',
    content: `${sourceTag}已同步工程计划「${planTitle}」（${createdTasks.length} 个步骤），当前主线 ${track.code} v1 正在实时跟踪进度。`,
    relatedTrackId: trackId,
  });

  store.syncAgentStatuses();
  store.broadcastState();

  return {
    projectName: state.projectName,
    track,
    tasks: createdTasks,
    boardUrl: 'http://127.0.0.1:3456/',
  };
}

export function addTaskToTrack(store, trackId, payload = {}) {
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) {
    throw new Error('addTaskToTrack 载荷必须为 JSON 对象');
  }
  const state = store.getState();
  const track = (state.tracks || []).find((t) => t.id === trackId);
  if (!track) {
    throw new Error(`未找到条线: ${trackId}`);
  }
  const title = typeof payload.title === 'string' ? payload.title.trim() : '';
  if (!title) {
    throw new Error('title 不能为空');
  }

  const existing = (state.tasks || []).filter((t) => t.trackId === trackId);
  const maxOrder = existing.reduce((m, t) => Math.max(m, t.order || 0), 0);
  const status =
    payload.status && ALLOWED_TASK_STATUSES.includes(payload.status)
      ? payload.status
      : 'pending';
  const progress =
    typeof payload.progress === 'number' && Number.isFinite(payload.progress)
      ? Math.max(0, Math.min(100, Math.round(payload.progress)))
      : status === 'done'
      ? 100
      : 0;

  const task = {
    id: uid('task'),
    trackId,
    title,
    detail: typeof payload.detail === 'string' && payload.detail.trim() ? payload.detail.trim() : title,
    assignedAgentId: resolveAssigneeForStep(state, payload),
    status,
    progress,
    order: maxOrder + 1,
    createdAt: nowIso(),
    updatedAt: nowIso(),
  };
  state.tasks.push(task);

  if (track.status !== 'superseded') {
    recomputeTrackStatusFromTasks(state, track);
  }
  const assignedSub = state.agents.find((a) => a.id === task.assignedAgentId && a.role === 'sub');
  if (assignedSub) {
    assignedSub.lifecycle = 'active';
    assignedSub.lastActiveTrackId = trackId;
  }
  store.syncAgentStatuses();
  store.broadcastState();
  return { task, track };
}

export function clearWorkspace(store) {
  const prev = store.getState();
  const master = (prev.agents || []).find((a) => a.role === 'master');
  const cleanMaster = master
    ? { ...master, status: 'idle', currentTaskId: undefined, currentTrackId: undefined }
    : {
        id: 'agent-master',
        name: '主控 Agent',
        role: 'master',
        title: '主控 · 规划与调度',
        model: prev.modelQuotas?.[0]?.model || 'unknown',
        tier: 'flagship',
        status: 'idle',
        avatarColor: '#3b82f6',
        createdAt: nowIso(),
      };

  store.state = {
    projectName: '等待主控同步当前计划',
    simulationRunning: false,
    llmConfig: prev.llmConfig,
    modelQuotas: prev.modelQuotas || [],
    agents: [cleanMaster],
    departments: [],
    commChannels: [],
    milestones: [],
    epics: [],
    tracks: [],
    tasks: [],
    revisions: [],
    masterMessages: [],
    notifications: [],
  };
  store.broadcastState();
  return store.getState();
}

export function updateSubAgentLifecycle(store, payload = {}) {
  const state = store.getState();
  const track = payload.trackId
    ? (state.tracks || []).find((t) => t.id === payload.trackId)
    : null;
  const master =
    (payload.masterId && (state.agents || []).find((a) => a.id === payload.masterId)) ||
    (track?.ownerAgentId && (state.agents || []).find((a) => a.id === track.ownerAgentId)) ||
    (state.agents || []).find((a) => a.role === 'master') ||
    state.agents?.[0];

  if (payload.addAgent?.name) {
    const nm = String(payload.addAgent.name).trim();
    if (nm) {
      const existing = (state.agents || []).find(
        (a) =>
          a.role === 'sub' &&
          a.name.toLowerCase() === nm.toLowerCase() &&
          (!master || a.ownerMasterId === master.id || a.reportsToAgentId === master.id)
      );
      if (existing) {
        existing.lifecycle = 'active';
        if (payload.trackId) existing.lastActiveTrackId = payload.trackId;
      } else {
        const deptHint = payload.addAgent.dept || 'execution';
        const isRev = deptHint === 'review' || /审|review|qa/i.test(deptHint);
        const deptName =
          deptHint === 'review'
            ? '复审验收'
            : deptHint === 'execution'
            ? '执行协作'
            : deptHint;
        let dept = (state.departments || []).find((d) => d.name === deptName);
        if (!dept) {
          dept = {
            id: uid('dept'),
            name: deptName,
            kind: isRev ? 'review' : 'execution',
            color: isRev ? '#f59e0b' : '#10b981',
            description: `${deptName}（由 ${master?.name || '主控'} 实时调度）`,
          };
          state.departments.push(dept);
        }
        state.agents.push({
          id: uid('agent'),
          name: nm,
          role: 'sub',
          title: payload.addAgent.title || (isRev ? '协作成员 · 复审' : '协作成员 · 执行'),
          model: payload.addAgent.model || inferModelForClient(nm, state.modelQuotas),
          tier: isRev ? 'fast' : 'balanced',
          status: 'idle',
          avatarColor: dept.color,
          departmentId: dept.id,
          ownerMasterId: master?.id,
          lifecycle: 'active',
          lastActiveTrackId: payload.trackId,
          reportsToAgentId: master?.id,
          createdAt: nowIso(),
        });
      }
    }
  }

  const closeSet = new Set(
    (Array.isArray(payload.closeAgents) ? payload.closeAgents : []).map((s) =>
      String(s).trim().toLowerCase()
    )
  );
  const reopenSet = new Set(
    (Array.isArray(payload.reopenAgents) ? payload.reopenAgents : []).map((s) =>
      String(s).trim().toLowerCase()
    )
  );

  for (const ag of state.agents || []) {
    if (ag.role !== 'sub') continue;
    const idLow = ag.id.toLowerCase();
    const nameLow = ag.name.toLowerCase();
    if (closeSet.has(idLow) || closeSet.has(nameLow)) {
      ag.lifecycle = 'closed';
      ag.status = 'idle';
      ag.currentTaskId = undefined;
      ag.currentTrackId = undefined;
    }
    if (reopenSet.has(idLow) || reopenSet.has(nameLow)) {
      ag.lifecycle = 'active';
      if (payload.trackId) ag.lastActiveTrackId = payload.trackId;
    }
  }

  store.syncAgentStatuses();
  store.broadcastState();
  return { ok: true, agents: state.agents };
}
