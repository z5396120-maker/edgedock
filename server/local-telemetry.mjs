import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const ONE_HOUR_MS = 3_600_000;
const FIVE_HOURS_MS = 18_000_000;
const TWENTY_FOUR_HOURS_MS = 86_400_000;
const TEN_MINUTES_MS = 600_000;

const SEED_PLACEHOLDER_MODELS = new Set([
  'Claude Opus 4.6',
  'Claude Sonnet 4.6',
  'Gemini 3 Pro',
  'Claude Haiku 4.5',
  'Gemini 3 Flash',
]);

function listRecentJsonlFiles(rootDir, maxFiles, nowMs) {
  if (!rootDir || !fs.existsSync(rootDir)) return [];

  const collected = [];
  const walk = (dir) => {
    let entries;
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries) {
      const fullPath = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        walk(fullPath);
      } else if (entry.isFile() && entry.name.endsWith('.jsonl')) {
        try {
          const stat = fs.statSync(fullPath);
          collected.push({ path: fullPath, mtimeMs: stat.mtimeMs });
        } catch {
          // Ignore unreadable/vanished file
        }
      }
    }
  };

  walk(rootDir);
  if (collected.length === 0) return [];

  collected.sort((a, b) => b.mtimeMs - a.mtimeMs);
  const recent24h = collected.filter((f) => nowMs - f.mtimeMs <= TWENTY_FOUR_HOURS_MS);
  if (recent24h.length >= Math.min(4, collected.length)) {
    return recent24h.slice(0, maxFiles);
  }
  return collected.slice(0, Math.max(4, Math.min(maxFiles, collected.length)));
}

function readJsonlLines(filePath) {
  try {
    const raw = fs.readFileSync(filePath, 'utf8');
    return raw.split('\n');
  } catch {
    return [];
  }
}

function readTailLines(filePath, maxBytes = 1024 * 1024) {
  try {
    const stat = fs.statSync(filePath);
    if (!stat.isFile() || stat.size === 0) return [];
    const size = Math.min(stat.size, maxBytes);
    const start = Math.max(0, stat.size - size);
    const fd = fs.openSync(filePath, 'r');
    try {
      const buf = Buffer.allocUnsafe(size);
      fs.readSync(fd, buf, 0, size, start);
      return buf.toString('utf8').split('\n');
    } finally {
      fs.closeSync(fd);
    }
  } catch {
    return [];
  }
}

function addToHourlyBuckets(buckets, ts, nowMs, tokens) {
  const ageMs = nowMs - ts;
  if (ageMs < -60_000 || ageMs > ONE_HOUR_MS) return;
  const clampedAge = Math.max(0, ageMs);
  const bucketIdx = 5 - Math.min(5, Math.max(0, Math.floor(clampedAge / TEN_MINUTES_MS)));
  buckets[bucketIdx] += Math.round(tokens / 1000);
}

function formatDurationMs(diffMs) {
  const minsLeft = Math.max(0, Math.round(diffMs / 60_000));
  if (minsLeft === 0) return '已重置';
  const days = Math.floor(minsLeft / 1440);
  const hours = Math.floor((minsLeft % 1440) / 60);
  const mins = minsLeft % 60;
  if (days > 0) return hours > 0 ? `${days}d${hours}h` : `${days}d`;
  if (hours > 0) return mins > 0 ? `${hours}h${mins}m` : `${hours}h`;
  return `${mins}m`;
}

function formatResetCountdown(resetsAtSec, nowMs) {
  if (!resetsAtSec || !Number.isFinite(Number(resetsAtSec))) {
    return '5h 滚动窗口';
  }
  const diffMs = Number(resetsAtSec) * 1000 - nowMs;
  if (diffMs <= 0) return '已重置';
  return `${formatDurationMs(diffMs)}后重置`;
}

function formatTokensCompact(tokens) {
  const n = Number(tokens || 0);
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  return `${Math.round(n / 1000)}K`;
}

