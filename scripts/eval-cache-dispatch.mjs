#!/usr/bin/env node
/**
 * 0-Token Empirical Evaluation & Pre-Execution Noise Sensitivity Benchmark
 * for VibePlan Studio's v4 Cache-Aware Multi-Agent Dispatch Model.
 *
 * Reads ONLY aggregate token/timestamp statistics from local Claude Code logs
 * (zero code/prompt content inspected or printed).
 */
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

// The dispatch cost model lives in the Rust backend; call it through `vibeplan debug`.
const VIBEPLAN_BIN = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  '../backend/target/release/vibeplan'
);
function backendDebug(what, payload) {
  const out = execFileSync(VIBEPLAN_BIN, ['debug', what], {
    input: JSON.stringify(payload),
    encoding: 'utf8',
  });
  return JSON.parse(out);
}
const priceFactorCache = new Map();
function getModelPriceFactor(model, provider = '') {
  const key = `${model}\u0000${provider}`;
  if (!priceFactorCache.has(key)) {
    priceFactorCache.set(key, backendDebug('price-factor', { model, provider }));
  }
  return priceFactorCache.get(key);
}
const computeV4DispatchCosts = (options) => backendDebug('dispatch-costs', options);

const CLAUDE_DIR = process.env.VIBEPLAN_EVAL_CLAUDE_DIR || path.join(os.homedir(), '.claude', 'projects');
const COMPACTION_CEILING = 180_000;

function walkJsonl(dir, out = []) {
  if (!fs.existsSync(dir)) return out;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) walkJsonl(full, out);
    else if (entry.isFile() && entry.name.endsWith('.jsonl')) out.push(full);
  }
  return out;
}

function median(arr, fallback = 0) {
  if (!arr.length) return fallback;
  const s = [...arr].sort((a, b) => a - b);
  const mid = Math.floor(s.length / 2);
  return s.length % 2 ? s[mid] : (s[mid - 1] + s[mid]) / 2;
}

function parseTurns(filePath) {
  const lines = fs.readFileSync(filePath, 'utf8').split('\n').filter(Boolean);
  const seen = new Set();
  const turns = [];
  for (const line of lines) {
    if (!line.includes('"usage"')) continue;
    let obj;
    try { obj = JSON.parse(line); } catch { continue; }
    const msg = obj?.message;
    if (!msg || msg.role !== 'assistant' || !msg.usage) continue;
    const msgId = msg.id || obj.uuid;
    if (msgId && seen.has(msgId)) continue;
    if (msgId) seen.add(msgId);
    const u = msg.usage;
    const input = Number(u.input_tokens || 0);
    const cacheWrite = Number(u.cache_creation_input_tokens || 0);
    const cacheRead = Number(u.cache_read_input_tokens || 0);
    const output = Number(u.output_tokens || 0);
    const totalContext = input + cacheWrite + cacheRead;
    if (totalContext === 0 && output === 0) continue;
    const factor = getModelPriceFactor(msg.model || 'claude-opus', 'anthropic');
    turns.push({
      ts: Date.parse(obj.timestamp || '') || 0,
      model: msg.model || 'claude-opus',
      factor,
      input,
      cacheWrite,
      cacheRead,
      output,
      totalContext,
      eqInputOnly: (input + 1.25 * cacheWrite + 0.1 * cacheRead) * factor,
    });
  }
  return turns;
}

