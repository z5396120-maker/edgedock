import { describe, it, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { spawn, execFile, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PROJECT_ROOT = path.resolve(__dirname, '..');
const EDGEDOCK_BIN = path.join(PROJECT_ROOT, 'backend/target/release/edgedock');
// The backend speaks the machine's language; these checks expect its Chinese strings.
process.env.EDGEDOCK_LANG = 'zh';
const TEST_PORT = 3469;

// Runs one backend collector in isolation (`edgedock debug <what>`): JSON in on stdin, JSON out.
function debugCall(what, payload) {
  const out = execFileSync(EDGEDOCK_BIN, ['debug', what], {
    input: JSON.stringify(payload ?? {}),
    encoding: 'utf8',
    maxBuffer: 32 * 1024 * 1024,
  });
  return JSON.parse(out);
}
const collectLocalTelemetry = (options) => debugCall('telemetry', options);
const extractConclusionMessagesFromClaudeJsonl = (jsonlPath, max) =>
  debugCall('conclusions', { path: jsonlPath, max });
// Mirrors the old in-process call: mutates `fakeStore`'s state object with the synced result.
function syncHarnessSessionIntoStore(fakeStore, options) {
  const state = fakeStore.getState();
  const out = debugCall('session-sync', { state, options });
  for (const key of Object.keys(state)) delete state[key];
  Object.assign(state, out.state);
  return out.result;
}
const BASE_URL = `http://127.0.0.1:${TEST_PORT}`;

const TMP_DATA_FILE = path.join(
  os.tmpdir(),
  `edgedock-e2e-${process.pid}-${Date.now()}.json`
);
const TMP_PEERS_FILE = path.join(
  os.tmpdir(),
  `edgedock-peers-e2e-${process.pid}-${Date.now()}.json`
);

let serverProc = null;
let serverLogs = '';

async function waitForServerReady(url, timeoutMs = 10000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (serverProc && serverProc.exitCode !== null) {
      throw new Error(
        `Isolated server exited prematurely with code ${serverProc.exitCode}.\nLogs:\n${serverLogs}`
      );
    }
    try {
      const res = await fetch(`${url}/api/state`);
      if (res.status === 200) {
        return;
      }
    } catch {
      // Server not listening yet
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(`Timed out waiting for server at ${url}.\nLogs:\n${serverLogs}`);
}

async function apiJson(method, pathname, body) {
  const res = await fetch(`${BASE_URL}${pathname}`, {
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
  return { status: res.status, headers: res.headers, data };
}

function runCli(args) {
  return new Promise((resolve, reject) => {
    execFile(
      EDGEDOCK_BIN,
      args,
      {
        cwd: PROJECT_ROOT,
        env: {
          ...process.env,
          EDGEDOCK_URL: BASE_URL,
        },
        timeout: 10000,
      },
      (err, stdout, stderr) => {
        if (err) {
          err.message = `${err.message}\nstdout: ${stdout}\nstderr: ${stderr}`;
          reject(err);
          return;
        }
        resolve({ stdout, stderr });
      }
    );
  });
}

function createSseReader(response) {
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let buffer = '';

  return {
    async nextEvent(timeoutMs = 5000) {
      const deadline = Date.now() + timeoutMs;
      while (true) {
        const sepIdx = buffer.indexOf('\n\n');
        if (sepIdx !== -1) {
          const rawBlock = buffer.slice(0, sepIdx);
          buffer = buffer.slice(sepIdx + 2);
          const lines = rawBlock.split('\n');
          // Ignore keepalive comments
          if (lines.every((l) => l.startsWith(':') || l === '')) {
            continue;
          }
          let event = 'message';
          const dataLines = [];
          for (const line of lines) {
            if (line.startsWith('event:')) {
              event = line.slice('event:'.length).trim();
            } else if (line.startsWith('data:')) {
              dataLines.push(line.slice('data:'.length).trim());
            }
          }
          const rawData = dataLines.join('\n');
          return {
            event,
            data: rawData ? JSON.parse(rawData) : null,
          };
        }

        const remaining = deadline - Date.now();
        if (remaining <= 0) {
          throw new Error('Timed out waiting for SSE event');
        }

        const chunkPromise = reader.read();
        const timeoutPromise = new Promise((_, reject) =>
          setTimeout(() => reject(new Error('Timed out reading SSE stream')), remaining)
        );
        const { value, done } = await Promise.race([chunkPromise, timeoutPromise]);
        if (done) {
          throw new Error('SSE stream closed unexpectedly');
        }
        buffer += decoder.decode(value, { stream: true });
      }
    },
    async nextEventOfType(expectedEvent, timeoutMs = 5000) {
      const deadline = Date.now() + timeoutMs;
      while (true) {
        const remaining = deadline - Date.now();
        if (remaining <= 0) {
          throw new Error(`Timed out waiting for SSE event "${expectedEvent}"`);
        }
        const ev = await this.nextEvent(remaining);
        if (ev.event === expectedEvent) {
          return ev;
        }
      }
    },
    async close() {
      try {
        await reader.cancel();
      } catch {
        // Ignore cancellation error
      }
    },
  };
}

describe('EdgeDock E2E Verification (Isolated Port 3469)', () => {
  before(async () => {
    serverProc = spawn(EDGEDOCK_BIN, ['serve'], {
      cwd: PROJECT_ROOT,
      env: {
        ...process.env,
        PORT: String(TEST_PORT),
        EDGEDOCK_DATA_FILE: TMP_DATA_FILE,
        EDGEDOCK_PEERS_FILE: TMP_PEERS_FILE,
        EDGEDOCK_DISABLE_WAKE: '1',
        EDGEDOCK_LANG: 'zh',
      },
      stdio: ['ignore', 'pipe', 'pipe'],
    });

    serverProc.stdout.on('data', (chunk) => {
      serverLogs += chunk.toString('utf8');
    });
    serverProc.stderr.on('data', (chunk) => {
      serverLogs += chunk.toString('utf8');
    });

    await waitForServerReady(BASE_URL);
  });

  after(async () => {
    if (serverProc && serverProc.exitCode === null) {
      const exitPromise = new Promise((resolve) => {
        serverProc.once('exit', resolve);
      });
      serverProc.kill('SIGTERM');
      const forceTimer = setTimeout(() => {
        if (serverProc && serverProc.exitCode === null) {
          serverProc.kill('SIGKILL');
        }
      }, 3000);
      await exitPromise;
      clearTimeout(forceTimer);
    }
    fs.rmSync(TMP_DATA_FILE, { force: true });
  });

  it('1. GET /api/state & GET / return HTTP 200 and valid JSON / HTML', async () => {
    const stateRes = await apiJson('GET', '/api/state');
    assert.equal(stateRes.status, 200);
    assert.match(stateRes.headers.get('content-type') || '', /application\/json/i);
    assert.equal(typeof stateRes.data.projectName, 'string');
    assert.ok(Array.isArray(stateRes.data.tracks));
    assert.ok(Array.isArray(stateRes.data.tasks));
    assert.ok(Array.isArray(stateRes.data.agents));

    const rootRes = await fetch(`${BASE_URL}/`);
    assert.equal(rootRes.status, 200);
    const rootBody = await rootRes.text();
    assert.ok(rootBody.length > 0);
    const distIndexExists = fs.existsSync(path.join(PROJECT_ROOT, 'dist', 'index.html'));
    if (distIndexExists) {
      assert.match(rootRes.headers.get('content-type') || '', /text\/html/i);
      assert.match(rootBody, /<html|<!doctype html/i);
    } else {
      assert.match(rootBody, /EdgeDock/i);
    }
  });

  it('2. POST /api/workspace/init initializes a custom project and persists it', async () => {
    const initPayload = {
      projectName: 'Isolated E2E Project',
      milestones: [
        { id: 'ms-e2e-1', title: 'M1 Core', status: 'running', order: 1 },
      ],
      epics: [
        { id: 'epic-e2e-1', milestoneId: 'ms-e2e-1', title: 'Epic E2E', order: 1 },
      ],
      tracks: [
        {
          id: 'track-e2e-1',
          epicId: 'epic-e2e-1',
          code: 'E1',
          title: 'Primary Verification Track',
          description: 'Track for isolated API/SSE/CLI verification',
          version: 1,
          lineageId: 'lineage-e2e-1',
          status: 'running',
          ownerAgentId: 'agent-spark',
          logs: [],
        },
        {
          id: 'track-e2e-2',
          epicId: 'epic-e2e-1',
          code: 'E2',
          title: 'Secondary CLI Track',
          description: 'Track for CLI progress verification',
          version: 1,
          lineageId: 'lineage-e2e-2',
          status: 'running',
          ownerAgentId: 'agent-spark',
          logs: [],
        },
      ],
      tasks: [
        {
          id: 'task-e2e-1',
          trackId: 'track-e2e-1',
          title: 'Verify SSE Live Completion',
          detail: 'Complete via /api/tasks/:id/progress',
          assignedAgentId: 'agent-spark',
          status: 'running',
          progress: 20,
          order: 1,
        },
        {
          id: 'task-e2e-2',
          trackId: 'track-e2e-2',
          title: 'Verify CLI Progress Update',
          detail: 'Update via edgedock-cli report-task',
          assignedAgentId: 'agent-spark',
          status: 'pending',
          progress: 0,
          order: 1,
        },
      ],
    };

    const res = await apiJson('POST', '/api/workspace/init', initPayload);
    assert.equal(res.status, 200);
    assert.equal(res.data.projectName, 'Isolated E2E Project');
    assert.equal(res.data.milestones.length, 1);
    assert.equal(res.data.epics.length, 1);
    assert.equal(res.data.tracks.length, 2);
    assert.equal(res.data.tasks.length, 2);

    const checkState = await apiJson('GET', '/api/state');
    assert.equal(checkState.status, 200);
    assert.equal(checkState.data.projectName, 'Isolated E2E Project');

    assert.ok(fs.existsSync(TMP_DATA_FILE), 'Temp data file should be created');
    const persisted = JSON.parse(fs.readFileSync(TMP_DATA_FILE, 'utf8'));
    assert.equal(persisted.projectName, 'Isolated E2E Project');
    assert.equal(persisted.tasks.length, 2);
  });

  it('3. GET /api/events (SSE) receives initial state AND live update on task completion', async () => {
    const controller = new AbortController();
    const sseRes = await fetch(`${BASE_URL}/api/events`, {
      signal: controller.signal,
    });
    assert.equal(sseRes.status, 200);
    assert.match(sseRes.headers.get('content-type') || '', /text\/event-stream/i);

    const sse = createSseReader(sseRes);
    try {
      const initial = await sse.nextEvent();
      assert.equal(initial.event, 'state');
      assert.equal(initial.data.projectName, 'Isolated E2E Project');

      const progressRes = await apiJson('POST', '/api/tasks/task-e2e-1/progress', {
        status: 'done',
        progress: 100,
        outputSummary: 'Completed in E2E test',
        tokensUsed: 5000,
      });
      assert.equal(progressRes.status, 200);
      assert.equal(progressRes.data.task.status, 'done');
      assert.equal(progressRes.data.task.progress, 100);
      assert.equal(progressRes.data.track.status, 'review_ready');

      const liveUpdate = await sse.nextEventOfType('state');
      assert.equal(liveUpdate.event, 'state');
      const updatedTask = liveUpdate.data.tasks.find((t) => t.id === 'task-e2e-1');
      const updatedTrack = liveUpdate.data.tracks.find((tr) => tr.id === 'track-e2e-1');
      assert.equal(updatedTask.status, 'done');
      assert.equal(updatedTask.progress, 100);
      assert.equal(updatedTrack.status, 'review_ready');
    } finally {
      await sse.close();
      controller.abort();
    }
  });

  it('4. POST /api/master/report creates a master message visible in /api/state', async () => {
    const reportRes = await apiJson('POST', '/api/master/report', {
      content: 'E2E Master status report payload',
      kind: 'report',
      relatedTrackId: 'track-e2e-1',
      pushToast: true,
    });
    assert.equal(reportRes.status, 200);
    assert.ok(reportRes.data.id);
    assert.equal(reportRes.data.role, 'master');
    assert.equal(reportRes.data.content, 'E2E Master status report payload');

    const stateRes = await apiJson('GET', '/api/state');
    assert.equal(stateRes.status, 200);
    const found = stateRes.data.masterMessages.find((m) => m.id === reportRes.data.id);
    assert.ok(found, 'Created master message should appear in /api/state');
    assert.equal(found.relatedTrackId, 'track-e2e-1');
  });

  it('6. POST /api/org/departments + POST /api/org/channels updates org & channels', async () => {
    const deptRes = await apiJson('POST', '/api/org/departments', {
      name: 'QA Automation Dept',
      kind: 'review',
      color: '#10b981',
      description: 'Automated E2E verification unit',
    });
    assert.equal(deptRes.status, 200);
    assert.ok(deptRes.data.id);
    assert.equal(deptRes.data.name, 'QA Automation Dept');
    assert.equal(deptRes.data.kind, 'review');

    const chRes = await apiJson('POST', '/api/org/channels', {
      fromId: 'agent-spark',
      toId: 'agent-atlas',
      direction: 'two_way',
      rule: 'E2E test report channel',
    });
    assert.equal(chRes.status, 200);
    assert.ok(chRes.data.id);
    assert.equal(chRes.data.direction, 'two_way');
    assert.equal(chRes.data.enabled, true);

    const stateRes = await apiJson('GET', '/api/state');
    assert.ok(stateRes.data.departments.some((d) => d.id === deptRes.data.id));
    assert.ok(stateRes.data.commChannels.some((c) => c.id === chRes.data.id));
  });

  it('7. GET /api/export?format=md returns 200, text/markdown, and contains project & task info', async () => {
    const res = await fetch(`${BASE_URL}/api/export?format=md`);
    assert.equal(res.status, 200);
    assert.match(res.headers.get('content-type') || '', /text\/markdown/i);
    const md = await res.text();
    assert.ok(md.includes('Isolated E2E Project'));
    assert.ok(md.includes('Verify CLI Progress Update'));
  });

  it('8. CLI status and report-task succeed with EDGEDOCK_URL=http://127.0.0.1:3469', async () => {
    const statusOut = await runCli(['status']);
    const statusJson = JSON.parse(statusOut.stdout);
    assert.equal(statusJson.projectName, 'Isolated E2E Project');
    assert.equal(typeof statusJson.tracks, 'number');
    assert.equal(typeof statusJson.tasks, 'number');

    const reportOut = await runCli([
      'report-task',
      'task-e2e-2',
      '--status',
      'running',
      '--progress',
      '75',
      '--summary',
      'CLI progress verified',
      '--tokens',
      '12000',
    ]);
    const reportJson = JSON.parse(reportOut.stdout);
    assert.equal(reportJson.task.id, 'task-e2e-2');
    assert.equal(reportJson.task.status, 'running');
    assert.equal(reportJson.task.progress, 75);
    assert.equal(reportJson.task.outputSummary, 'CLI progress verified');

    const stateRes = await apiJson('GET', '/api/state');
    const updated = stateRes.data.tasks.find((t) => t.id === 'task-e2e-2');
    assert.equal(updated.progress, 75);
    assert.equal(updated.status, 'running');
  });

  it('5. POST /api/tracks/:id/fork + POST /api/tracks/:id/restore supersedes and restores versions', async () => {
    const resetRes = await apiJson('POST', '/api/reset');
    assert.equal(resetRes.status, 200);
    assert.equal(resetRes.data.tracks.length, 0, 'Reset must yield a clean workspace without demo data');
    const planRes = await apiJson('POST', '/api/plans/quick-start', {
      planTitle: 'Version baseline',
      steps: [{ title: 'Baseline step A' }, { title: 'Baseline step B' }],
    });
    assert.equal(planRes.status, 200);
    const baseState = await apiJson('GET', '/api/state');
    const seedTrack = baseState.data.tracks.find((t) => t.status !== 'superseded');
    assert.ok(seedTrack, 'Quick-started plan should give an active track');

    const forkRes = await apiJson('POST', `/api/tracks/${encodeURIComponent(seedTrack.id)}/fork`, {
      title: `${seedTrack.title} v2`,
      description: 'Forked for version testing',
      changeReason: 'Testing fork lifecycle',
      tasks: [
        {
          title: 'Forked Subtask',
          detail: 'Subtask in v2',
          assignedAgentId: 'agent-spark',
        },
      ],
    });
    assert.equal(forkRes.status, 200, `Expected 200 on fork, got ${forkRes.status}: ${JSON.stringify(forkRes.data)}`);
    const v2Track = forkRes.data;
    assert.equal(v2Track.version, seedTrack.version + 1);
    assert.equal(v2Track.status, 'running');
    assert.equal(v2Track.supersedesTrackId, seedTrack.id);

    const afterForkState = await apiJson('GET', '/api/state');
    const v1AfterFork = afterForkState.data.tracks.find((t) => t.id === seedTrack.id);
    assert.equal(v1AfterFork.status, 'superseded');
    assert.equal(v1AfterFork.supersededByTrackId, v2Track.id);

    const restoreRes = await apiJson('POST', `/api/tracks/${encodeURIComponent(seedTrack.id)}/restore`);
    assert.equal(restoreRes.status, 200, `Expected 200 on restore, got ${restoreRes.status}: ${JSON.stringify(restoreRes.data)}`);
    const v3Track = restoreRes.data;
    assert.equal(v3Track.version, v2Track.version + 1);
    assert.equal(v3Track.status, 'running');
    assert.match(v3Track.title, new RegExp(`已恢复自 v${seedTrack.version}`));

    const afterRestoreState = await apiJson('GET', '/api/state');
    const v2AfterRestore = afterRestoreState.data.tracks.find((t) => t.id === v2Track.id);
    assert.equal(v2AfterRestore.status, 'superseded');
    assert.equal(v2AfterRestore.supersededByTrackId, v3Track.id);
  });

  it('9. stdio MCP server handles initialize, tools/list, and all core edgedock_* tool calls', async () => {
    const mcpProc = spawn(EDGEDOCK_BIN, ['mcp'], {
      cwd: PROJECT_ROOT,
      env: { ...process.env, EDGEDOCK_URL: BASE_URL },
      stdio: ['pipe', 'pipe', 'pipe'],
    });

    const pending = new Map();
    let buffer = '';
    mcpProc.stdout.setEncoding('utf8');
    mcpProc.stdout.on('data', (chunk) => {
      buffer += chunk;
      const lines = buffer.split('\n');
      buffer = lines.pop() || '';
      for (const line of lines) {
        const trimmed = line.trim();
        if (!trimmed) continue;
        const msg = JSON.parse(trimmed);
        if (msg.id !== undefined && pending.has(msg.id)) {
          const { resolve } = pending.get(msg.id);
          pending.delete(msg.id);
          resolve(msg);
        }
      }
    });

    let nextId = 1;
    const rpc = (method, params) =>
      new Promise((resolve, reject) => {
        const id = nextId++;
        const timer = setTimeout(() => {
          pending.delete(id);
          reject(new Error(`MCP RPC timeout for ${method}`));
        }, 5000);
        pending.set(id, {
          resolve: (msg) => {
            clearTimeout(timer);
            resolve(msg);
          },
        });
        mcpProc.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
      });

    try {
      const initRes = await rpc('initialize', {
        protocolVersion: '2025-03-26',
        capabilities: {},
        clientInfo: { name: 'codex-test', version: '1.0.0' },
      });
      assert.equal(initRes.result.serverInfo.name, 'edgedock');
      assert.ok(initRes.result.capabilities.prompts);
      assert.match(initRes.result.instructions, /restate/i);
      assert.match(initRes.result.instructions, /one by one/i);
      assert.match(initRes.result.instructions, /15%/);
      assert.match(initRes.result.instructions, /50%/);
      assert.match(initRes.result.instructions, /80%/);
      assert.match(initRes.result.instructions, /100%/);

      mcpProc.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);

      const promptsListRes = await rpc('prompts/list', {});
      assert.ok(promptsListRes.result.prompts.some((p) => p.name === 'edgedock_execute'));

      const promptGetRes = await rpc('prompts/get', {
        name: 'edgedock_execute',
        arguments: { task: 'Smoke test task' },
      });
      assert.match(promptGetRes.result.messages[0].content.text, /Smoke test task/);

      const listRes = await rpc('tools/list', {});
      const toolNames = listRes.result.tools.map((t) => t.name);
      assert.equal(toolNames.length, 7);
      for (const expected of [
        'edgedock_start_plan',
        'edgedock_update',
        'edgedock_fork_plan',
        'edgedock_state',
        'edgedock_bus',
        'edgedock_team',
        'edgedock_crew',
      ]) {
        assert.ok(toolNames.includes(expected), `Missing tool ${expected}`);
      }
      const toolsJsonLen = JSON.stringify(listRes.result.tools).length;
      // Every session pays for this text; teams and crews (2.1) brought it to about 5,100.
      assert.ok(toolsJsonLen < 5300, `Expected slimmed tools schema < 5300 chars, got ${toolsJsonLen}`);

      // 9a. Solo-Master plan: zero fake Atlas/Nova/Pixel/Mint/Spark placeholders
      const soloRes = await rpc('tools/call', {
        name: 'edgedock_start_plan',
        arguments: {
          projectName: 'Solo Master Plan',
          planTitle: 'Solo Verification',
          sourceClient: 'Claude Code',
          master: { name: 'Claude Code', model: 'claude-fable-5-2' },
          steps: [
            { title: 'Step A: Analyze' },
            { title: 'Step B: Implement' },
          ],
        },
      });
      assert.equal(soloRes.result.isError, false);
      const soloStateRes = await apiJson('GET', '/api/state');
      assert.equal(soloStateRes.data.agents.length, 1);
      assert.equal(soloStateRes.data.agents[0].name, 'Claude Code');
      assert.equal(soloStateRes.data.agents[0].model, 'claude-fable-5-2');
      assert.equal(soloStateRes.data.departments.length, 0);

      // 9b. Multi-agent plan with real collaborator in steps[]
      const startRes = await rpc('tools/call', {
        name: 'edgedock_start_plan',
        arguments: {
          projectName: 'Codex MCP Live Test',
          planTitle: 'Implement MCP Integration',
          sourceClient: 'Claude Code',
          master: { name: 'Claude Code', model: 'claude-fable-5-2' },
          steps: [
            { title: 'Step 1: Implement server' },
            { title: 'Step 2: Verify tests', dept: 'review', agent: 'Codex B' },
          ],
        },
      });
      assert.equal(startRes.result.isError, false);
      const multiStateRes = await apiJson('GET', '/api/state');
      assert.deepEqual(
        multiStateRes.data.agents.map((a) => a.name),
        ['Claude Code', 'Codex B']
      );
      assert.equal(multiStateRes.data.departments.length, 1);
      const started = JSON.parse(startRes.result.content[0].text);
      assert.equal(started.ok, true);
      assert.ok(started.trackId);
      assert.equal(started.tasks.length, 2);

      const firstTaskId = started.tasks[0].id;
      const secondTaskId = started.tasks[1].id;
      const trackId = started.trackId;

      const updateRes = await rpc('tools/call', {
        name: 'edgedock_update',
        arguments: {
          taskId: firstTaskId,
          status: 'done',
          progress: 100,
          summary: 'MCP task done',
        },
      });
      assert.equal(updateRes.result.isError, false);
      assert.ok(
        updateRes.result.content[0].text.length < 180,
        `Expected compact update response < 180 chars, got ${updateRes.result.content[0].text.length}`
      );
      const updated = JSON.parse(updateRes.result.content[0].text);
      assert.equal(updated.ok, true);
      assert.equal(updated.updated, 1);
      assert.equal(updated.pct, 100);

      const batchRes = await rpc('tools/call', {
        name: 'edgedock_update',
        arguments: {
          trackId,
          updates: [{ taskId: secondTaskId, status: 'done', progress: 100, summary: 'Tests 10/10' }],
          addTask: { title: 'Step 3: Audit', dept: 'review', agent: 'Mint' },
          report: 'Codex MCP milestone update',
          reportKind: 'review',
        },
      });
      assert.equal(batchRes.result.isError, false);
      assert.ok(batchRes.result.content[0].text.length < 180);
      const batched = JSON.parse(batchRes.result.content[0].text);
      assert.equal(batched.ok, true);
      assert.equal(batched.updated, 1);
      assert.ok(batched.addedTaskId);
      assert.equal(batched.reported, true);

      const legacyRes = await rpc('tools/call', {
        name: 'edgedock_update_task',
        arguments: {
          taskId: batched.addedTaskId,
          status: 'done',
          progress: 100,
          outputSummary: 'Legacy alias ok',
        },
      });
      assert.equal(legacyRes.result.isError, false);
      assert.equal(JSON.parse(legacyRes.result.content[0].text).ok, true);

      // 9c. Parallel second Master (replaceWorkspace: false) + Sub-Agent close/reopen lifecycle
      const parallelRes = await rpc('tools/call', {
        name: 'edgedock_start_plan',
        arguments: {
          planTitle: 'Parallel Codex Plan',
          sourceClient: 'Codex App',
          master: { name: 'Codex App', model: 'gpt-6.2-sol' },
          replaceWorkspace: false,
          steps: [{ title: 'Parallel step 1' }, { title: 'Parallel step 2' }],
        },
      });
      assert.equal(parallelRes.result.isError, false);

      const closeSubRes = await rpc('tools/call', {
        name: 'edgedock_update',
        arguments: { trackId, closeAgents: ['Codex B'] },
      });
      assert.equal(closeSubRes.result.isError, false);
      assert.equal(JSON.parse(closeSubRes.result.content[0].text).lifecycleUpdated, true);

      let afterCloseState = await apiJson('GET', '/api/state');
      const masters = afterCloseState.data.agents.filter((a) => a.role === 'master');
      assert.equal(masters.length, 2, 'Expected 2 parallel Master Agents');
      const closedSub = afterCloseState.data.agents.find((a) => a.name === 'Codex B');
      assert.equal(closedSub?.lifecycle, 'closed');

      const reopenSubRes = await rpc('tools/call', {
        name: 'edgedock_update',
        arguments: { trackId, reopenAgents: ['Codex B'] },
      });
      assert.equal(reopenSubRes.result.isError, false);
      afterCloseState = await apiJson('GET', '/api/state');
      const reopenedSub = afterCloseState.data.agents.find((a) => a.name === 'Codex B');
      assert.equal(reopenedSub?.lifecycle, 'active');

      const stateSummaryRes = await rpc('tools/call', {
        name: 'edgedock_state',
        arguments: {},
      });
      assert.equal(stateSummaryRes.result.isError, false);
      const summary = JSON.parse(stateSummaryRes.result.content[0].text);
      assert.equal(summary.project, 'Codex MCP Live Test');
      assert.ok(Array.isArray(summary.tracks));

      const checkRes = await rpc('tools/call', {
        name: 'edgedock_state',
        arguments: { trackId, waitSeconds: 0 },
      });
      assert.equal(checkRes.result.isError, false);
      const checked = JSON.parse(checkRes.result.content[0].text);
      assert.equal(checked.trackId, trackId);

      const mdRes = await rpc('tools/call', {
        name: 'edgedock_state',
        arguments: { format: 'md' },
      });
      assert.equal(mdRes.result.isError, false);
      assert.match(mdRes.result.content[0].text, /Codex MCP Live Test/);
    } finally {
      mcpProc.kill('SIGTERM');
    }
  });

  it('10. collectLocalTelemetry parses Codex rate_limits & deduplicates Claude/Codex logs', () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'edgedock-telemetry-test-'));
    const codexDir = path.join(tmpRoot, 'codex', '2026', '12', '07');
    const claudeDir = path.join(tmpRoot, 'claude', 'proj-a');
    fs.mkdirSync(codexDir, { recursive: true });
    fs.mkdirSync(claudeDir, { recursive: true });

    const nowMs = Date.now();
    const tenMinsAgoIso = new Date(nowMs - 600_000).toISOString();
    const resetAtSec = Math.floor((nowMs + 3_600_000) / 1000);

    try {
      const codexLines = [
        JSON.stringify({
          timestamp: tenMinsAgoIso,
          type: 'turn_context',
          payload: { model: 'gpt-6.2-sol' },
        }),
        JSON.stringify({
          timestamp: tenMinsAgoIso,
          type: 'event_msg',
          payload: {
            type: 'token_count',
            info: {
              total_token_usage: { total_tokens: 15000 },
              last_token_usage: { input_tokens: 12000, output_tokens: 3000 },
            },
            rate_limits: {
              primary: { used_percent: 22, window_minutes: 300, resets_at: resetAtSec },
              secondary: { used_percent: 35, window_minutes: 10080, resets_at: resetAtSec + 86400 },
            },
          },
        }),
        JSON.stringify({
          timestamp: tenMinsAgoIso,
          type: 'event_msg',
          payload: {
            type: 'token_count',
            info: {
              total_token_usage: { total_tokens: 15000 },
              last_token_usage: { input_tokens: 12000, output_tokens: 3000 },
            },
            rate_limits: {
              primary: { used_percent: 22, window_minutes: 300, resets_at: resetAtSec },
              secondary: { used_percent: 35, window_minutes: 10080, resets_at: resetAtSec + 86400 },
            },
          },
        }),
      ];
      fs.writeFileSync(path.join(codexDir, 'rollout-test.jsonl'), codexLines.join('\n'), 'utf8');

      // Stale >48h Codex file should be ignored when a recent (<24h) model exists
      const staleIso = new Date(nowMs - 48 * 3600_000).toISOString();
      const staleFile = path.join(codexDir, 'rollout-stale.jsonl');
      fs.writeFileSync(
        staleFile,
        JSON.stringify({ timestamp: staleIso, type: 'turn_context', payload: { model: 'gpt-old-stale' } }),
        'utf8'
      );
      const staleDate = new Date(nowMs - 48 * 3600_000);
      fs.utimesSync(staleFile, staleDate, staleDate);

      const claudeLines = [
        JSON.stringify({
          timestamp: tenMinsAgoIso,
          message: {
            id: 'msg_dup_1',
            model: 'claude-fable-5-2',
            usage: { input_tokens: 1000, cache_creation_input_tokens: 500, output_tokens: 50 },
          },
        }),
        JSON.stringify({
          timestamp: tenMinsAgoIso,
          message: {
            id: 'msg_dup_1',
            model: 'claude-fable-5-2',
            usage: { input_tokens: 1000, cache_creation_input_tokens: 500, output_tokens: 400 },
          },
        }),
      ];
      fs.writeFileSync(path.join(claudeDir, 'session-test.jsonl'), claudeLines.join('\n'), 'utf8');

      const telemetry = collectLocalTelemetry({ claudeDir, codexDir, nowMs });
      const codexQuota = telemetry.quotas.find((q) => q.model === 'gpt-6.2-sol');
      assert.ok(codexQuota, 'Expected gpt-6.2-sol quota');
      assert.equal(codexQuota.quotaKind, 'provider');
      assert.equal(codexQuota.remainingPct, 78);
      assert.match(codexQuota.remainingLabel, /5h 余 78%/);
      assert.match(codexQuota.remainingLabel, /7d 余 65%/);
      assert.equal(codexQuota.usageLastHourCalls, 1);
      assert.equal(codexQuota.usageLastHourTokens, 15000);
      assert.equal(
        telemetry.quotas.some((q) => q.model === 'gpt-old-stale'),
        false,
        'Stale >24h model should be filtered out'
      );

      const claudeQuota = telemetry.quotas.find((q) => q.model === 'claude-fable-5-2');
      assert.ok(claudeQuota, 'Expected claude-fable-5-2 quota');
      assert.equal(claudeQuota.quotaKind, 'usage_only');
      assert.equal(claudeQuota.remainingPct, null);
      assert.equal(claudeQuota.usageLastHourCalls, 1);
      assert.equal(claudeQuota.usageLastHourTokens, 1900);
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  it('11. Three-Agent Bus (Claude <-> Codex <-> Gemini) routes messages, read receipts, and wake fallback', async () => {
    const mcpProc = spawn(EDGEDOCK_BIN, ['mcp'], {
      cwd: PROJECT_ROOT,
      env: { ...process.env, EDGEDOCK_URL: BASE_URL },
      stdio: ['pipe', 'pipe', 'pipe'],
    });

    const pending = new Map();
    let buffer = '';
    mcpProc.stdout.setEncoding('utf8');
    mcpProc.stdout.on('data', (chunk) => {
      buffer += chunk;
      const lines = buffer.split('\n');
      buffer = lines.pop() || '';
      for (const line of lines) {
        const trimmed = line.trim();
        if (!trimmed) continue;
        const msg = JSON.parse(trimmed);
        if (msg.id !== undefined && pending.has(msg.id)) {
          const { resolve } = pending.get(msg.id);
          pending.delete(msg.id);
          resolve(msg);
        }
      }
    });

    let nextId = 1;
    const rpc = (method, params) =>
      new Promise((resolve, reject) => {
        const id = nextId++;
        const timer = setTimeout(() => {
          pending.delete(id);
          reject(new Error(`MCP RPC timeout for ${method}`));
        }, 5000);
        pending.set(id, {
          resolve: (msg) => {
            clearTimeout(timer);
            resolve(msg);
          },
        });
        mcpProc.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
      });

    try {
      await rpc('initialize', {
        protocolVersion: '2025-03-26',
        capabilities: {},
        clientInfo: { name: 'bus-test', version: '1.0.0' },
      });
      mcpProc.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);

      const sendRes = await rpc('tools/call', {
        name: 'edgedock_bus',
        arguments: {
          action: 'send',
          from: '@claude',
          to: '@codex',
          kind: 'review',
          content: 'Please review PR #42',
          wake: true,
        },
      });
      assert.equal(sendRes.result.isError, false);
      const sent = JSON.parse(sendRes.result.content[0].text);
      assert.equal(sent.ok, true);
      assert.equal(sent.wakeStatus, 'unavailable');

      const codexInbox1 = await rpc('tools/call', {
        name: 'edgedock_bus',
        arguments: { action: 'inbox', peer: 'codex' },
      });
      const inbox1Data = JSON.parse(codexInbox1.result.content[0].text);
      assert.equal(inbox1Data.count, 1);
      assert.equal(inbox1Data.msgs[0].from, 'claude');
      assert.equal(inbox1Data.msgs[0].content, 'Please review PR #42');

      const codexInbox2 = await rpc('tools/call', {
        name: 'edgedock_bus',
        arguments: { action: 'inbox', peer: 'codex' },
      });
      assert.equal(JSON.parse(codexInbox2.result.content[0].text).count, 0);

      const broadcastRes = await rpc('tools/call', {
        name: 'edgedock_bus',
        arguments: {
          action: 'send',
          from: 'codex',
          to: 'all',
          kind: 'reply',
          content: 'Review passed',
        },
      });
      assert.equal(broadcastRes.result.isError, false);

      const geminiInbox = await rpc('tools/call', {
        name: 'edgedock_bus',
        arguments: { action: 'inbox', peer: 'gemini' },
      });
      const geminiData = JSON.parse(geminiInbox.result.content[0].text);
      assert.equal(geminiData.count, 1);
      assert.equal(geminiData.msgs[0].from, 'codex');
      assert.equal(geminiData.msgs[0].content, 'Review passed');

      const listRes = await apiJson('GET', '/api/bus/messages');
      assert.equal(listRes.status, 200);
      assert.ok(listRes.data.capabilities.claude);
      assert.ok(listRes.data.capabilities.codex);
      assert.ok(listRes.data.capabilities.gemini);
      assert.ok(listRes.data.messages.length >= 2);
    } finally {
      mcpProc.kill('SIGTERM');
    }
  });

  it('12. Custom local peer (Ollama/OpenAI compatible via peers.json) wakes & replies over bus', async () => {
    const mockOllama = http.createServer((req, res) => {
      if (req.method === 'POST' && req.url === '/v1/chat/completions') {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(
          JSON.stringify({
            choices: [{ message: { content: 'Local Qwen: LGTM, 0 issues found.' } }],
          })
        );
        return;
      }
      res.writeHead(404);
      res.end();
    });

    await new Promise((resolve) => mockOllama.listen(0, '127.0.0.1', resolve));
    const addr = mockOllama.address();
    const baseUrl = `http://127.0.0.1:${addr.port}/v1`;

    try {
      const saveRes = await apiJson('POST', '/api/bus/peers', {
        peers: [
          {
            name: 'local-qwen',
            type: 'ollama',
            baseUrl,
            model: 'qwen2.5-coder:32b',
          },
        ],
      });
      assert.equal(saveRes.status, 200);
      assert.equal(saveRes.data.capabilities['local-qwen']?.mode, 'bus+wake');

      const wakeRes = await apiJson('POST', '/api/bus/send', {
        from: 'claude',
        to: 'local-qwen',
        kind: 'review',
        content: 'Check auth.ts',
        wake: true,
        waitSeconds: 5,
      });
      assert.equal(wakeRes.status, 200);
      assert.equal(wakeRes.data.wakeStatus, 'completed');
      assert.match(wakeRes.data.reply?.content || '', /Local Qwen: LGTM/);
    } finally {
      mockOllama.close();
      fs.rmSync(TMP_PEERS_FILE, { force: true });
    }
  });

  it('13. Task watcher parses log units, detects exited PID, and records task duration history', async () => {
    const tmpLog = path.join(os.tmpdir(), `edgedock-watch-${process.pid}-${Date.now()}.log`);
    fs.writeFileSync(
      tmpLog,
      [
        'PASS test-1.spec.ts',
        'PASS test-2.spec.ts',
        'PASS test-3.spec.ts',
        'FAIL test-4.spec.ts',
      ].join('\n'),
      'utf8'
    );

    try {
      const startRes = await apiJson('POST', '/api/plans/quick-start', {
        planTitle: 'Watcher ETA Test',
        sourceClient: 'Claude Code',
        steps: [{ title: 'Run Integration Suite' }],
      });
      assert.equal(startRes.status, 200);
      const taskId = startRes.data.tasks[0].id;

      const backdatedStart = new Date(Date.now() - 20_000).toISOString();
      const updRes = await apiJson('POST', `/api/tasks/${encodeURIComponent(taskId)}/progress`, {
        status: 'running',
        progress: 15,
        watch: { pid: 999999, logPath: tmpLog, total: 10 },
      });
      assert.equal(updRes.status, 200);

      // Force a quick poll via /api/tasks/watch/poll
      const pollRes = await apiJson('POST', '/api/tasks/watch/poll', {});
      assert.equal(pollRes.status, 200);
      assert.equal(pollRes.data.changed, true);

      let stateRes = await apiJson('GET', '/api/state');
      const watchedTask = stateRes.data.tasks.find((t) => t.id === taskId);
      assert.equal(watchedTask.progress, 40);
      assert.deepEqual(watchedTask.liveUnits, { done: 4, total: 10 });
      assert.equal(watchedTask.watchState, 'exited');

      // Mark done and verify historical duration is recorded
      await new Promise((r) => setTimeout(r, 1100));
      const doneRes = await apiJson('POST', `/api/tasks/${encodeURIComponent(taskId)}/progress`, {
        status: 'done',
        progress: 100,
        outputSummary: 'All done',
      });
      assert.equal(doneRes.status, 200);
      stateRes = await apiJson('GET', '/api/state');
      const hist = stateRes.data.taskDurations?.['run integration suite'];
      assert.ok(hist && hist.avgMs >= 1000 && hist.samples >= 1, `Expected duration history, got ${JSON.stringify(hist)}`);
      assert.ok(backdatedStart);
    } finally {
      fs.rmSync(tmpLog, { force: true });
    }
  });

  it('14. Conclusion-only session sync strips thinking/tools and quota-balance toggle routes Sub-Agents', async () => {
    const tmpJsonl = path.join(os.tmpdir(), `edgedock-sync-${process.pid}-${Date.now()}.jsonl`);
    const lines = [
      JSON.stringify({
        uuid: 'u1',
        timestamp: '2026-12-07T01:00:00Z',
        message: { role: 'user', content: 'Refactor auth middleware' },
      }),
      JSON.stringify({
        uuid: 'a1',
        timestamp: '2026-12-07T01:00:05Z',
        message: {
          id: 'msg_tool_turn',
          role: 'assistant',
          content: [
            { type: 'thinking', thinking: 'Internal secret reasoning...' },
            { type: 'tool_use', id: 't1', name: 'Read', input: { file: 'auth.ts' } },
          ],
        },
      }),
      JSON.stringify({
        uuid: 'u2',
        timestamp: '2026-12-07T01:00:06Z',
        message: {
          role: 'user',
          content: [{ type: 'tool_result', tool_use_id: 't1', content: 'file contents...' }],
        },
      }),
      JSON.stringify({
        uuid: 'a2',
        timestamp: '2026-12-07T01:00:10Z',
        message: {
          id: 'msg_final',
          role: 'assistant',
          content: [
            { type: 'thinking', thinking: 'Final verification thought...' },
            { type: 'text', text: 'Refactored auth.ts; tsc 0 err, 12/12 pass.' },
          ],
        },
      }),
    ];
    fs.writeFileSync(tmpJsonl, lines.join('\n'), 'utf8');

    try {
      const extracted = extractConclusionMessagesFromClaudeJsonl(tmpJsonl, 10);
      assert.equal(extracted.length, 2);
      assert.equal(extracted[0].role, 'user');
      assert.equal(extracted[0].content, 'Refactor auth middleware');
      assert.equal(extracted[1].role, 'master');
      assert.equal(extracted[1].content, 'Refactored auth.ts; tsc 0 err, 12/12 pass.');

      // A clean workspace has no quota rows (they only ever come from real local telemetry,
      // which is off in this isolated run), so give the router some to choose from.
      const seeded = await apiJson('POST', '/api/workspace/init', {
        projectName: 'Quota routing fixture',
        modelQuotas: [
          { model: 'gpt-6.2-sol', provider: 'OpenAI Codex', remainingPct: 80, remainingLabel: '5h 余 80%', resetLabel: '', usageLastHourTokens: 0, usageLastHourCalls: 0, hourlyBuckets: [0, 0, 0, 0, 0, 0] },
          { model: 'gemini-4-neon-high', provider: 'Google Antigravity', remainingPct: 5, remainingLabel: '官方余 5%', resetLabel: '', usageLastHourTokens: 0, usageLastHourCalls: 0, hourlyBuckets: [0, 0, 0, 0, 0, 0] },
        ],
      });
      assert.equal(seeded.status, 200);

      const toggleOn = await apiJson('POST', '/api/quota-balance/toggle', { enabled: true });
      assert.equal(toggleOn.status, 200);
      assert.equal(toggleOn.data.quotaBalanceEnabled, true);
      assert.equal(toggleOn.data.routing.balanceEnabled, true);
      assert.equal(
        toggleOn.data.routing.recommended?.model,
        'gpt-6.2-sol',
        'A model with 5% left must not be recommended while another has headroom'
      );

      const stateRes = await apiJson('GET', '/api/state');
      assert.equal(stateRes.data.quotaBalanceEnabled, true);

      const toggleOff = await apiJson('POST', '/api/quota-balance/toggle', { enabled: false });
      assert.equal(toggleOff.status, 200);
      assert.equal(toggleOff.data.quotaBalanceEnabled, false);
    } finally {
      fs.rmSync(tmpJsonl, { force: true });
    }
  });

  it('15. Requirements alignment gate restates in plain language, clarifies one by one, then starts plan', async () => {
    const resetRes = await apiJson('POST', '/api/reset');
    assert.equal(resetRes.status, 200);
    const initialTrackCount = resetRes.data.tracks.length;

    const firstRes = await apiJson('POST', '/api/master/chat', {
      message: '我想开发一个自动归档旧任务的新功能',
    });
    assert.equal(firstRes.status, 200);

    let stateRes = await apiJson('GET', '/api/state');
    assert.equal(stateRes.data.tracks.length, initialTrackCount, 'Should not create track before alignment');
    assert.equal(stateRes.data.pendingAlignment?.status, 'clarifying');
    assert.equal(stateRes.data.pendingAlignment?.currentQuestionIdx, 0);
    const firstMasterMsg = stateRes.data.masterMessages[stateRes.data.masterMessages.length - 1];
    assert.match(firstMasterMsg.content, /复述/);
    assert.match(firstMasterMsg.content, /1\//);

    const secondRes = await apiJson('POST', '/api/master/chat', {
      message: '按推荐方案',
    });
    assert.equal(secondRes.status, 200);

    stateRes = await apiJson('GET', '/api/state');
    assert.equal(stateRes.data.tracks.length, initialTrackCount, 'Should still wait until all questions clarified');
    assert.equal(stateRes.data.pendingAlignment?.currentQuestionIdx, 1);
    assert.equal(stateRes.data.pendingAlignment?.answers?.length, 1);
    const secondMasterMsg = stateRes.data.masterMessages[stateRes.data.masterMessages.length - 1];
    assert.match(secondMasterMsg.content, /2\//);

    const confirmRes = await apiJson('POST', '/api/master/chat', {
      message: '全部明确，直接开始',
    });
    assert.equal(confirmRes.status, 200);

    stateRes = await apiJson('GET', '/api/state');
    assert.equal(stateRes.data.pendingAlignment, null);
    assert.equal(stateRes.data.tracks.length, initialTrackCount + 1);
  });

  it('16. Cache-aware v4 dispatch advisor recommends solo on tiny light-main edits and spawn_* on heavy main context', async () => {
    // 16a. Light main (20k), tiny cold flagship edit -> should stay solo (eat warm cache)
    const soloEval = await apiJson('POST', '/api/dispatch/evaluate', {
      title: 'Fix typo in README',
      steps: [{ title: 'Edit typo' }],
      cMain: 20000,
      estTurns: 2,
      estDirtyTokens: 4000,
      rAfter: 1,
      parentModel: 'claude-opus-4',
      subModel: 'claude-opus-4',
      isWarmPrefix: false,
    });
    assert.equal(soloEval.status, 200);
    assert.equal(soloEval.data.dispatch.action, 'solo');
    assert.equal(soloEval.data.dispatch.recommendSub, false);

    // 16b. Heavy main (120k), log/search task with fast sub-agent -> should spawn_fast with strong savings
    const spawnEval = await apiJson('POST', '/api/dispatch/evaluate', {
      title: 'Run full E2E regression and grep logs',
      steps: [
        { title: 'Scan failure logs' },
        { title: 'Run full test suite' },
        { title: 'Summarize root cause' },
      ],
      difficulty: 'simple',
      cMain: 120000,
      parentModel: 'claude-opus-4',
      subModel: 'claude-haiku-4',
      isWarmPrefix: true,
    });
    assert.equal(spawnEval.status, 200);
    assert.equal(spawnEval.data.dispatch.action, 'spawn_fast');
    assert.equal(spawnEval.data.dispatch.recommendSub, true);
    assert.ok(spawnEval.data.dispatch.savingsPct > 50, `Expected >50% savings, got ${spawnEval.data.dispatch.savingsPct}`);

    // 16c. GET /api/routing includes dispatch summary
    const routeRes = await apiJson('GET', '/api/routing?difficulty=medium');
    assert.equal(routeRes.status, 200);
    assert.ok(routeRes.data.dispatch?.action);
    assert.equal(typeof routeRes.data.dispatch?.soloCostK, 'number');
    assert.equal(typeof routeRes.data.dispatch?.subCostK, 'number');
  });

  it('17. Multi-main-thread concurrency preserves sibling threads & isolates sub-agent branches', async () => {
    // Thread A starts (explicit clean workspace)
    const threadA = await apiJson('POST', '/api/plans/quick-start', {
      replaceWorkspace: true,
      projectName: 'Multi-Thread Test',
      planTitle: 'Backend Auth Refactor',
      sourceClient: 'Claude Code',
      sessionKey: 'sess-key-backend',
      sessionId: 'claude-sid-aaa',
      cwd: '/tmp/repo-backend',
      master: { name: 'Claude Code', model: 'claude-opus-4-6' },
      steps: [
        { title: 'Refactor JWT middleware' },
        { title: 'Review auth edge cases', dept: 'review', agent: 'Sub-Auth' },
      ],
    });
    assert.equal(threadA.status, 200);
    const trackAId = threadA.data.track.id;

    // Thread B starts from a DIFFERENT Claude Code window WITHOUT passing replaceWorkspace:false!
    // Smart multi-thread protection must NOT wipe Thread A!
    const threadB = await apiJson('POST', '/api/plans/quick-start', {
      planTitle: 'Frontend Sidebar Polish',
      sourceClient: 'Claude Code',
      sessionKey: 'sess-key-frontend',
      sessionId: 'claude-sid-bbb',
      cwd: '/tmp/repo-frontend',
      master: { name: 'Claude Code', model: 'claude-opus-4-6' },
      steps: [
        { title: 'Polish dock tabs' },
        { title: 'Run UI smoke tests', dept: 'review', agent: 'Sub-UI' },
      ],
    });
    assert.equal(threadB.status, 200);
    const trackBId = threadB.data.track.id;
    assert.notEqual(trackAId, trackBId);

    const stateRes = await apiJson('GET', '/api/state');
    const activeTracks = stateRes.data.tracks.filter((t) => t.status !== 'superseded');
    assert.equal(activeTracks.length, 2, 'Both concurrent main threads must coexist');
    const masters = stateRes.data.agents.filter((a) => a.role === 'master');
    assert.equal(masters.length, 2, 'Two Claude windows with distinct sessionKeys get distinct Masters');
    assert.ok(
      masters.some((m) => m.name.includes('repo-frontend') || m.name.includes('#2')),
      `Expected disambiguated 2nd master name, got ${masters.map((m) => m.name).join(', ')}`
    );
    const subAuth = stateRes.data.agents.find((a) => a.name === 'Sub-Auth');
    const subUi = stateRes.data.agents.find((a) => a.name === 'Sub-UI');
    assert.ok(subAuth && subUi);
    assert.notEqual(subAuth.ownerMasterId, subUi.ownerMasterId, 'Sub-agent branches stay bound to their own Master');
  });

  it('18. Multi-session harness sync binds each live Claude session to its own track without cross-talk', async () => {
    const tmpBase = fs.mkdtempSync(path.join(os.tmpdir(), 'vp-multisess-'));
    const sessDir = path.join(tmpBase, 'sessions');
    const projDir = path.join(tmpBase, 'projects');
    fs.mkdirSync(sessDir, { recursive: true });
    fs.mkdirSync(projDir, { recursive: true });

    const now = Date.now();
    fs.writeFileSync(
      path.join(sessDir, 's1.json'),
      JSON.stringify({ sessionId: 'sid-alpha-111', pid: process.pid, cwd: '/work/alpha', status: 'idle', updatedAt: now })
    );
    fs.writeFileSync(
      path.join(sessDir, 's2.json'),
      JSON.stringify({ sessionId: 'sid-beta-222', pid: process.pid, cwd: '/work/beta', status: 'running', updatedAt: now - 1000 })
    );
    fs.writeFileSync(
      path.join(projDir, 'sid-alpha-111.jsonl'),
      JSON.stringify({ uuid: 'a1', timestamp: new Date(now).toISOString(), message: { id: 'ma1', role: 'assistant', content: [{ type: 'text', text: 'Alpha final conclusion' }] } }) + '\n'
    );
    fs.writeFileSync(
      path.join(projDir, 'sid-beta-222.jsonl'),
      JSON.stringify({ uuid: 'b1', timestamp: new Date(now).toISOString(), message: { id: 'mb1', role: 'assistant', content: [{ type: 'text', text: 'Beta final conclusion' }] } }) + '\n'
    );

    const fakeState = {
      agents: [
        { id: 'm1', name: 'Claude · alpha', role: 'master', cwd: '/work/alpha' },
        { id: 'm2', name: 'Claude · beta', role: 'master', cwd: '/work/beta' },
      ],
      tracks: [
        { id: 'tr-alpha', status: 'running', ownerAgentId: 'm1', cwd: '/work/alpha', updatedAt: new Date(now).toISOString() },
        { id: 'tr-beta', status: 'running', ownerAgentId: 'm2', cwd: '/work/beta', updatedAt: new Date(now).toISOString() },
      ],
      masterMessages: [],
    };
    const fakeStore = { getState: () => fakeState, broadcastState: () => {} };

    const res = syncHarnessSessionIntoStore(fakeStore, { sessionsDir: sessDir, projectsDir: projDir });
    assert.equal(res.synced, true);
    assert.equal(res.count, 2);
    assert.equal(fakeState.tracks[0].sessionId, 'sid-alpha-111');
    assert.equal(fakeState.tracks[1].sessionId, 'sid-beta-222');

    const alphaMsgs = fakeState.masterMessages.filter((m) => m.relatedTrackId === 'tr-alpha');
    const betaMsgs = fakeState.masterMessages.filter((m) => m.relatedTrackId === 'tr-beta');
    assert.equal(alphaMsgs.length, 1);
    assert.equal(alphaMsgs[0].content, 'Alpha final conclusion');
    assert.equal(betaMsgs.length, 1);
    assert.equal(betaMsgs[0].content, 'Beta final conclusion');

    fs.rmSync(tmpBase, { recursive: true, force: true });
  });

  it('19. Zero-prompt passive auto-discovery syncs Antigravity, interactive Claude, and Codex sessions while filtering tmp noise', async () => {
    const tmpBase = fs.mkdtempSync(path.join(os.tmpdir(), 'vp-autodiscover-'));
    const sessDir = path.join(tmpBase, 'claude-sessions');
    const projDir = path.join(tmpBase, 'claude-projects');
    const brainDir = path.join(tmpBase, 'agy-brain');
    const codexDir = path.join(tmpBase, 'codex-sessions', '2026', '12', '11');
    fs.mkdirSync(sessDir, { recursive: true });
    fs.mkdirSync(projDir, { recursive: true });
    fs.mkdirSync(path.join(brainDir, 'conv-main-001', '.system_generated', 'logs'), { recursive: true });
    fs.mkdirSync(path.join(brainDir, 'conv-sub-002', '.system_generated', 'logs'), { recursive: true });
    fs.mkdirSync(codexDir, { recursive: true });

    const now = Date.now();
    const isoNow = new Date(now).toISOString();

    // 1. Claude interactive session + ephemeral tmp worker (tmp worker MUST be filtered out)
    fs.writeFileSync(
      path.join(sessDir, 'real.json'),
      JSON.stringify({
        sessionId: 'claude-real-1',
        pid: process.pid,
        cwd: '/Users/dev/hospoloop',
        kind: 'interactive',
        name: 'HospoLoop 语音下单',
        status: 'busy',
        updatedAt: now,
      })
    );
    fs.writeFileSync(
      path.join(sessDir, 'tmp-worker.json'),
      JSON.stringify({
        sessionId: 'claude-tmp-noise',
        pid: process.pid,
        cwd: '/private/var/folders/57/abc/T/tmp12345',
        kind: 'interactive',
        name: 'tmp12345',
        status: 'busy',
        updatedAt: now,
      })
    );
    fs.writeFileSync(
      path.join(projDir, 'claude-real-1.jsonl'),
      [
        JSON.stringify({
          uuid: 'c1',
          timestamp: isoNow,
          message: {
            id: 'cm1',
            role: 'assistant',
            model: 'claude-fable-5-2',
            content: [
              {
                type: 'tool_use',
                id: 'tu1',
                name: 'mcp__ccd_turn__update_plan',
                input: {
                  items: [
                    { content: '并入主线', status: 'completed' },
                    { content: '重启试用站', status: 'in_progress' },
                  ],
                },
              },
            ],
          },
        }),
      ].join('\n') + '\n'
    );

    // 2. Antigravity main conversation (USER_EXPLICIT) + subagent transcript (must be ignored)
    fs.writeFileSync(
      path.join(brainDir, 'conv-main-001', '.system_generated', 'logs', 'transcript.jsonl'),
      [
        JSON.stringify({
          step_index: 1,
          source: 'USER_EXPLICIT',
          type: 'USER_INPUT',
          created_at: isoNow,
          content: '<USER_REQUEST>\n自动同步任务进度\n</USER_REQUEST>',
        }),
        JSON.stringify({
          step_index: 2,
          source: 'MODEL',
          type: 'PLANNER_RESPONSE',
          created_at: isoNow,
          model: 'gemini-4-neon-high',
          tool_calls: [
            {
              name: 'update_steps',
              args: {
                steps: JSON.stringify([
                  { title: '分析日志结构', status: 'done' },
                  { title: '实现零提示自动发现', status: 'in_progress' },
                ]),
              },
            },
          ],
        }),
      ].join('\n') + '\n'
    );
    fs.writeFileSync(
      path.join(brainDir, 'conv-sub-002', '.system_generated', 'logs', 'transcript.jsonl'),
      JSON.stringify({
        step_index: 1,
        source: 'AGENT',
        type: 'SYSTEM_MESSAGE',
        created_at: isoNow,
        content: 'Subagent task prompt',
      }) + '\n'
    );

    // 3. Codex top-level session + child subagent rollout (must be ignored)
    fs.writeFileSync(
      path.join(codexDir, 'rollout-main.jsonl'),
      [
        JSON.stringify({
          timestamp: isoNow,
          ordinal: 0,
          type: 'session_meta',
          payload: { id: 'codex-main-99', cwd: '/Users/dev/billing-api' },
        }),
        JSON.stringify({
          timestamp: isoNow,
          ordinal: 1,
          type: 'response_item',
          payload: {
            type: 'function_call',
            name: 'update_plan',
            arguments: JSON.stringify({
              plan: [
                { step: 'Fix webhook signature', status: 'completed' },
                { step: 'Run regression tests', status: 'in_progress' },
              ],
            }),
          },
        }),
      ].join('\n') + '\n'
    );
    fs.writeFileSync(
      path.join(codexDir, 'rollout-sub.jsonl'),
      JSON.stringify({
        timestamp: isoNow,
        ordinal: 0,
        type: 'session_meta',
        payload: { id: 'codex-sub-1', parent_thread_id: 'codex-main-99', cwd: '/Users/dev/billing-api' },
      }) + '\n'
    );

    const fakeState = {
      milestones: [],
      epics: [],
      agents: [],
      tracks: [],
      tasks: [],
      masterMessages: [],
    };
    const fakeStore = { getState: () => fakeState, broadcastState: () => {} };

    const res = syncHarnessSessionIntoStore(fakeStore, {
      sessionsDir: sessDir,
      projectsDir: projDir,
      brainDir,
      codexSessionsDir: path.join(tmpBase, 'codex-sessions'),
      autoCreateTracks: true,
    });

    assert.equal(res.synced, true);
    assert.equal(res.count, 3, 'Should discover exactly 1 Antigravity + 1 interactive Claude + 1 top-level Codex session');
    assert.equal(fakeState.tracks.length, 3, 'Should auto-create 3 isolated Master tracks with zero MCP calls');
    assert.equal(fakeState.agents.filter((a) => a.role === 'master').length, 3);
    assert.ok(fakeState.tasks.some((t) => t.title === '并入主线' && t.status === 'done'));
    assert.ok(fakeState.tasks.some((t) => t.title === '实现零提示自动发现' && t.status === 'running'));
    assert.ok(fakeState.tasks.some((t) => t.title === 'Fix webhook signature' && t.status === 'done'));
    assert.ok(!fakeState.tracks.some((t) => String(t.sessionId).includes('tmp-noise')));

    fs.rmSync(tmpBase, { recursive: true, force: true });
  });

  it('20. Local telemetry parses Antigravity [quota], resets expired Codex windows, and interleaves 3 providers', async () => {
    const tmpBase = fs.mkdtempSync(path.join(os.tmpdir(), 'vp-quota-acc-'));
    const codexDir = path.join(tmpBase, 'codex');
    const claudeDir = path.join(tmpBase, 'claude');
    const brainDir = path.join(tmpBase, 'brain');
    fs.mkdirSync(codexDir, { recursive: true });
    fs.mkdirSync(claudeDir, { recursive: true });
    fs.mkdirSync(path.join(brainDir, 'conv-q1', '.system_generated', 'logs'), { recursive: true });

    const nowMs = Date.now();
    const expiredResetSec = Math.floor((nowMs - 600_000) / 1000); // 10 min ago
    const futureResetIso = new Date(nowMs + 26 * 3600_000).toISOString(); // +1d2h

    // Codex session with EXPIRED primary 5h window (used 45%, but resets_at already passed -> must be 100%)
    fs.writeFileSync(
      path.join(codexDir, 'rollout-codex.jsonl'),
      [
        JSON.stringify({ timestamp: new Date(nowMs - 3600_000).toISOString(), type: 'turn_context', payload: { model: 'gpt-6.2-sol' } }),
        JSON.stringify({
          timestamp: new Date(nowMs - 3600_000).toISOString(),
          type: 'event_msg',
          payload: {
            type: 'token_count',
            rate_limits: {
              primary: { used_percent: 45, resets_at: expiredResetSec },
              secondary: { used_percent: 12, resets_at: Math.floor((nowMs + 5 * 86400_000) / 1000) },
            },
          },
        }),
      ].join('\n') + '\n'
    );

    // Antigravity transcript_full.jsonl with real [quota] 7% remaining
    fs.writeFileSync(
      path.join(brainDir, 'conv-q1', '.system_generated', 'logs', 'transcript_full.jsonl'),
      [
        JSON.stringify({
          type: 'SYSTEM_MESSAGE',
          created_at: new Date(nowMs - 30_000).toISOString(),
          content: `[quota] model gemini-4-neon-high is low on quota (7% remaining, resets at ${futureResetIso})`,
        }),
        JSON.stringify({
          type: 'PLANNER_RESPONSE',
          created_at: new Date(nowMs - 10_000).toISOString(),
          model: 'gemini-4-neon-high',
          input_tokens: 4000,
          output_tokens: 1000,
          cache_read_tokens: 20000,
        }),
      ].join('\n') + '\n'
    );

    // Claude with 2 models (must NOT crowd out Gemini from top 3!)
    fs.writeFileSync(
      path.join(claudeDir, 'c1.jsonl'),
      [
        JSON.stringify({
          timestamp: new Date(nowMs - 20_000).toISOString(),
          message: { id: 'm1', model: 'claude-fable-5-2', usage: { input_tokens: 10000, output_tokens: 2000 } },
        }),
        JSON.stringify({
          timestamp: new Date(nowMs - 15_000).toISOString(),
          message: { id: 'm2', model: 'claude-sonnet-5-5', usage: { input_tokens: 8000, output_tokens: 1000 } },
        }),
      ].join('\n') + '\n'
    );

    const { quotas } = collectLocalTelemetry({ codexDir, claudeDir, brainDir, nowMs });
    // The two Claude models are folded into one row, so there is exactly one row per provider.
    assert.equal(quotas.length, 3);
    // Top 3 must interleave 1 per provider: Codex, Gemini, Claude
    assert.equal(quotas[0].model, 'gpt-6.2-sol');
    assert.equal(quotas[0].remainingPct, 100, 'Expired Codex 5h window must reset to 100%');
    assert.equal(quotas[1].model, 'gemini-4-neon-high');
    assert.equal(quotas[1].remainingPct, 7, 'Antigravity [quota] must report exact 7%');
    assert.match(quotas[1].resetLabel, /1d2h/);
    assert.equal(quotas[2].model, 'claude-fable-5-2', 'Merged row is named after the most-used Claude model');
    assert.equal(quotas[2].remainingPct, null);
    assert.deepEqual(
      quotas[2].mergedModels.map((m) => m.model),
      ['claude-fable-5-2', 'claude-sonnet-5-5']
    );

    fs.rmSync(tmpBase, { recursive: true, force: true });
  });

  it('21. Only the board\'s own page may call the API: foreign origins and rebinding hosts get 403', async () => {
    const before = await apiJson('GET', '/api/state');

    const foreign = await fetch(`${BASE_URL}/api/workspace/clear`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Origin: 'https://evil.example' },
      body: '{}',
    });
    assert.equal(foreign.status, 403);
    assert.equal(foreign.headers.get('access-control-allow-origin'), null);

    const preflight = await fetch(`${BASE_URL}/api/master/chat`, {
      method: 'OPTIONS',
      headers: { Origin: 'https://evil.example', 'Access-Control-Request-Method': 'POST' },
    });
    assert.equal(preflight.status, 403);

    const opaque = await fetch(`${BASE_URL}/api/state`, { headers: { Origin: 'null' } });
    assert.equal(opaque.status, 403);

    const rebound = await new Promise((resolve, reject) => {
      const req = http.request(
        { host: '127.0.0.1', port: TEST_PORT, path: '/api/state', headers: { Host: 'evil.example' } },
        (res) => {
          res.resume();
          resolve(res.statusCode);
        }
      );
      req.on('error', reject);
      req.end();
    });
    assert.equal(rebound, 403);

    const own = await fetch(`${BASE_URL}/api/state`, { headers: { Origin: BASE_URL } });
    assert.equal(own.status, 200);

    const after = await apiJson('GET', '/api/state');
    assert.equal(after.data.tracks.length, before.data.tracks.length, 'Rejected calls must not change state');
  });
});
