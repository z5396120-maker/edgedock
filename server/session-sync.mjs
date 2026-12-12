import { execFile } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { nowIso, uid } from './store.mjs';
import { isPidAlive } from './task-watcher.mjs';

const MAX_TAIL_BYTES = 512 * 1024;
const MAX_HEAD_BYTES = 8 * 1024;

function readTailText(filePath, maxBytes = MAX_TAIL_BYTES) {
  if (!filePath || !fs.existsSync(filePath)) return '';
  const stat = fs.statSync(filePath);
  if (!stat.isFile() || stat.size === 0) return '';
  const size = Math.min(stat.size, maxBytes);
  const start = Math.max(0, stat.size - size);
  const fd = fs.openSync(filePath, 'r');
  try {
    const buf = Buffer.allocUnsafe(size);
    fs.readSync(fd, buf, 0, size, start);
    return buf.toString('utf8');
  } finally {
    fs.closeSync(fd);
  }
}

function readHeadText(filePath, maxBytes = MAX_HEAD_BYTES) {
  if (!filePath || !fs.existsSync(filePath)) return '';
  const stat = fs.statSync(filePath);
  if (!stat.isFile() || stat.size === 0) return '';
  const size = Math.min(stat.size, maxBytes);
  const fd = fs.openSync(filePath, 'r');
  try {
    const buf = Buffer.allocUnsafe(size);
    fs.readSync(fd, buf, 0, size, 0);
    return buf.toString('utf8');
  } finally {
    fs.closeSync(fd);
  }
}

export function isEphemeralTempPath(cwd) {
  if (!cwd || typeof cwd !== 'string') return false;
  return (
    /^\/(?:private\/)?var\/folders\//i.test(cwd) ||
    /^\/(?:private\/)?tmp\//i.test(cwd) ||
    /\/scratch-workspaces\//i.test(cwd)
  );
}