function parseCodexTelemetry(codexDir, nowMs) {
  const files = listRecentJsonlFiles(codexDir, 16, nowMs);
  if (files.length === 0) {
    return { quotas: [], primaryCodexModel: null };
  }

  const byModel = new Map();
  const ensureModel = (model) => {
    if (!byModel.has(model)) {
      byModel.set(model, {
        model,
        lastSeenMs: 0,
        usageLastHourTokens: 0,
        usageLastHourCalls: 0,
        hourlyBuckets: [0, 0, 0, 0, 0, 0],
        tokens5h: 0,
      });
    }
    return byModel.get(model);
  };

  let latestRateLimits = null;
  let latestRateTs = -1;
  let latestRateModel = null;

  for (const file of files) {
    const lines = readJsonlLines(file.path);
    let currentModel = null;
    let prevTotalTokens = -1;

    for (const line of lines) {
      const trimmed = line.trim();
      if (!trimmed) continue;
      let entry;
      try {
        entry = JSON.parse(trimmed);
      } catch {
        continue;
      }

      if (entry?.type === 'turn_context' && entry.payload?.model) {
        currentModel = String(entry.payload.model);
        const rec = ensureModel(currentModel);
        const turnTs = Date.parse(entry.timestamp || '') || file.mtimeMs;
        rec.lastSeenMs = Math.max(rec.lastSeenMs, turnTs);
        continue;
      }

      if (entry?.type === 'event_msg' && entry.payload?.type === 'token_count') {
        const ts = Date.parse(entry.timestamp || '') || file.mtimeMs;
        if (entry.payload?.rate_limits?.primary && ts >= latestRateTs) {
          latestRateLimits = entry.payload.rate_limits;
          latestRateTs = ts;
          latestRateModel = currentModel || latestRateModel;
        }

        const totalSnap = entry.payload?.info?.total_token_usage?.total_tokens;
        if (typeof totalSnap === 'number') {
          if (totalSnap <= prevTotalTokens) {
            continue;
          }
          prevTotalTokens = totalSnap;
        }

        const last = entry.payload?.info?.last_token_usage;
        if (last && currentModel) {
          const turnTokens = Number(last.input_tokens || 0) + Number(last.output_tokens || 0);
          const rec = ensureModel(currentModel);
          rec.lastSeenMs = Math.max(rec.lastSeenMs, ts);
          if (nowMs - ts <= ONE_HOUR_MS && ts <= nowMs + 60_000) {
            rec.usageLastHourTokens += turnTokens;
            rec.usageLastHourCalls += 1;
            addToHourlyBuckets(rec.hourlyBuckets, ts, nowMs, turnTokens);
          }
          if (nowMs - ts <= FIVE_HOURS_MS && ts <= nowMs + 60_000) {
            rec.tokens5h += turnTokens;
          }
        }
      }
    }
  }

  if (latestRateModel) {
    ensureModel(latestRateModel);
  }

  const sortedModels = [...byModel.values()].sort((a, b) => {
    if (b.lastSeenMs !== a.lastSeenMs) return b.lastSeenMs - a.lastSeenMs;
    return b.usageLastHourTokens - a.usageLastHourTokens;
  });
  const recentModels = sortedModels.filter((m) => nowMs - m.lastSeenMs <= TWENTY_FOUR_HOURS_MS);
  const models = recentModels.length > 0 ? recentModels : sortedModels.slice(0, 1);

  const hasOfficialLimits = latestRateLimits?.primary?.used_percent != null;
  const primaryResetsAtMs = Number(latestRateLimits?.primary?.resets_at || 0) * 1000;
  const primaryExpired = Boolean(primaryResetsAtMs && primaryResetsAtMs <= nowMs);
  const primaryRem = hasOfficialLimits
    ? primaryExpired
      ? 100
      : Math.max(0, Math.min(100, Math.round(100 - Number(latestRateLimits.primary.used_percent))))
    : null;

  const secondaryResetsAtMs = Number(latestRateLimits?.secondary?.resets_at || 0) * 1000;
  const secondaryExpired = Boolean(secondaryResetsAtMs && secondaryResetsAtMs <= nowMs);
  const secondaryRem =
    latestRateLimits?.secondary?.used_percent != null
      ? secondaryExpired
        ? 100
        : Math.max(0, Math.min(100, Math.round(100 - Number(latestRateLimits.secondary.used_percent))))
      : null;

  const quotas = models.map((m) => {
    if (hasOfficialLimits) {
      const remainingLabel =
        secondaryRem !== null ? `5h 余 ${primaryRem}% · 7d 余 ${secondaryRem}%` : `5h 余 ${primaryRem}%`;
      const resetLabel = primaryExpired
        ? '5h 已重置'
        : formatResetCountdown(latestRateLimits.primary.resets_at, nowMs);
      return {
        model: m.model,
        provider: 'OpenAI Codex (实返)',
        providerGroup: 'codex',
        quotaKind: 'provider',
        remainingPct: primaryRem,
        remainingLabel,
        resetLabel,
        usageLastHourTokens: m.usageLastHourTokens,
        usageLastHourCalls: m.usageLastHourCalls,
        hourlyBuckets: m.hourlyBuckets,
        source: 'codex-live',
        _lastSeenMs: m.lastSeenMs,
      };
    }

    return {
      model: m.model,
      provider: 'OpenAI Codex (仅实测用量)',
      providerGroup: 'codex',
      quotaKind: 'usage_only',
      remainingPct: null,
      remainingLabel: `5h ${formatTokensCompact(m.tokens5h)} tok`,
      resetLabel: '未返回剩余%',
      usageLastHourTokens: m.usageLastHourTokens,
      usageLastHourCalls: m.usageLastHourCalls,
      hourlyBuckets: m.hourlyBuckets,
      source: 'codex-live',
      _lastSeenMs: m.lastSeenMs,
    };
  });

  return {
    quotas,
    primaryCodexModel: models[0]?.model || null,
  };
}