// Deterministic PRNG (Mulberry32) for reproducible Monte Carlo noise sensitivity
function mulberry32(seed) {
  let a = seed >>> 0;
  return function () {
    a |= 0;
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function fitCalibration(trainSubs) {
  const full = trainSubs.filter((s) => s.hasFullTools);
  const light = trainSubs.filter((s) => !s.hasFullTools);
  const warmFull = full.filter((s) => s.isWarmPrefix);
  const coldFull = full.filter((s) => !s.isWarmPrefix);
  return {
    p0Full: Math.round(median(full.map((s) => s.p0), 49_500)),
    p0Light: Math.round(median(light.map((s) => s.p0), 4_200)),
    warmTurn1Cost: Math.round(
      median(warmFull.map((s) => 0.1 * s.firstCacheRead + 1.25 * Math.max(0, s.p0 - s.firstCacheRead)), 21_800)
    ),
    coldTurn1Cost: Math.round(median(coldFull.map((s) => 1.25 * s.p0), 62_000)),
    alpha: +median(trainSubs.filter((s) => s.D > 5_000).map((s) => s.fillRatio), 0.62).toFixed(2),
    summaryShort: Math.round(median(trainSubs.filter((s) => s.turns <= 12).map((s) => Math.min(s.finalOutput, 1500)), 720)),
    summaryLong: Math.round(median(trainSubs.filter((s) => s.turns > 12).map((s) => Math.min(s.finalOutput, 1500)), 1450)),
  };
}

const files = walkJsonl(CLAUDE_DIR);
const subFiles = files.filter((f) => f.includes(`${path.sep}subagents${path.sep}`));
const mainMap = new Map();
for (const f of files) {
  if (f.includes(`${path.sep}subagents${path.sep}`)) continue;
  const turns = parseTurns(f);
  if (turns.length) mainMap.set(path.basename(f, '.jsonl'), turns);
}

const subs = [];
for (const f of subFiles) {
  const turns = parseTurns(f);
  if (!turns.length) continue;
  const first = turns[0];
  const last = turns[turns.length - 1];
  const totalCacheWrite = turns.reduce((s, t) => s + t.cacheWrite, 0);
  const totalEqInput = turns.reduce((s, t) => s + t.eqInputOnly, 0);
  const coldWrite = first.cacheWrite + first.input;
  const p0 = first.totalContext;
  const D = Math.max(Math.max(0, last.totalContext - first.totalContext), totalCacheWrite - coldWrite, 0);
  const effD = Math.min(D, COMPACTION_CEILING);
  const avgCtx = turns.reduce((s, t) => s + t.totalContext, 0) / turns.length;
  const fillRatio = effD > 0 ? Math.min(1.0, Math.max(0.2, (avgCtx - p0) / effD)) : 0.62;

  const parentDir = path.basename(path.dirname(path.dirname(f)));
  const parentTurns = mainMap.get(parentDir) || null;
  let realCMain = 30_000;
  let realRAfter = 10;
  let parentModel = 'claude-opus';
  if (parentTurns && first.ts > 0) {
    let idx = 0;
    while (idx < parentTurns.length && parentTurns[idx].ts <= first.ts) idx++;
    const prev = parentTurns[Math.max(0, idx - 1)];
    realCMain = prev ? prev.totalContext : parentTurns[0].totalContext;
    realRAfter = Math.max(0, parentTurns.length - idx);
    parentModel = prev?.model || parentTurns[0].model;
  }

  subs.push({
    model: first.model,
    parentModel,
    turns: turns.length,
    p0,
    hasFullTools: p0 > 15_000,
    firstCacheRead: first.cacheRead,
    isWarmPrefix: first.cacheRead > 10_000,
    D,
    effD,
    fillRatio,
    finalOutput: last.output,
    totalEqInput,
    realCMain,
    realRAfter,
  });
}

if (subs.length === 0) {
  console.log(JSON.stringify({ error: 'No local sub-agent logs found', claudeDir: CLAUDE_DIR }));
  process.exit(0);
}

// 1. Pre-execution Estimation Noise Sensitivity (5-fold CV, 20 Monte Carlo trials per noise level)
const noiseLevels = [0.0, 0.2, 0.35, 0.5];
const sensitivityReport = {};

for (const regime of [
  { name: 'real_parent_matched', getEnv: (s) => ({ cMain: s.realCMain, rAfter: s.realRAfter, parentModel: s.parentModel }) },
  { name: 'stress_light_30k_R2', getEnv: () => ({ cMain: 30_000, rAfter: 2, parentModel: 'claude-opus' }) },
  { name: 'stress_mid_80k_R10', getEnv: () => ({ cMain: 80_000, rAfter: 10, parentModel: 'claude-opus' }) },
]) {
  sensitivityReport[regime.name] = {};
  for (const noise of noiseLevels) {
    const trials = noise === 0 ? 1 : 20;
    const rng = mulberry32(42 + Math.round(noise * 1000));
    let totalEval = 0;
    let totalMatch = 0;
    let totalChosen = 0;
    let totalOracle = 0;
    let totalAlwaysSolo = 0;

    for (let tr = 0; tr < trials; tr++) {
      for (let fold = 0; fold < 5; fold++) {
        const train = subs.filter((_, idx) => idx % 5 !== fold);
        const test = subs.filter((_, idx) => idx % 5 === fold);
        const cal = fitCalibration(train);

        for (const sub of test) {
          const { cMain, rAfter, parentModel } = regime.getEnv(sub);
          const parentFactor = getModelPriceFactor(parentModel, 'anthropic');
          const actualSub = sub.totalEqInput + parentFactor * 1.25 * Math.min(sub.finalOutput, 1500);
          const actualSolo =
            parentFactor *
            (1.25 * sub.D +
              0.1 * (cMain + sub.fillRatio * sub.effD) * Math.max(0, sub.turns - 1) +
              0.1 * sub.effD * rAfter);
          const actualSubCheaper = actualSub < actualSolo;

          // Inject multiplicative pre-execution estimation error in [1 - noise, 1 + noise]
          const dNoise = 1 + (rng() * 2 - 1) * noise;
          const tNoise = 1 + (rng() * 2 - 1) * noise;
          const estD = Math.max(500, sub.D * dNoise);
          const estT = Math.max(1, Math.round(sub.turns * tNoise));

          const pred = computeV4DispatchCosts({
            cMain,
            rAfter,
            estDirtyTokens: estD,
            estTurns: estT,
            parentModel,
            parentProvider: 'anthropic',
            subModel: sub.model,
            subProvider: 'anthropic',
            isWarmPrefix: sub.isWarmPrefix,
            hasFullTools: sub.hasFullTools,
            calibration: cal,
          });

          totalEval++;
          if (pred.recommendSub === actualSubCheaper) totalMatch++;
          totalChosen += pred.recommendSub ? actualSub : actualSolo;
          totalOracle += Math.min(actualSub, actualSolo);
          totalAlwaysSolo += actualSolo;
        }
      }
    }

    sensitivityReport[regime.name][`noise_pm_${Math.round(noise * 100)}pct`] = {
      accuracyPct: +((totalMatch / totalEval) * 100).toFixed(2),
      regretVsOraclePct: +(((totalChosen - totalOracle) / totalOracle) * 100).toFixed(3),
      savingsVsAlwaysSoloPct: +(((totalAlwaysSolo - totalChosen) / totalAlwaysSolo) * 100).toFixed(1),
    };
  }
}

console.log(JSON.stringify({
  samples: subs.length,
  sensitivityReport,
}, null, 2));