function cleanShortTitle(raw, fallback = '进行中任务', maxLen = 28) {
  const s = String(raw || '')
    .replace(/<[^>]+>/g, ' ')
    .replace(/^\s*["'「『]+|["'」』]+\s*$/g, '')
    .replace(/\s+/g, ' ')
    .trim();
  if (!s) return fallback;
  return s.length > maxLen ? `${s.slice(0, maxLen - 1)}…` : s;
}

function mapStepStatus(raw) {
  const s = String(raw || '').toLowerCase();
  if (s === 'done' || s === 'completed' || s === 'skipped') return 'done';
  if (s === 'in_progress' || s === 'running' || s === 'active') return 'running';
  if (s === 'failed' || s === 'blocked' || s === 'needs_input') return 'blocked';
  return 'pending';
}

export function extractConclusionMessagesFromClaudeJsonl(jsonlPath, maxMessages = 16) {
  let raw = '';
  try {
    raw = readTailText(jsonlPath);
  } catch {
    return [];
  }
  if (!raw) return [];

  const items = [];
  const assistantById = new Map();
  const lines = raw.split('\n');

  for (let idx = 0; idx < lines.length; idx++) {
    const trimmed = lines[idx].trim();
    if (!trimmed) continue;
    let entry;
    try {
      entry = JSON.parse(trimmed);
    } catch {
      continue;
    }

    const msg = entry?.message;
    if (!msg || !msg.role) continue;
    const ts = entry.timestamp || nowIso();

    if (msg.role === 'user') {
      let text = '';
      if (typeof msg.content === 'string') {
        text = msg.content.trim();
      } else if (Array.isArray(msg.content)) {
        text = msg.content
          .filter((b) => b && b.type === 'text' && typeof b.text === 'string')
          .map((b) => b.text.trim())
          .filter(Boolean)
          .join('\n');
      }
      if (!text) continue;
      if (/^<(command-|system-|local-command)/i.test(text)) continue;

      items.push({
        externalId: `claude-u:${entry.uuid || idx}`,
        role: 'user',
        content: text.slice(0, 800),
        timestamp: ts,
      });
      continue;
    }

    if (msg.role === 'assistant') {
      const blocks = Array.isArray(msg.content) ? msg.content : [];
      // Skip intermediate tool-calling turns; keep conclusion-only text turns
      if (blocks.some((b) => b?.type === 'tool_use')) continue;

      const text = blocks
        .filter((b) => b && b.type === 'text' && typeof b.text === 'string')
        .map((b) => b.text.trim())
        .filter(Boolean)
        .join('\n');
      if (!text) continue;

      const key = msg.id ? String(msg.id) : String(entry.uuid || idx);
      const extId = `claude-a:${key}`;
      const existing = assistantById.get(extId);
      if (!existing) {
        const rec = {
          externalId: extId,
          role: 'master',
          kind: 'brief',
          content: text.slice(0, 1200),
          timestamp: ts,
        };
        assistantById.set(extId, rec);
        items.push(rec);
      } else if (text.length >= existing.content.length) {
        existing.content = text.slice(0, 1200);
        existing.timestamp = ts;
      }
    }
  }

  return items.slice(-maxMessages);
}

export function extractPlanFromClaudeJsonl(jsonlPath) {
  let raw = '';
  try {
    raw = readTailText(jsonlPath);
  } catch {
    return { steps: [], model: null, lastUserPrompt: '' };
  }
  if (!raw) return { steps: [], model: null, lastUserPrompt: '' };

  let steps = [];
  let model = null;
  let lastUserPrompt = '';
  const taskMap = new Map();

  for (const line of raw.split('\n')) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    let entry;
    try {
      entry = JSON.parse(trimmed);
    } catch {
      continue;
    }
    const msg = entry?.message;
    if (!msg) continue;
    if (msg.model && typeof msg.model === 'string') {
      model = msg.model;
    }
    if (msg.role === 'user') {
      let text = '';
      if (typeof msg.content === 'string') text = msg.content.trim();
      else if (Array.isArray(msg.content)) {
        text = msg.content
          .filter((b) => b && b.type === 'text' && typeof b.text === 'string')
          .map((b) => b.text.trim())
          .filter(Boolean)
          .join(' ');
      }
      if (text && !/^<(command-|system-|local-command)/i.test(text)) {
        lastUserPrompt = text;
      }
      continue;
    }
    const blocks = Array.isArray(msg.content) ? msg.content : [];
    for (const b of blocks) {
      if (b?.type !== 'tool_use') continue;
      const name = String(b.name || '');
      const input = b.input || {};

      if (name === 'mcp__ccd_turn__update_plan' && Array.isArray(input.items) && input.items.length > 0) {
        steps = input.items
          .map((it) => ({
            title: cleanShortTitle(it?.content || it?.title, '执行步骤', 42),
            status: mapStepStatus(it?.status),
          }))
          .filter((s) => s.title);
      } else if (name === 'TodoWrite' && Array.isArray(input.todos) && input.todos.length > 0) {
        steps = input.todos
          .map((it) => ({
            title: cleanShortTitle(it?.content || it?.title, '执行步骤', 42),
            status: mapStepStatus(it?.status),
          }))
          .filter((s) => s.title);
      } else if (name === 'TaskCreate' && (input.subject || input.description)) {
        const key = String(b.id || taskMap.size + 1);
        taskMap.set(key, {
          title: cleanShortTitle(input.subject || input.description, '执行步骤', 42),
          status: 'pending',
        });
      } else if (name === 'TaskUpdate' && input.taskId) {
        const existing = taskMap.get(String(input.taskId));
        if (existing) {
          if (input.status) existing.status = mapStepStatus(input.status);
          if (input.subject) existing.title = cleanShortTitle(input.subject, existing.title, 42);
        }
      }
    }
  }

  if (steps.length === 0 && taskMap.size > 0) {
    steps = Array.from(taskMap.values()).slice(-12);
  }
  return { steps: steps.slice(0, 12), model, lastUserPrompt };
}

function findJsonlForSession(projectsDir, sessionId) {
  if (!projectsDir || !sessionId || !fs.existsSync(projectsDir)) return null;
  const targetName = `${sessionId}.jsonl`;
  const stack = [projectsDir];
  while (stack.length > 0) {
    const dir = stack.pop();
    let entries;
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const entry of entries) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        stack.push(full);
      } else if (entry.isFile() && entry.name === targetName) {
        return full;
      }
    }
  }
  return null;
}

export function listActiveClaudeSessions({
  sessionsDir = path.join(os.homedir(), '.claude', 'sessions'),
  projectsDir = path.join(os.homedir(), '.claude', 'projects'),
  maxSessions = 12,
  includeEphemeral = false,
} = {}) {
  if (!sessionsDir || !fs.existsSync(sessionsDir)) return [];

  let entries;
  try {
    entries = fs.readdirSync(sessionsDir, { withFileTypes: true });
  } catch {
    return [];
  }

  const byId = new Map();
  const nowMs = Date.now();
  for (const entry of entries) {
    if (!entry.isFile() || !entry.name.endsWith('.json')) continue;
    try {
      const parsed = JSON.parse(fs.readFileSync(path.join(sessionsDir, entry.name), 'utf8'));
      if (!parsed?.sessionId) continue;
      const cwd = typeof parsed.cwd === 'string' ? parsed.cwd : undefined;
      if (!includeEphemeral && isEphemeralTempPath(cwd)) continue;
      const sid = String(parsed.sessionId);
      const updatedAtMs = Number(parsed.updatedAt || parsed.startedAt || 0);
      const alive = isPidAlive(parsed.pid);
      if (!alive && nowMs - updatedAtMs > 24 * 3600_000) continue;
      const rec = {
        provider: 'claude',
        sessionId: sid,
        cwd,
        name: typeof parsed.name === 'string' ? parsed.name : undefined,
        kind: typeof parsed.kind === 'string' ? parsed.kind : undefined,
        status: typeof parsed.status === 'string' ? parsed.status : alive ? 'running' : 'idle',
        updatedAtMs,
        alive,
      };
      const prev = byId.get(sid);
      if (!prev || (rec.alive && !prev.alive) || rec.updatedAtMs > prev.updatedAtMs) {
        byId.set(sid, rec);
      }
    } catch {
      // Ignore malformed session metadata
    }
  }

  const candidates = Array.from(byId.values()).sort((a, b) => {
    if (a.alive !== b.alive) return a.alive ? -1 : 1;
    const aBusy = a.status === 'busy' || a.status === 'running';
    const bBusy = b.status === 'busy' || b.status === 'running';
    if (aBusy !== bBusy) return aBusy ? -1 : 1;
    return b.updatedAtMs - a.updatedAtMs;
  });

  return candidates.slice(0, maxSessions).map((s) => ({
    provider: s.provider,
    sessionId: s.sessionId,
    cwd: s.cwd,
    name: s.name,
    kind: s.kind,
    status: s.status,
    alive: s.alive,
    updatedAt: s.updatedAtMs ? new Date(s.updatedAtMs).toISOString() : nowIso(),
    jsonlPath: findJsonlForSession(projectsDir, s.sessionId),
  }));
}