function parseAntigravityTelemetry(brainDir, nowMs) {
  if (!brainDir || !fs.existsSync(brainDir)) {
    return { quotas: [], primaryGeminiModel: null };
  }

  let entries;
  try {
    entries = fs.readdirSync(brainDir, { withFileTypes: true });
  } catch {
    return { quotas: [], primaryGeminiModel: null };
  }

  const byModel = new Map();
  const ensureModel = (model) => {
    if (!byModel.has(model)) {
      byModel.set(model, {
        model,
        lastSeenMs: 0,
        usageLastHourTokens: 0,
        usageLastHourCalls: 0,
        hourlyBuckets: [0, 0, 0, 0, 0, 0],
        tokens5h: 0,
        quotaPct: null,
        quotaResetsAtMs: 0,
        quotaSeenMs: 0,
      });
    }
    return byModel.get(model);
  };

  const quotaRegex =
    /\[quota\]\s+model\s+([^\s]+)\s+is low on quota\s*\((\d+)%\s+remaining(?:,\s+resets at\s+([^)\s]+))?\)/i;

  const logFiles = [];
  for (const entry of entries) {
    if (!entry.isDirectory()) continue;
    const logsRoot = path.join(brainDir, entry.name, '.system_generated', 'logs');
    const fullLog = path.join(logsRoot, 'transcript_full.jsonl');
    const compactLog = path.join(logsRoot, 'transcript.jsonl');
    const target = fs.existsSync(fullLog) ? fullLog : fs.existsSync(compactLog) ? compactLog : null;
    if (!target) continue;
    try {
      const st = fs.statSync(target);
      if (nowMs - st.mtimeMs <= TWENTY_FOUR_HOURS_MS) {
        logFiles.push({ path: target, mtimeMs: st.mtimeMs });
      }
    } catch {
      // ignore
    }
  }

  logFiles.sort((a, b) => b.mtimeMs - a.mtimeMs);

  for (const file of logFiles.slice(0, 10)) {
    const lines = readTailLines(file.path, 2 * 1024 * 1024);
    for (const line of lines) {
      const trimmed = line.trim();
      if (!trimmed) continue;
      let entry;
      try {
        entry = JSON.parse(trimmed);
      } catch {
        continue;
      }

      const ts = Date.parse(entry.created_at || '') || file.mtimeMs;

      if (entry.type === 'SYSTEM_MESSAGE' && typeof entry.content === 'string' && entry.content.includes('[quota]')) {
        const m = entry.content.match(quotaRegex);
        if (m) {
          const modelName = m[1].trim();
          const pct = Math.max(0, Math.min(100, Number(m[2])));
          const resetsAtMs = m[3] ? Date.parse(m[3]) || 0 : 0;
          const rec = ensureModel(modelName);
          rec.lastSeenMs = Math.max(rec.lastSeenMs, ts);
          if (ts >= rec.quotaSeenMs) {
            rec.quotaSeenMs = ts;
            rec.quotaPct = pct;
            rec.quotaResetsAtMs = resetsAtMs;
          }
        }
        continue;
      }

      if (entry.type === 'PLANNER_RESPONSE' && typeof entry.model === 'string' && entry.model.trim()) {
        const modelName = entry.model.trim();
        const rec = ensureModel(modelName);
        rec.lastSeenMs = Math.max(rec.lastSeenMs, ts);
        const inputTok = Number(entry.input_tokens || 0);
        const outputTok = Number(entry.output_tokens || 0);
        const cacheRead = Number(entry.cache_read_tokens || 0);
        const displayTokens = inputTok + outputTok;
        const weightedTokens = displayTokens + Math.round(cacheRead * 0.1);
        if (displayTokens > 0 || cacheRead > 0) {
          if (nowMs - ts <= ONE_HOUR_MS && ts <= nowMs + 60_000) {
            rec.usageLastHourTokens += displayTokens;
            rec.usageLastHourCalls += 1;
            addToHourlyBuckets(rec.hourlyBuckets, ts, nowMs, displayTokens);
          }
          if (nowMs - ts <= FIVE_HOURS_MS && ts <= nowMs + 60_000) {
            rec.tokens5h += weightedTokens;
          }
        }
      }
    }
  }

  const sorted = [...byModel.values()].sort((a, b) => {
    const aHasQ = a.quotaPct !== null ? 1 : 0;
    const bHasQ = b.quotaPct !== null ? 1 : 0;
    if (bHasQ !== aHasQ) return bHasQ - aHasQ;
    return b.lastSeenMs - a.lastSeenMs;
  });

  const quotas = sorted.slice(0, 3).map((m) => {
    const hasLiveQuota = m.quotaPct !== null && (!m.quotaResetsAtMs || m.quotaResetsAtMs > nowMs);
    if (hasLiveQuota) {
      const resetLabel = m.quotaResetsAtMs
        ? `${formatDurationMs(m.quotaResetsAtMs - nowMs)}后重置`
        : '官方实返';
      return {
        model: m.model,
        provider: 'Google Antigravity (实返)',
        providerGroup: 'gemini',
        quotaKind: 'provider',
        remainingPct: m.quotaPct,
        remainingLabel: `官方余 ${m.quotaPct}% · ${resetLabel}`,
        resetLabel,
        usageLastHourTokens: m.usageLastHourTokens,
        usageLastHourCalls: m.usageLastHourCalls,
        hourlyBuckets: m.hourlyBuckets,
        source: 'antigravity-live',
        _lastSeenMs: m.lastSeenMs,
      };
    }

    return {
      model: m.model,
      provider: 'Google Antigravity (实测用量)',
      providerGroup: 'gemini',
      quotaKind: 'usage_only',
      remainingPct: null,
      remainingLabel: `5h ${formatTokensCompact(m.tokens5h)} tok`,
      resetLabel: '未触发低额告警',
      usageLastHourTokens: m.usageLastHourTokens,
      usageLastHourCalls: m.usageLastHourCalls,
      hourlyBuckets: m.hourlyBuckets,
      source: 'antigravity-live',
      _lastSeenMs: m.lastSeenMs,
    };
  });

  return {
    quotas,
    primaryGeminiModel: sorted[0]?.model || null,
  };
}

