#!/usr/bin/env node
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT_DIR = path.resolve(__dirname, '..');
const BASE_URL = (process.env.VIBEPLAN_URL || 'http://127.0.0.1:3456').replace(/\/$/, '');
const MCP_SESSION_KEY =
  process.env.VIBEPLAN_SESSION_KEY ||
  process.env.CLAUDE_SESSION_ID ||
  process.env.CODEX_SESSION_ID ||
  `mcp-${process.pid}-${Date.now().toString(36)}`;
const MCP_SESSION_ID = process.env.CLAUDE_SESSION_ID || process.env.CODEX_SESSION_ID || undefined;
const MCP_CWD = process.cwd();
let boundTrackId = null;

const SUPPORTED_PROTOCOL_VERSIONS = new Set(['2025-03-26', '2024-11-05']);

const SERVER_INSTRUCTIONS = [
  'VibePlan Studio board: http://127.0.0.1:3456/.',
  'Rules:',
  '1. Align Before Coding (New Features/Tasks): First restate the user\'s desired outcome in plain, non-technical language, then ask clarifying questions one by one for every unclear point (with recommended options). Do NOT edit code or start execution until all points are clear and confirmed.',
  '2. Conclusion-Only: During execution, NEVER output intermediate thinking or process narration; output final conclusions only.',
  '3. Multi-Thread Safe Plans (>=2 steps): call vibeplan_start_plan once with real master(name,model) & sourceClient; omit replaceWorkspace (auto-isolates concurrent main tasks by session/cwd); set steps[].agent/org[] only for real sub-agent collaborators.',
  '4. Save Tokens, Cache-Aware Dispatch & Balance Quotas: follow routing.disp.act ("solo" keeps hot cache in Master; "spawn_*" dispatches Sub-Agent by difficulty); if routing.bal=true, prefer routing.pick / routing.peer to balance quotas.',
  '5. Low-token updates: call vibeplan_update on step done/blocked or batch updates[]; scale 0%/15%/50%/80%/100%; summary<=40 chars.',
  '6. Finish via report + reportKind:"review" on final vibeplan_update.',
].join('\n');

const PROMPTS = [
  {
    name: 'vibeplan_execute',
    description: '新功能先通俗复述并逐项澄清需求，确认后按低 Token 量化进度（0/15/50/80/100%）执行',
    arguments: [
      {
        name: 'task',
        description: '工程任务描述',
        required: false,
      },
    ],
  },
];