export function findActiveClaudeSession(options = {}) {
  const list = listActiveClaudeSessions(options);
  return list[0] || null;
}

function extractUserRequestText(content) {
  const raw = String(content || '');
  const m = raw.match(/<USER_REQUEST>\s*([\s\S]*?)\s*<\/USER_REQUEST>/i);
  return (m ? m[1] : raw).trim();
}

export function parseAntigravityTranscript(jsonlPath, mtimeMs = Date.now()) {
  const head = readHeadText(jsonlPath);
  const firstLine = head.split('\n')[0]?.trim();
  if (!firstLine) return null;
  let first;
  try {
    first = JSON.parse(firstLine);
  } catch {
    return null;
  }
  // Only promote top-level user conversations (skip subagent/internal transcripts)
  if (first?.type !== 'USER_INPUT' || first?.source !== 'USER_EXPLICIT') {
    return null;
  }

  const raw = readTailText(jsonlPath);
  if (!raw) return null;

  let model = 'gemini-4-neon-high';
  let steps = [];
  let focus = '';
  let lastUserPrompt = extractUserRequestText(first.content);
  let lastStepType = '';
  let lastHadToolCalls = false;
  const messages = [];

  for (const line of raw.split('\n')) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    let entry;
    try {
      entry = JSON.parse(trimmed);
    } catch {
      continue;
    }

    const ts = entry.created_at || nowIso();
    lastStepType = entry.type || lastStepType;

    if (entry.type === 'USER_INPUT' && entry.source === 'USER_EXPLICIT') {
      const text = extractUserRequestText(entry.content);
      if (text) {
        lastUserPrompt = text;
        messages.push({
          externalId: `agy-u:${entry.step_index ?? messages.length}`,
          role: 'user',
          content: text.slice(0, 800),
          timestamp: ts,
        });
      }
      lastHadToolCalls = false;
      continue;
    }

    if (entry.type === 'PLANNER_RESPONSE') {
      if (entry.model && typeof entry.model === 'string') {
        model = entry.model;
      }
      const toolCalls = Array.isArray(entry.tool_calls) ? entry.tool_calls : [];
      lastHadToolCalls = toolCalls.length > 0;
      for (const tc of toolCalls) {
        if (tc?.name === 'update_steps' && tc?.args?.steps) {
          try {
            const parsedSteps =
              typeof tc.args.steps === 'string' ? JSON.parse(tc.args.steps) : tc.args.steps;
            if (Array.isArray(parsedSteps) && parsedSteps.length > 0) {
              steps = parsedSteps
                .map((st) => ({
                  title: cleanShortTitle(st?.title, '执行步骤', 42),
                  status: mapStepStatus(st?.status),
                }))
                .filter((s) => s.title);
            }
          } catch {
            // ignore malformed step json
          }
        } else if (tc?.name === 'update_focus' && tc?.args?.focus) {
          focus = String(tc.args.focus).trim();
        }
      }
      if (!lastHadToolCalls && typeof entry.content === 'string' && entry.content.trim()) {
        messages.push({
          externalId: `agy-a:${entry.step_index ?? messages.length}`,
          role: 'master',
          kind: 'brief',
          content: entry.content.trim().slice(0, 1200),
          timestamp: ts,
        });
      }
    }
  }

  const ageMs = Date.now() - mtimeMs;
  const hasRunningStep = steps.some((s) => s.status === 'running');
  const isBusy =
    ageMs < 90_000 &&
    (lastHadToolCalls || lastStepType === 'USER_INPUT' || hasRunningStep);

  return {
    model,
    steps: steps.slice(0, 12),
    focus,
    lastUserPrompt,
    status: isBusy ? 'busy' : 'idle',
    alive: ageMs < 45 * 60_000,
    messages: messages.slice(-12),
  };
}