function parseClaudeTelemetry(claudeDir, nowMs) {
  // Scan up to 48 recent JSONL files so active multi-window & subagent logs in the 5h window are not dropped
  const files = listRecentJsonlFiles(claudeDir, 48, nowMs);
  if (files.length === 0) {
    return { quotas: [], claudeModels: [] };
  }

  const msgMap = new Map();

  for (const file of files) {
    const lines = readJsonlLines(file.path);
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
      if (!msg?.model || !msg?.usage) continue;
      const model = String(msg.model).trim();
      if (!model || model.startsWith('<')) continue;

      const u = msg.usage;
      const outputTokens = Number(u.output_tokens || 0);
      const inputTokens = Number(u.input_tokens || 0);
      const cacheCreate = Number(u.cache_creation_input_tokens || 0);
      const cacheRead = Number(u.cache_read_input_tokens || 0);
      const displayTokens = inputTokens + cacheCreate + outputTokens;
      const weightedTokens = displayTokens + Math.round(cacheRead * 0.1);
      const ts = Date.parse(entry.timestamp || '') || file.mtimeMs;
      const key = msg.id ? String(msg.id) : `${file.path}:${idx}`;

      const prev = msgMap.get(key);
      if (!prev || outputTokens > prev.outputTokens || (outputTokens === prev.outputTokens && ts > prev.ts)) {
        msgMap.set(key, {
          model,
          ts,
          outputTokens,
          displayTokens,
          weightedTokens,
        });
      }
    }
  }

  const byModel = new Map();
  for (const item of msgMap.values()) {
    if (!byModel.has(item.model)) {
      byModel.set(item.model, {
        model: item.model,
        lastSeenMs: 0,
        usageLastHourTokens: 0,
        usageLastHourCalls: 0,
        hourlyBuckets: [0, 0, 0, 0, 0, 0],
        weightedTokens5h: 0,
      });
    }
    const rec = byModel.get(item.model);
    rec.lastSeenMs = Math.max(rec.lastSeenMs, item.ts);
    if (nowMs - item.ts <= ONE_HOUR_MS && item.ts <= nowMs + 60_000) {
      rec.usageLastHourTokens += item.displayTokens;
      rec.usageLastHourCalls += 1;
      addToHourlyBuckets(rec.hourlyBuckets, item.ts, nowMs, item.displayTokens);
    }
    if (nowMs - item.ts <= FIVE_HOURS_MS && item.ts <= nowMs + 60_000) {
      rec.weightedTokens5h += item.weightedTokens;
    }
  }

  const sortedModels = [...byModel.values()].sort((a, b) => {
    if (b.lastSeenMs !== a.lastSeenMs) return b.lastSeenMs - a.lastSeenMs;
    return b.usageLastHourTokens - a.usageLastHourTokens;
  });
  const activeRecent = sortedModels.filter(
    (m) => nowMs - m.lastSeenMs <= TWENTY_FOUR_HOURS_MS && (m.weightedTokens5h > 0 || m.usageLastHourTokens > 0)
  );
  const recent24h = sortedModels.filter((m) => nowMs - m.lastSeenMs <= TWENTY_FOUR_HOURS_MS);
  const models =
    activeRecent.length > 0
      ? activeRecent
      : recent24h.length > 0
      ? recent24h
      : sortedModels.slice(0, 1);

  const quotas = models.map((m) => ({
    model: m.model,
    provider: 'Anthropic (实测用量 · 无官方%)',
    providerGroup: 'claude',
    quotaKind: 'usage_only',
    remainingPct: null,
    remainingLabel: `5h 已用 ${formatTokensCompact(m.weightedTokens5h)}`,
    resetLabel: 'Anthropic 本地未下发%',
    usageLastHourTokens: m.usageLastHourTokens,
    usageLastHourCalls: m.usageLastHourCalls,
    hourlyBuckets: m.hourlyBuckets,
    source: 'claude-live',
    _lastSeenMs: m.lastSeenMs,
  }));

  return {
    quotas,
    claudeModels: models.map((m) => m.model),
  };
}