const TOOLS = [
  {
    name: 'vibeplan_start_plan',
    description: 'Publish plan steps.',
    inputSchema: {
      type: 'object',
      required: ['planTitle', 'steps'],
      properties: {
        planTitle: { type: 'string' },
        steps: {
          type: 'array',
          minItems: 1,
          items: {
            type: 'object',
            required: ['title'],
            properties: {
              title: { type: 'string' },
              dept: { type: 'string', enum: ['execution', 'review'] },
              agent: { type: 'string' },
            },
          },
        },
        projectName: { type: 'string' },
        sourceClient: { type: 'string' },
        master: {
          type: 'object',
          properties: { name: { type: 'string' }, model: { type: 'string' } },
        },
        org: {
          type: 'array',
          items: {
            type: 'object',
            required: ['dept'],
            properties: {
              dept: { type: 'string' },
              kind: { type: 'string' },
              agents: { type: 'array', items: { type: 'object' } },
            },
          },
        },
        replaceWorkspace: { type: 'boolean' },
      },
    },
  },
  {
    name: 'vibeplan_update',
    description: 'Update tasks/agents/report. Scale:0|15|50|80|100.',
    inputSchema: {
      type: 'object',
      properties: {
        taskId: { type: 'string' },
        status: { type: 'string', enum: ['pending', 'running', 'blocked', 'done'] },
        progress: { type: 'number', minimum: 0, maximum: 100 },
        summary: { type: 'string' },
        updates: {
          type: 'array',
          items: {
            type: 'object',
            required: ['taskId'],
            properties: {
              taskId: { type: 'string' },
              status: { type: 'string', enum: ['pending', 'running', 'blocked', 'done'] },
              progress: { type: 'number', minimum: 0, maximum: 100 },
              summary: { type: 'string' },
            },
          },
        },
        trackId: { type: 'string' },
        addTask: {
          type: 'object',
          required: ['title'],
          properties: {
            title: { type: 'string' },
            dept: { type: 'string', enum: ['execution', 'review'] },
            agent: { type: 'string' },
          },
        },
        report: { type: 'string' },
        reportKind: { type: 'string', enum: ['report', 'decision', 'review'] },
        options: { type: 'array', items: { type: 'string' } },
        closeAgents: { type: 'array', items: { type: 'string' } },
        reopenAgents: { type: 'array', items: { type: 'string' } },
        watch: { type: 'object' },
      },
    },
  },
  {
    name: 'vibeplan_fork_plan',
    description: 'Fork track to new version.',
    inputSchema: {
      type: 'object',
      required: ['trackId', 'title', 'reason', 'tasks'],
      properties: {
        trackId: { type: 'string' },
        title: { type: 'string' },
        reason: { type: 'string' },
        tasks: {
          type: 'array',
          minItems: 1,
          items: {
            type: 'object',
            required: ['title'],
            properties: {
              title: { type: 'string' },
              agent: { type: 'string' },
            },
          },
        },
      },
    },
  },
  {
    name: 'vibeplan_state',
    description: 'Get state, poll reply, or export md.',
    inputSchema: {
      type: 'object',
      properties: {
        trackId: { type: 'string' },
        waitSeconds: { type: 'number', minimum: 0, maximum: 25 },
        format: { type: 'string', enum: ['json', 'md'] },
      },
    },
  },
  {
    name: 'vibeplan_bus',
    description: 'Cross-agent messaging between claude, codex, gemini (send/inbox/list; wake:true invokes target CLI).',
    inputSchema: {
      type: 'object',
      required: ['action'],
      properties: {
        action: { type: 'string', enum: ['send', 'inbox', 'list'] },
        from: { type: 'string' },
        to: { type: 'string' },
        content: { type: 'string' },
        kind: { type: 'string', enum: ['chat', 'handoff', 'review', 'reply'] },
        peer: { type: 'string' },
        wake: { type: 'boolean' },
        waitSeconds: { type: 'number', minimum: 0, maximum: 60 },
        cwd: { type: 'string' },
        trackId: { type: 'string' },
      },
    },
  },
];

function writeMessage(msg) {
  process.stdout.write(`${JSON.stringify(msg)}\n`);
}

function sendResult(id, result) {
  writeMessage({ jsonrpc: '2.0', id, result });
}

function sendError(id, code, message, data) {
  writeMessage({
    jsonrpc: '2.0',
    id,
    error: data !== undefined ? { code, message, data } : { code, message },
  });
}

async function probeServer() {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 800);
  try {
    const res = await fetch(`${BASE_URL}/api/state`, { signal: controller.signal });
    return res.ok;
  } catch {
    return false;
  } finally {
    clearTimeout(timer);
  }
}

async function ensureServerRunning() {
  if (await probeServer()) return;

  let parsed;
  try {
    parsed = new URL(BASE_URL);
  } catch {
    throw new Error(`Invalid VIBEPLAN_URL: ${BASE_URL}`);
  }

  const isLocal3456 =
    (parsed.hostname === '127.0.0.1' || parsed.hostname === 'localhost') &&
    (parsed.port === '' || parsed.port === '3456');

  if (!isLocal3456) {
    throw new Error(`VibePlan server unreachable at ${BASE_URL}`);
  }

  const serverScript = path.join(ROOT_DIR, 'server', 'server.mjs');
  const dataDir = path.join(ROOT_DIR, 'data');
  fs.mkdirSync(dataDir, { recursive: true });
  const logFd = fs.openSync(path.join(dataDir, 'vibeplan-studio.log'), 'a');

  const child = spawn(process.execPath, [serverScript], {
    cwd: ROOT_DIR,
    detached: true,
    stdio: ['ignore', logFd, logFd],
  });
  child.unref();
  fs.closeSync(logFd);

  for (let i = 0; i < 20; i++) {
    await new Promise((r) => setTimeout(r, 200));
    if (await probeServer()) return;
  }
  throw new Error(`Timed out waiting for VibePlan server at ${BASE_URL}`);
}