export function listActiveAntigravitySessions({
  brainDir = path.join(os.homedir(), '.gemini', 'antigravity', 'brain'),
  maxAgeMs = 45 * 60_000,
  maxSessions = 4,
} = {}) {
  if (!brainDir || !fs.existsSync(brainDir)) return [];
  let entries;
  try {
    entries = fs.readdirSync(brainDir, { withFileTypes: true });
  } catch {
    return [];
  }

  const nowMs = Date.now();
  const candidates = [];
  for (const entry of entries) {
    if (!entry.isDirectory()) continue;
    const logPath = path.join(brainDir, entry.name, '.system_generated', 'logs', 'transcript.jsonl');
    if (!fs.existsSync(logPath)) continue;
    let stat;
    try {
      stat = fs.statSync(logPath);
    } catch {
      continue;
    }
    if (nowMs - stat.mtimeMs > maxAgeMs) continue;
    const parsed = parseAntigravityTranscript(logPath, stat.mtimeMs);
    if (!parsed) continue;
    candidates.push({
      provider: 'antigravity',
      sessionId: `agy-${entry.name}`,
      rawConversationId: entry.name,
      name: cleanShortTitle(parsed.focus || parsed.lastUserPrompt, 'Antigravity 对话', 22),
      title: cleanShortTitle(
        parsed.focus ||
          String(parsed.lastUserPrompt || '').split(/[。！？\n]/)[0] ||
          parsed.lastUserPrompt,
        'Antigravity 当前任务',
        26
      ),
      model: parsed.model,
      status: parsed.status,
      alive: parsed.alive,
      updatedAtMs: stat.mtimeMs,
      updatedAt: new Date(stat.mtimeMs).toISOString(),
      jsonlPath: logPath,
      steps: parsed.steps,
      messages: parsed.messages,
    });
  }

  candidates.sort((a, b) => b.updatedAtMs - a.updatedAtMs);
  return candidates.slice(0, maxSessions);
}

export function parseCodexRollout(jsonlPath, mtimeMs = Date.now()) {
  const head = readHeadText(jsonlPath, 16 * 1024);
  const firstLine = head.split('\n')[0]?.trim();
  if (!firstLine) return null;
  let meta;
  try {
    meta = JSON.parse(firstLine);
  } catch {
    return null;
  }
  if (meta?.type !== 'session_meta' || !meta?.payload) return null;
  // Skip child subagent rollouts
  if (meta.payload.parent_thread_id) return null;
  const cwd = typeof meta.payload.cwd === 'string' ? meta.payload.cwd : undefined;
  const sessionId = String(meta.payload.id || meta.payload.session_id || path.basename(jsonlPath, '.jsonl'));

  const raw = readTailText(jsonlPath);
  if (!raw) return null;

  let steps = [];
  let lastUserPrompt = '';
  let lastEventType = '';
  const messages = [];

  for (const line of raw.split('\n')) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    let entry;
    try {
      entry = JSON.parse(trimmed);
    } catch {
      continue;
    }
    const ts = entry.timestamp || nowIso();
    const p = entry.payload || {};
    lastEventType = `${entry.type}:${p.type || ''}`;

    if (entry.type === 'response_item' && p.type === 'function_call' && p.name === 'update_plan') {
      try {
        const args = typeof p.arguments === 'string' ? JSON.parse(p.arguments) : p.arguments;
        const list = Array.isArray(args?.plan) ? args.plan : [];
        if (list.length > 0) {
          steps = list
            .map((it) => ({
              title: cleanShortTitle(it?.step || it?.title, '执行步骤', 42),
              status: mapStepStatus(it?.status),
            }))
            .filter((s) => s.title);
        }
      } catch {
        // ignore
      }
    } else if (entry.type === 'response_item' && p.type === 'message') {
      const text = Array.isArray(p.content)
        ? p.content
            .filter((c) => typeof c?.text === 'string')
            .map((c) => c.text.trim())
            .filter(Boolean)
            .join('\n')
        : '';
      if (!text) continue;
      if (p.role === 'user' && !/^<(environment_context|instructions|permissions)/i.test(text)) {
        lastUserPrompt = text;
        messages.push({
          externalId: `codex-u:${entry.ordinal ?? messages.length}`,
          role: 'user',
          content: text.slice(0, 800),
          timestamp: ts,
        });
      } else if (p.role === 'assistant') {
        messages.push({
          externalId: `codex-a:${entry.ordinal ?? messages.length}`,
          role: 'master',
          kind: 'brief',
          content: text.slice(0, 1200),
          timestamp: ts,
        });
      }
    }
  }

  const ageMs = Date.now() - mtimeMs;
  const isBusy = ageMs < 60_000 && lastEventType !== 'event_msg:task_complete';
  return {
    provider: 'codex',
    sessionId: `codex-${sessionId}`,
    cwd,
    name: cwd ? path.basename(cwd) : cleanShortTitle(lastUserPrompt, 'Codex', 20),
    title: cleanShortTitle(lastUserPrompt, cwd ? `${path.basename(cwd)} 任务` : 'Codex 任务', 34),
    model: 'gpt-5.4-codex',
    status: isBusy ? 'busy' : 'idle',
    alive: ageMs < 45 * 60_000,
    updatedAtMs: mtimeMs,
    updatedAt: new Date(mtimeMs).toISOString(),
    jsonlPath,
    steps: steps.slice(0, 12),
    messages: messages.slice(-12),
  };
}