export function collectLocalTelemetry(options = {}) {
  const customPathsPassed = Boolean(options.claudeDir || options.codexDir) && !options.brainDir;
  const {
    claudeDir = path.join(os.homedir(), '.claude', 'projects'),
    codexDir = path.join(os.homedir(), '.codex', 'sessions'),
    brainDir = customPathsPassed ? null : path.join(os.homedir(), '.gemini', 'antigravity', 'brain'),
    nowMs = Date.now(),
  } = options;

  const codex = parseCodexTelemetry(codexDir, nowMs);
  const antigravity = brainDir ? parseAntigravityTelemetry(brainDir, nowMs) : { quotas: [], primaryGeminiModel: null };
  const claude = parseClaudeTelemetry(claudeDir, nowMs);

  // Interleave 1 primary model per active provider first so the default 3-row footer shows Codex + Gemini + Claude cleanly
  const primaryPerProvider = [
    codex.quotas[0],
    antigravity.quotas[0],
    claude.quotas[0],
  ].filter(Boolean);
  const seen = new Set(primaryPerProvider.map((q) => q.model));
  const extras = [...codex.quotas.slice(1), ...antigravity.quotas.slice(1), ...claude.quotas.slice(1)].filter(
    (q) => !seen.has(q.model)
  );

  const quotas = [...primaryPerProvider, ...extras].map(({ _lastSeenMs, providerGroup, ...rest }) => rest);

  return {
    quotas,
    primaryCodexModel: codex.primaryCodexModel,
    primaryGeminiModel: antigravity.primaryGeminiModel,
    claudeModels: claude.claudeModels,
  };
}