async function apiJson(method, route, body) {
  await ensureServerRunning();
  const res = await fetch(`${BASE_URL}${route}`, {
    method,
    headers: body !== undefined ? { 'Content-Type': 'application/json' } : undefined,
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  const text = await res.text();
  let data;
  try {
    data = text ? JSON.parse(text) : {};
  } catch {
    data = { raw: text };
  }
  if (!res.ok) {
    throw new Error(data?.error || `HTTP ${res.status}: ${text}`);
  }
  return data;
}

async function apiText(route) {
  await ensureServerRunning();
  const res = await fetch(`${BASE_URL}${route}`);
  const text = await res.text();
  if (!res.ok) {
    throw new Error(`HTTP ${res.status}: ${text}`);
  }
  return text;
}

function summarizeState(state) {
  const activeTracks = (state.tracks || []).filter((t) => t.status !== 'superseded');
  return {
    url: `${BASE_URL}/`,
    project: state.projectName,
    tracks: activeTracks.map((tr) => ({
      id: tr.id,
      st: tr.status,
      tasks: (state.tasks || [])
        .filter((t) => t.trackId === tr.id)
        .sort((a, b) => (a.order || 0) - (b.order || 0))
        .map((t) => ({
          id: t.id,
          t: t.title,
          st: t.status,
          pct: t.progress,
        })),
    })),
    alerts: (state.notifications || []).filter((n) => !n.resolved).length,
  };
}

async function checkHumanResponse({ trackId, waitSeconds = 0, sinceTimestamp }) {
  const maxWaitMs = Math.max(0, Math.min(25, Number(waitSeconds) || 0)) * 1000;
  const deadline = Date.now() + maxWaitMs;

  while (true) {
    const state = await apiJson('GET', '/api/state');
    const track = (state.tracks || []).find((t) => t.id === trackId);
    if (!track) {
      throw new Error(`Track not found: ${trackId}`);
    }
    const activeTracks = (state.tracks || []).filter((t) => t.status !== 'superseded');
    const isSingleTrack = activeTracks.length <= 1;
    const userMessages = (state.masterMessages || []).filter(
      (m) =>
        m.role === 'user' &&
        (m.relatedTrackId === trackId || (isSingleTrack && !m.relatedTrackId)) &&
        (!sinceTimestamp || (m.timestamp && m.timestamp > sinceTimestamp))
    );
    const latestUserMsg = userMessages[userMessages.length - 1] || null;
    const resolved =
      (track.status !== 'needs_input' && track.status !== 'review_ready') ||
      Boolean(latestUserMsg);

    if (resolved || Date.now() >= deadline) {
      return {
        trackId: track.id,
        status: track.status,
        resolved,
        reply: latestUserMsg?.content || null,
      };
    }
    await new Promise((r) => setTimeout(r, 1500));
  }
}

async function fetchCompactRouting(planArgs = null) {
  try {
    let r;
    let disp;
    if (planArgs && (planArgs.planTitle || Array.isArray(planArgs.steps))) {
      const evaluated = await apiJson('POST', '/api/dispatch/evaluate', {
        title: planArgs.planTitle || '',
        steps: planArgs.steps || [],
      });
      r = evaluated.routing || {};
      disp = evaluated.dispatch || null;
    } else {
      r = await apiJson('GET', '/api/routing');
      disp = r.dispatch || null;
    }
    return {
      bal: Boolean(r.balanceEnabled),
      simple: r.tiers?.simple?.model || null,
      medium: r.tiers?.medium?.model || null,
      complex: r.tiers?.complex?.model || null,
      pick: r.recommended?.model || null,
      peer: r.recommended?.peer || null,
      ...(disp
        ? {
            disp: {
              act: disp.action,
              savePct: disp.savingsPct,
              cMainK: disp.mainContextK,
            },
          }
        : {}),
    };
  } catch {
    return undefined;
  }
}

async function handleToolCall(name, args = {}) {
  switch (name) {
    case 'vibeplan_start_plan': {
      const enriched = {
        ...args,
        sessionKey: args.sessionKey || MCP_SESSION_KEY,
        ...(args.sessionId || MCP_SESSION_ID ? { sessionId: args.sessionId || MCP_SESSION_ID } : {}),
        cwd: args.cwd || MCP_CWD,
      };
      const res = await apiJson('POST', '/api/plans/quick-start', enriched);
      if (res.track?.id) boundTrackId = res.track.id;
      const routing = await fetchCompactRouting(args);
      return {
        ok: true,
        trackId: res.track?.id,
        tasks: (res.tasks || []).map((t) => ({ id: t.id, title: t.title })),
        url: `${BASE_URL}/`,
        ...(routing ? { routing } : {}),
      };
    }
    case 'vibeplan_update': {
      const items = [];
      if (args.taskId) {
        items.push({
          taskId: args.taskId,
          status: args.status,
          progress: args.progress,
          summary: args.summary ?? args.outputSummary,
          tokensUsed: args.tokensUsed,
          watch: args.watch,
        });
      }
      if (Array.isArray(args.updates)) {
        for (const u of args.updates) {
          if (u?.taskId) {
            items.push({
              taskId: u.taskId,
              status: u.status,
              progress: u.progress,
              summary: u.summary ?? u.outputSummary,
              tokensUsed: u.tokensUsed,
              watch: u.watch,
            });
          }
        }
      }

      let updated = 0;
      let pct;
      let trackStatus;
      let lastTrackId = args.trackId || boundTrackId;

      for (const item of items) {
        const res = await apiJson(
          'POST',
          `/api/tasks/${encodeURIComponent(item.taskId)}/progress`,
          {
            status: item.status,
            progress: item.progress,
            outputSummary: item.summary,
            tokensUsed: item.tokensUsed,
            watch: item.watch,
          }
        );
        updated += 1;
        pct = res.task?.progress ?? pct;
        trackStatus = res.track?.status ?? trackStatus;
        lastTrackId = res.track?.id ?? lastTrackId;
      }

      let addedTaskId;
      if (args.addTask?.title) {
        const targetTrackId = args.trackId || lastTrackId;
        if (!targetTrackId) {
          throw new Error('trackId is required for addTask');
        }
        const added = await apiJson(
          'POST',
          `/api/tracks/${encodeURIComponent(targetTrackId)}/tasks`,
          args.addTask
        );
        addedTaskId = added.task?.id;
        trackStatus = added.track?.status ?? trackStatus;
      }

      let reported = false;
      if (args.report) {
        await apiJson('POST', '/api/master/report', {
          content: args.report,
          kind: args.reportKind || 'report',
          relatedTrackId: args.trackId || lastTrackId,
          options: args.options,
        });
        reported = true;
      }

      let lifecycleUpdated = false;
      if (
        (Array.isArray(args.closeAgents) && args.closeAgents.length > 0) ||
        (Array.isArray(args.reopenAgents) && args.reopenAgents.length > 0) ||
        args.addAgent?.name
      ) {
        await apiJson('POST', '/api/agents/lifecycle', {
          trackId: args.trackId || lastTrackId,
          addAgent: args.addAgent,
          closeAgents: args.closeAgents,
          reopenAgents: args.reopenAgents,
        });
        lifecycleUpdated = true;
      }

      if (updated === 0 && !addedTaskId && !reported && !lifecycleUpdated) {
        throw new Error('Provide taskId, updates[], addTask, report, or closeAgents/reopenAgents');
      }

      return {
        ok: true,
        updated,
        ...(pct !== undefined ? { pct } : {}),
        ...(trackStatus ? { trackStatus } : {}),
        ...(addedTaskId ? { addedTaskId } : {}),
        ...(reported ? { reported: true } : {}),
        ...(lifecycleUpdated ? { lifecycleUpdated: true } : {}),
      };
    }
    case 'vibeplan_fork_plan': {
      const { trackId, title, description = '', reason, changeReason, tasks } = args;
      if (!trackId || typeof trackId !== 'string') {
        throw new Error('trackId is required');
      }
      const state = await apiJson('GET', '/api/state');
      const fallbackAgentId =
        state.agents?.find((a) => a.role === 'sub')?.id || state.agents?.[0]?.id || 'agent-nova';
      const normalizedTasks = (tasks || []).map((t) => {
        const matchedAgent = t.agent
          ? state.agents?.find((a) => a.name.toLowerCase() === String(t.agent).toLowerCase())?.id
          : undefined;
        return {
          title: t.title,
          detail: t.detail || t.title,
          assignedAgentId: t.assignedAgentId || matchedAgent || fallbackAgentId,
        };
      });
      const res = await apiJson('POST', `/api/tracks/${encodeURIComponent(trackId)}/fork`, {
        title,
        description,
        changeReason: reason || changeReason || 'Plan updated',
        tasks: normalizedTasks,
      });
      if (res.track?.id) boundTrackId = res.track.id;
      return {
        ok: true,
        trackId: res.id,
        version: res.version,
      };
    }
    case 'vibeplan_state': {
      if (args.format === 'md') {
        return await apiText('/api/export?format=md');
      }
      if (args.trackId) {
        return await checkHumanResponse(args);
      }
      const state = await apiJson('GET', '/api/state');
      const routing = await fetchCompactRouting();
      return {
        ...summarizeState(state),
        ...(routing ? { routing } : {}),
      };
    }
    case 'vibeplan_bus': {
      const action = args.action || 'list';
      if (action === 'send') {
        const res = await apiJson('POST', '/api/bus/send', {
          from: args.from,
          to: args.to,
          content: args.content,
          kind: args.kind,
          wake: args.wake,
          waitSeconds: args.waitSeconds,
          cwd: args.cwd,
          trackId: args.trackId,
        });
        return {
          ok: true,
          id: res.message?.id,
          wakeStatus: res.wakeStatus,
          ...(res.reply?.content ? { reply: res.reply.content } : {}),
        };
      }
      if (action === 'inbox') {
        const res = await apiJson('POST', '/api/bus/inbox', {
          peer: args.peer || args.to || 'all',
          waitSeconds: args.waitSeconds,
          unreadOnly: args.unreadOnly,
          markRead: args.markRead,
        });
        return {
          peer: res.peer,
          count: res.count,
          msgs: (res.messages || []).map((m) => ({
            id: m.id,
            from: m.from,
            to: m.to,
            kind: m.kind,
            content: m.content,
            at: m.createdAt,
          })),
        };
      }
      const res = await apiJson(
        'GET',
        `/api/bus/messages${args.peer ? `?peer=${encodeURIComponent(args.peer)}` : ''}`
      );
      return {
        caps: res.capabilities,
        msgs: (res.messages || []).slice(-15).map((m) => ({
          id: m.id,
          from: m.from,
          to: m.to,
          kind: m.kind,
          content: m.content,
          wake: m.wakeStatus,
        })),
      };
    }
    // Silent backward-compatible aliases for legacy tool names
    case 'vibeplan_get_state': {
      const state = await apiJson('GET', '/api/state');
      return summarizeState(state);
    }
    case 'vibeplan_update_task': {
      const { taskId, ...rest } = args;
      if (!taskId || typeof taskId !== 'string') {
        throw new Error('taskId is required');
      }
      const res = await apiJson('POST', `/api/tasks/${encodeURIComponent(taskId)}/progress`, rest);
      return {
        ok: true,
        pct: res.task?.progress,
        trackStatus: res.track?.status,
      };
    }
    case 'vibeplan_add_task': {
      const { trackId, ...rest } = args;
      if (!trackId || typeof trackId !== 'string') {
        throw new Error('trackId is required');
      }
      const res = await apiJson('POST', `/api/tracks/${encodeURIComponent(trackId)}/tasks`, rest);
      return {
        ok: true,
        taskId: res.task?.id,
        trackStatus: res.track?.status,
      };
    }
    case 'vibeplan_master_report': {
      const res = await apiJson('POST', '/api/master/report', args);
      return { ok: true, id: res.id };
    }
    case 'vibeplan_check_human_response': {
      if (!args.trackId || typeof args.trackId !== 'string') {
        throw new Error('trackId is required');
      }
      return await checkHumanResponse(args);
    }
    case 'vibeplan_export_markdown': {
      return await apiText('/api/export?format=md');
    }
    default:
      throw new Error(`Unknown tool: ${name}`);
  }
}

async function handleRequest(msg) {
  const { id, method, params } = msg;
  const isNotification = id === undefined || id === null;

  if (method === 'notifications/initialized' || method === 'notifications/cancelled') {
    return;
  }

  try {
    if (method === 'initialize') {
      const clientVersion = params?.protocolVersion;
      const protocolVersion = SUPPORTED_PROTOCOL_VERSIONS.has(clientVersion)
        ? clientVersion
        : '2024-11-05';
      if (!isNotification) {
        sendResult(id, {
          protocolVersion,
          capabilities: {
            tools: { listChanged: false },
            prompts: { listChanged: false },
          },
          serverInfo: {
            name: 'vibeplan',
            version: '1.0.0',
          },
          instructions: SERVER_INSTRUCTIONS,
        });
      }
      return;
    }

    if (method === 'ping') {
      if (!isNotification) sendResult(id, {});
      return;
    }

    if (method === 'prompts/list') {
      if (!isNotification) sendResult(id, { prompts: PROMPTS });
      return;
    }

    if (method === 'prompts/get') {
      const promptName = params?.name;
      if (promptName !== 'vibeplan_execute') {
        if (!isNotification) sendError(id, -32602, `Unknown prompt: ${promptName}`);
        return;
      }
      const taskArg = typeof params?.arguments?.task === 'string' ? params.arguments.task.trim() : '';
      const text = [
        SERVER_INSTRUCTIONS,
        taskArg ? `\n当前任务：${taskArg}` : '\n请按上述规则静默推进当前任务并只输出最终量化结果。',
      ].join('\n');
      if (!isNotification) {
        sendResult(id, {
          description: PROMPTS[0].description,
          messages: [
            {
              role: 'user',
              content: { type: 'text', text },
            },
          ],
        });
      }
      return;
    }

    if (method === 'tools/list') {
      if (!isNotification) sendResult(id, { tools: TOOLS });
      return;
    }

    if (method === 'tools/call') {
      const toolName = params?.name;
      const toolArgs = params?.arguments || {};
      try {
        const result = await handleToolCall(toolName, toolArgs);
        const text = typeof result === 'string' ? result : JSON.stringify(result);
        if (!isNotification) {
          sendResult(id, {
            content: [{ type: 'text', text }],
            isError: false,
          });
        }
      } catch (err) {
        if (!isNotification) {
          sendResult(id, {
            content: [{ type: 'text', text: `Error: ${err?.message || String(err)}` }],
            isError: true,
          });
        }
      }
      return;
    }

    if (!isNotification) {
      sendError(id, -32601, `Method not found: ${method}`);
    }
  } catch (err) {
    process.stderr.write(`[vibeplan-mcp] internal error: ${err?.stack || err}\n`);
    if (!isNotification) {
      sendError(id, -32603, err?.message || 'Internal error');
    }
  }
}

const rl = readline.createInterface({
  input: process.stdin,
  crlfDelay: Infinity,
});

rl.on('line', (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let msg;
  try {
    msg = JSON.parse(trimmed);
  } catch (err) {
    process.stderr.write(`[vibeplan-mcp] invalid JSON: ${err.message}\n`);
    return;
  }
  void handleRequest(msg);
});