export function listActiveCodexSessions({
  codexSessionsDir = path.join(os.homedir(), '.codex', 'sessions'),
  maxAgeMs = 45 * 60_000,
  maxSessions = 4,
  includeEphemeral = false,
} = {}) {
  if (!codexSessionsDir || !fs.existsSync(codexSessionsDir)) return [];

  const nowMs = Date.now();
  const candidates = [];
  const stack = [codexSessionsDir];
  while (stack.length > 0) {
    const dir = stack.pop();
    let entries;
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const entry of entries) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        stack.push(full);
      } else if (entry.isFile() && entry.name.endsWith('.jsonl')) {
        let stat;
        try {
          stat = fs.statSync(full);
        } catch {
          continue;
        }
        if (nowMs - stat.mtimeMs > maxAgeMs) continue;
        const parsed = parseCodexRollout(full, stat.mtimeMs);
        if (!parsed) continue;
        if (!includeEphemeral && isEphemeralTempPath(parsed.cwd)) continue;
        candidates.push(parsed);
      }
    }
  }

  candidates.sort((a, b) => b.updatedAtMs - a.updatedAtMs);
  return candidates.slice(0, maxSessions);
}

function matchSessionToTrack(state, session) {
  const activeTracks = (state.tracks || []).filter((t) => t.status !== 'superseded');
  if (activeTracks.length === 0) return null;

  // 1. Exact sessionId match on track or owner master
  const bySid = activeTracks.find((tr) => {
    if (tr.sessionId && tr.sessionId === session.sessionId) return true;
    const owner = (state.agents || []).find((a) => a.id === tr.ownerAgentId);
    return Boolean(owner?.sessionId && owner.sessionId === session.sessionId);
  });
  if (bySid) return bySid;

  // 2. Match by exact cwd (prefer matching provider + most recently updated)
  if (session.cwd) {
    const norm = (p) => String(p || '').replace(/\/+$/, '');
    const sCwd = norm(session.cwd);
    const cwdMatches = activeTracks
      .filter((tr) => {
        const owner = (state.agents || []).find((a) => a.id === tr.ownerAgentId);
        const tCwd = norm(tr.cwd || owner?.cwd);
        if (!tCwd || tCwd !== sCwd || tr.sessionId) return false;
        if (session.provider === 'claude') {
          return /claude/i.test(`${owner?.name || ''} ${tr.description || ''}`);
        }
        if (session.provider === 'codex') {
          return /codex|gpt/i.test(`${owner?.name || ''} ${owner?.model || ''} ${tr.description || ''}`);
        }
        return true;
      })
      .sort((a, b) => Date.parse(b.updatedAt || '') - Date.parse(a.updatedAt || ''));
    if (cwdMatches.length > 0) return cwdMatches[0];
  }

  // 3. Fallback: if only one unbound Claude track exists and this is the top Claude session, bind it cleanly
  if (session.provider === 'claude') {
    const unboundClaude = activeTracks.filter((tr) => {
      if (tr.sessionId) return false;
      const owner = (state.agents || []).find((a) => a.id === tr.ownerAgentId);
      return /claude/i.test(`${owner?.name || ''} ${tr.description || ''}`);
    });
    if (unboundClaude.length === 1) return unboundClaude[0];
  }

  return null;
}

function buildMasterDisplayName(session) {
  if (session.provider === 'antigravity') {
    return 'Antigravity';
  }
  if (session.provider === 'codex') {
    const suffix = session.name ? cleanShortTitle(session.name, '', 14) : '';
    return suffix ? `Codex · ${suffix}` : 'Codex';
  }
  const suffix = session.name
    ? cleanShortTitle(session.name, '', 14)
    : session.cwd
    ? cleanShortTitle(path.basename(session.cwd), '', 14)
    : '';
  return suffix ? `Claude · ${suffix}` : 'Claude Code';
}

function ensureMilestoneAndEpic(state) {
  state.milestones = state.milestones || [];
  state.epics = state.epics || [];
  let ms = state.milestones[0];
  if (!ms) {
    ms = {
      id: 'ms-auto',
      code: 'M1',
      title: '自动同步主线',
      order: 1,
      status: 'active',
    };
    state.milestones.push(ms);
  }
  let epic = state.epics[0];
  if (!epic) {
    epic = {
      id: 'epic-auto',
      milestoneId: ms.id,
      code: 'E1',
      title: '多端并发会话',
      order: 1,
    };
    state.epics.push(epic);
  }
  return { ms, epic };
}