export function syncLocalTelemetryIntoStore(store, options = {}) {
  const state = store.getState();
  const { quotas, primaryCodexModel, claudeModels } = collectLocalTelemetry(options);

  if (quotas.length === 0) {
    return { synced: false, changed: false, modelQuotas: state.modelQuotas };
  }

  const beforeSnapshot = JSON.stringify({
    modelQuotas: state.modelQuotas,
    agentModels: (state.agents || []).map((a) => [a.id, a.model]),
    llmModels: state.llmConfig?.models || null,
  });

  const headerQuotas = (state.modelQuotas || []).filter(
    (q) => q.source === 'provider-header' && q.quotaKind === 'provider'
  );
  const headerByModel = new Map(headerQuotas.map((q) => [q.model, q]));
  const mergedQuotas = quotas.map((q) => {
    const hq = headerByModel.get(q.model);
    if (!hq) return q;
    headerByModel.delete(q.model);
    return {
      ...q,
      ...hq,
      usageLastHourTokens: q.usageLastHourTokens || hq.usageLastHourTokens || 0,
      usageLastHourCalls: q.usageLastHourCalls || hq.usageLastHourCalls || 0,
      hourlyBuckets: q.hourlyBuckets?.some((n) => n > 0) ? q.hourlyBuckets : hq.hourlyBuckets,
    };
  });
  for (const hq of headerByModel.values()) {
    mergedQuotas.push(hq);
  }

  state.modelQuotas = mergedQuotas;

  const flagship =
    claudeModels.find((m) => /opus|fable/i.test(m)) || claudeModels[0] || primaryCodexModel;
  const execModel = primaryCodexModel || claudeModels[0];
  const secondaryModel =
    claudeModels.find((m) => m !== flagship) || claudeModels[0] || primaryCodexModel;

  for (const agent of state.agents || []) {
    if (!SEED_PLACEHOLDER_MODELS.has(agent.model)) continue;

    if (agent.role === 'master') {
      agent.model = flagship;
    } else if (
      agent.id === 'agent-nova' ||
      (agent.departmentId === 'dept-exec' && agent.tier === 'balanced' && agent.id !== 'agent-pixel')
    ) {
      agent.model = execModel;
    } else if (agent.id === 'agent-pixel' || agent.id === 'agent-mint') {
      agent.model = secondaryModel;
    } else if (agent.id === 'agent-spark') {
      agent.model = execModel;
    }
  }

  if (state.llmConfig?.models) {
    if (SEED_PLACEHOLDER_MODELS.has(state.llmConfig.models.flagship)) {
      state.llmConfig.models.flagship = flagship;
    }
    if (SEED_PLACEHOLDER_MODELS.has(state.llmConfig.models.balanced)) {
      state.llmConfig.models.balanced = execModel;
    }
    if (SEED_PLACEHOLDER_MODELS.has(state.llmConfig.models.fast)) {
      state.llmConfig.models.fast = secondaryModel;
    }
  }

  const afterSnapshot = JSON.stringify({
    modelQuotas: state.modelQuotas,
    agentModels: (state.agents || []).map((a) => [a.id, a.model]),
    llmModels: state.llmConfig?.models || null,
  });

  const changed = beforeSnapshot !== afterSnapshot;
  if (changed) {
    store.broadcastState();
  }

  return { synced: true, changed, modelQuotas: state.modelQuotas };
}