function syncStepsOntoTrack(state, track, ownerId, extractedSteps, sessionBusy) {
  if (!Array.isArray(extractedSteps) || extractedSteps.length === 0) {
    return false;
  }
  state.tasks = state.tasks || [];
  const existing = state.tasks
    .filter((t) => t.trackId === track.id && t.status !== 'cancelled')
    .sort((a, b) => (a.order || 0) - (b.order || 0));

  const nextSignature = extractedSteps.map((s) => `${s.title}|${s.status}`).join('\n');
  const prevSignature = existing.map((t) => `${t.title}|${t.status}`).join('\n');
  if (nextSignature === prevSignature && existing.length === extractedSteps.length) {
    return false;
  }

  // Replace passive tasks cleanly while preserving track ID & order
  state.tasks = state.tasks.filter((t) => t.trackId !== track.id);
  const ts = nowIso();
  extractedSteps.forEach((st, idx) => {
    const status = st.status;
    const progress = status === 'done' ? 100 : status === 'running' ? 55 : status === 'blocked' ? 50 : 0;
    state.tasks.push({
      id: `task-auto-${track.id.slice(-8)}-${idx + 1}`,
      trackId: track.id,
      title: st.title,
      detail: st.title,
      status,
      progress,
      assignedAgentId: ownerId,
      order: idx + 1,
      createdAt: ts,
      updatedAt: ts,
      ...(status === 'running' ? { startedAt: ts } : {}),
      ...(status === 'done' ? { completedAt: ts } : {}),
    });
  });

  const allDone = extractedSteps.every((s) => s.status === 'done');
  const hasBlocked = extractedSteps.some((s) => s.status === 'blocked');
  track.status = hasBlocked
    ? 'needs_input'
    : allDone && !sessionBusy
    ? 'done'
    : 'running';
  track.updatedAt = ts;
  return true;
}

function autoUpsertPassiveTrack(state, session) {
  // Only auto-create tracks for genuinely interactive or live sessions
  if (session.provider === 'claude' && !session.alive) return null;
  if (session.provider === 'claude' && session.kind && session.kind !== 'interactive') return null;

  state.agents = state.agents || [];
  state.tracks = state.tracks || [];
  state.tasks = state.tasks || [];

  const ts = nowIso();
  let master = state.agents.find(
    (a) => a.role === 'master' && a.sessionId && a.sessionId === session.sessionId
  );
  const desiredName = buildMasterDisplayName(session);
  const desiredModel =
    session.model ||
    (session.provider === 'antigravity'
      ? 'gemini-4-neon-high'
      : session.provider === 'codex'
      ? 'gpt-5.4-codex'
      : 'claude-opus-4-6');
  const isBusy = session.status === 'busy' || session.status === 'running';

  if (!master) {
    const color =
      session.provider === 'antigravity'
        ? '#10b981'
        : session.provider === 'codex'
        ? '#3b82f6'
        : '#a855f7';
    master = {
      id: `agent-auto-${session.provider}-${session.sessionId.replace(/[^a-z0-9]/gi, '').slice(0, 10)}`,
      name: desiredName,
      role: 'master',
      title: `${session.provider === 'antigravity' ? 'Antigravity' : session.provider === 'codex' ? 'Codex' : 'Claude'} 自动同步主控`,
      tier: 'architect',
      model: desiredModel,
      status: isBusy ? 'working' : 'idle',
      lifecycle: 'active',
      sessionId: session.sessionId,
      sessionKey: `auto:${session.sessionId}`,
      ...(session.cwd ? { cwd: session.cwd } : {}),
      avatarColor: color,
      autoSynced: true,
    };
    state.agents.push(master);
  }

  const { epic } = ensureMilestoneAndEpic(state);
  const nextCodeNum = state.tracks.length + 1;
  const trackTitle = cleanShortTitle(
    session.title || session.name || (session.cwd ? path.basename(session.cwd) : desiredName),
    desiredName,
    34
  );
  const track = {
    id: `track-auto-${session.sessionId.replace(/[^a-z0-9]/gi, '').slice(0, 10)}`,
    epicId: epic.id,
    lineageId: `lineage-auto-${session.sessionId.replace(/[^a-z0-9]/gi, '').slice(0, 10)}`,
    version: 1,
    code: `T${nextCodeNum}`,
    title: trackTitle,
    description: `自动发现的 ${session.provider} 实时会话（无需手动调用 MCP）`,
    status: isBusy ? 'running' : 'done',
    ownerAgentId: master.id,
    sessionId: session.sessionId,
    sessionKey: `auto:${session.sessionId}`,
    ...(session.cwd ? { cwd: session.cwd } : {}),
    autoSynced: true,
    createdAt: session.updatedAt || ts,
    updatedAt: session.updatedAt || ts,
    logs: [],
  };
  state.tracks.push(track);

  const initialSteps =
    Array.isArray(session.steps) && session.steps.length > 0
      ? session.steps
      : [
          {
            title: cleanShortTitle(session.name || trackTitle, '当前会话执行中', 36),
            status: isBusy ? 'running' : 'done',
          },
        ];
  syncStepsOntoTrack(state, track, master.id, initialSteps, isBusy);

  return track;
}

export function syncHarnessSessionIntoStore(store, options = {}) {
  const customClaudeOnly =
    Boolean(options.sessionsDir || options.projectsDir) &&
    !options.brainDir &&
    !options.codexSessionsDir;
  const autoCreateTracks =
    options.autoCreateTracks !== undefined ? options.autoCreateTracks : !customClaudeOnly;

  const claudeSessions = listActiveClaudeSessions(options).map((s) => {
    const planInfo = s.jsonlPath ? extractPlanFromClaudeJsonl(s.jsonlPath) : { steps: [], model: null, lastUserPrompt: '' };
    return {
      ...s,
      model: planInfo.model || undefined,
      steps: planInfo.steps,
      title: s.name || cleanShortTitle(planInfo.lastUserPrompt, s.cwd ? path.basename(s.cwd) : 'Claude 会话', 34),
    };
  });

  const agySessions =
    options.includeAntigravity === false || customClaudeOnly
      ? []
      : listActiveAntigravitySessions({
          ...(options.brainDir ? { brainDir: options.brainDir } : {}),
          ...(options.maxAgeMs ? { maxAgeMs: options.maxAgeMs } : {}),
        });

  const codexSessions =
    options.includeCodex === false || customClaudeOnly
      ? []
      : listActiveCodexSessions({
          ...(options.codexSessionsDir ? { codexSessionsDir: options.codexSessionsDir } : {}),
          ...(options.maxAgeMs ? { maxAgeMs: options.maxAgeMs } : {}),
          ...(options.includeEphemeral !== undefined ? { includeEphemeral: options.includeEphemeral } : {}),
        });

  const sessions = [...agySessions, ...claudeSessions, ...codexSessions];
  if (sessions.length === 0) {
    return { synced: false, changed: false, count: 0 };
  }

  const state = store.getState();
  const prevSessionsJson = JSON.stringify(state.harnessSessions || []);
  const nextSessions = sessions.map((s) => ({
    provider: s.provider,
    sessionId: s.sessionId,
    cwd: s.cwd,
    name: s.name,
    status: s.status,
    alive: s.alive,
    updatedAt: s.updatedAt,
  }));

  let changed = prevSessionsJson !== JSON.stringify(nextSessions);
  state.harnessSessions = nextSessions;
  state.harnessSession = nextSessions.find((s) => s.provider === 'claude') || nextSessions[0] || null;
  state.masterMessages = state.masterMessages || [];

  const existingExtIds = new Set(
    state.masterMessages.map((m) => m.externalId).filter(Boolean)
  );

  for (const session of sessions) {
    let matchedTrack = matchSessionToTrack(state, session);
    if (!matchedTrack && autoCreateTracks) {
      matchedTrack = autoUpsertPassiveTrack(state, session);
      if (matchedTrack) changed = true;
    }

    const publicSession = {
      provider: session.provider,
      sessionId: session.sessionId,
      cwd: session.cwd,
      name: session.name,
      status: session.status,
      alive: session.alive,
      updatedAt: session.updatedAt,
    };

    if (matchedTrack) {
      if (JSON.stringify(matchedTrack.harnessSession || null) !== JSON.stringify(publicSession)) {
        matchedTrack.harnessSession = publicSession;
        changed = true;
      }
      if (!matchedTrack.sessionId) {
        matchedTrack.sessionId = session.sessionId;
        changed = true;
      }
      const owner = (state.agents || []).find((a) => a.id === matchedTrack.ownerAgentId);
      if (owner) {
        if (!owner.sessionId) {
          owner.sessionId = session.sessionId;
          changed = true;
        }
        if (session.model && owner.autoSynced && owner.model !== session.model) {
          owner.model = session.model;
          changed = true;
        }
        const isBusy = session.status === 'busy' || session.status === 'running';
        if (owner.autoSynced) {
          const nextAgentStatus = isBusy ? 'working' : 'idle';
          if (owner.status !== nextAgentStatus) {
            owner.status = nextAgentStatus;
            changed = true;
          }
        }
      }

      // Continuously sync live steps for auto-discovered tracks
      if (matchedTrack.autoSynced) {
        const isBusy = session.status === 'busy' || session.status === 'running';
        const nextTitle = cleanShortTitle(
          session.title || session.name || matchedTrack.title,
          matchedTrack.title,
          34
        );
        if (nextTitle && nextTitle !== matchedTrack.title) {
          matchedTrack.title = nextTitle;
          changed = true;
        }
        if (Array.isArray(session.steps) && session.steps.length > 0) {
          if (syncStepsOntoTrack(state, matchedTrack, matchedTrack.ownerAgentId, session.steps, isBusy)) {
            changed = true;
          }
        } else {
          const desiredTrackStatus = isBusy ? 'running' : 'done';
          if (matchedTrack.status !== desiredTrackStatus) {
            matchedTrack.status = desiredTrackStatus;
            changed = true;
          }
        }
      }
    }

    // Sync conclusion messages into matched track (or top Claude session when workspace has <=1 track)
    const shouldSyncMsgs =
      Boolean(matchedTrack) || ((state.tracks || []).length <= 1 && session === sessions[0]);
    if (!shouldSyncMsgs) continue;

    const extracted =
      session.provider === 'claude'
        ? session.jsonlPath
          ? extractConclusionMessagesFromClaudeJsonl(session.jsonlPath, 12)
          : []
        : Array.isArray(session.messages)
        ? session.messages
        : [];

    for (const item of extracted) {
      const scopedExtId = `${session.sessionId.slice(0, 8)}:${item.externalId}`;
      if (existingExtIds.has(scopedExtId) || existingExtIds.has(item.externalId)) continue;
      const itemMs = Date.parse(item.timestamp || '') || Date.now();
      const dupRecent = state.masterMessages.some(
        (m) =>
          m.role === item.role &&
          (matchedTrack ? m.relatedTrackId === matchedTrack.id : true) &&
          m.content.trim() === item.content.trim() &&
          Math.abs((Date.parse(m.timestamp || '') || 0) - itemMs) <= 120_000
      );
      if (dupRecent) continue;

      state.masterMessages.push({
        id: uid('msg'),
        externalId: scopedExtId,
        source: 'harness-sync',
        sessionId: session.sessionId,
        ...(matchedTrack ? { relatedTrackId: matchedTrack.id } : {}),
        role: item.role,
        kind: item.kind,
        content: item.content,
        timestamp: item.timestamp,
      });
      existingExtIds.add(scopedExtId);
      changed = true;
    }
  }

  const activeSessionIds = new Set(sessions.map((s) => s.sessionId));
  for (const agent of state.agents || []) {
    if (agent.autoSynced && agent.sessionId && !activeSessionIds.has(agent.sessionId) && agent.status === 'working') {
      agent.status = 'idle';
      changed = true;
    }
  }
  for (const tr of state.tracks || []) {
    if (tr.autoSynced && tr.sessionId && !activeSessionIds.has(tr.sessionId) && tr.status === 'running') {
      tr.status = 'done';
      changed = true;
    }
  }

  if (state.masterMessages.length > 120) {
    state.masterMessages = state.masterMessages.slice(-120);
  }

  if (changed) {
    store.broadcastState();
  }
  return {
    synced: true,
    changed,
    count: nextSessions.length,
    harnessSession: state.harnessSession,
    harnessSessions: state.harnessSessions,
  };
}

function findClaudeBin() {
  const dirs = (process.env.PATH || '').split(path.delimiter).filter(Boolean);
  const localBin = path.join(os.homedir(), '.local', 'bin');
  if (!dirs.includes(localBin)) dirs.unshift(localBin);
  for (const dir of dirs) {
    const full = path.join(dir, 'claude');
    try {
      fs.accessSync(full, fs.constants.X_OK);
      if (fs.statSync(full).isFile()) return full;
    } catch {
      // Not found
    }
  }
  return null;
}

export async function forwardChatToClaudeSession(harnessSession, message, options = {}) {
  if (!harnessSession?.sessionId || process.env.VIBEPLAN_DISABLE_WAKE === '1') {
    return { mode: 'unavailable' };
  }

  const liveSessions = listActiveClaudeSessions(options);
  const live = liveSessions.find((s) => s.sessionId === harnessSession.sessionId);
  if (live && live.status !== 'idle') {
    return {
      mode: 'busy',
      reason: `主控会话 ${harnessSession.sessionId.slice(0, 8)} 正在执行中，消息已转入通信总线防冲突`,
    };
  }

  const claudeBin = findClaudeBin();
  if (!claudeBin) {
    return { mode: 'unavailable' };
  }

  const safeCwd =
    harnessSession.cwd &&
    fs.existsSync(harnessSession.cwd) &&
    fs.statSync(harnessSession.cwd).isDirectory()
      ? harnessSession.cwd
      : process.cwd();

  return await new Promise((resolve) => {
    execFile(
      claudeBin,
      [
        '--resume',
        harnessSession.sessionId,
        '-p',
        message,
        '--append-system-prompt',
        '若是新功能或新任务且需求尚未完全明确：先用通俗语言复述用户想要的效果，再把不明确的地方挨个追问确认，全部明确后再开始动手；进入执行阶段后只输出最终结论（改动文件、量化验证数据或明确阻塞），严禁输出中间思考、寒暄或过程复述。',
      ],
      {
        cwd: safeCwd,
        timeout: 120_000,
        maxBuffer: 1024 * 1024,
      },
      (err, stdout, stderr) => {
        if (err) {
          resolve({
            mode: 'failed',
            error: String(stderr || err.message || err).trim().slice(0, 300),
          });
          return;
        }
        resolve({
          mode: 'resumed',
          reply: String(stdout || '').trim().slice(0, 2000),
        });
      }
    );
  });
}
