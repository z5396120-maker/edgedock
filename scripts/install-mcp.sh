#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MCP_BIN="$ROOT_DIR/backend/target/release/edgedock"
# node is only used below to edit the clients' config files safely.
NODE_BIN="$(command -v node)"

if [ ! -x "$MCP_BIN" ]; then
  (cd "$ROOT_DIR/backend" && cargo build --release)
fi

echo "Using MCP server: $MCP_BIN mcp"

# 1. Register into Claude Code (user scope)
if command -v claude >/dev/null 2>&1; then
  claude mcp remove -s user edgedock >/dev/null 2>&1 || true
  claude mcp add --scope user edgedock -- "$MCP_BIN" mcp
  echo "[OK] Registered 'edgedock' MCP server in Claude Code (user scope)."
else
  echo "[SKIP] 'claude' CLI not found in PATH."
fi

# 1b. Claude Code status line: the only local source of Claude's official 5h/7d percentages.
#     Never replaces a status line the user already has.
CLAUDE_SETTINGS="$HOME/.claude/settings.json"
mkdir -p "$HOME/.claude"
"$NODE_BIN" - "$CLAUDE_SETTINGS" "$MCP_BIN" <<'EOF'
const fs = require('node:fs');
const [settingsPath, bin] = process.argv.slice(2);
let settings = {};
let readable = true;
if (fs.existsSync(settingsPath)) {
  try {
    settings = JSON.parse(fs.readFileSync(settingsPath, 'utf8'));
  } catch {
    readable = false;
  }
}
const current = settings.statusLine;
if (!readable) {
  console.log(`[SKIP] ${settingsPath} is not valid JSON; status line left untouched.`);
} else if (current && !String(current.command || '').includes('edgedock')) {
  console.log('[SKIP] Claude Code already has a status line; Claude quota stays usage-only.');
} else {
  settings.statusLine = { type: 'command', command: `"${bin}" statusline`, refreshInterval: 60 };
  const tmp = `${settingsPath}.tmp-${process.pid}`;
  fs.writeFileSync(tmp, JSON.stringify(settings, null, 2) + '\n', 'utf8');
  fs.renameSync(tmp, settingsPath);
  console.log('[OK] Claude Code status line reports official quota to EdgeDock.');
}
EOF

# 2. Register into Codex App (~/.codex/config.toml) safely & idempotently
CODEX_DIR="$HOME/.codex"
CODEX_CFG="$CODEX_DIR/config.toml"
mkdir -p "$CODEX_DIR"

if [ -f "$CODEX_CFG" ]; then
  if [ ! -f "$CODEX_CFG.bak" ]; then
    cp "$CODEX_CFG" "$CODEX_CFG.bak"
  fi
  "$NODE_BIN" - "$CODEX_CFG" "$MCP_BIN" <<'EOF'
import fs from 'node:fs';

const [cfgPath, mcpBin] = process.argv.slice(2);
const raw = fs.readFileSync(cfgPath, 'utf8');
const lines = raw.split(/\r?\n/);

const out = [];
let skipping = false;
for (const line of lines) {
  const trimmed = line.trim();
  if (trimmed === '[mcp_servers.edgedock]' || trimmed.startsWith('[mcp_servers.edgedock.')) {
    skipping = true;
    continue;
  }
  if (skipping && /^\[[^\]]+\]/.test(trimmed)) {
    skipping = false;
  }
  if (!skipping) {
    out.push(line);
  }
}

while (out.length > 0 && out[out.length - 1].trim() === '') {
  out.pop();
}

out.push('');
out.push('[mcp_servers.edgedock]');
out.push(`command = ${JSON.stringify(mcpBin)}`);
out.push('args = ["mcp"]');
out.push('');

fs.writeFileSync(cfgPath, out.join('\n'), 'utf8');
EOF
  echo "[OK] Registered 'edgedock' MCP server in Codex ($CODEX_CFG)."
else
  cat >"$CODEX_CFG" <<EOF
[mcp_servers.edgedock]
command = "$MCP_BIN"
args = ["mcp"]
EOF
  echo "[OK] Created $CODEX_CFG with 'edgedock' MCP server."
fi

# 2b. Register into Gemini / Antigravity (~/.gemini/config/mcp_config.json) safely & idempotently
GEMINI_CFG="$HOME/.gemini/config/mcp_config.json"
if [ -d "$HOME/.gemini/config" ] || [ -f "$GEMINI_CFG" ]; then
  mkdir -p "$HOME/.gemini/config"
  if [ -f "$GEMINI_CFG" ] && [ ! -f "$GEMINI_CFG.bak" ]; then
    cp "$GEMINI_CFG" "$GEMINI_CFG.bak"
  fi
  "$NODE_BIN" - "$GEMINI_CFG" "$MCP_BIN" <<'EOF'
import fs from 'node:fs';

const [cfgPath, mcpBin] = process.argv.slice(2);
let parsed = { mcpServers: {} };
if (fs.existsSync(cfgPath)) {
  const raw = fs.readFileSync(cfgPath, 'utf8').trim();
  if (raw) parsed = JSON.parse(raw);
}
parsed.mcpServers = parsed.mcpServers && typeof parsed.mcpServers === 'object' ? parsed.mcpServers : {};
parsed.mcpServers.edgedock = {
  command: mcpBin,
  args: ['mcp'],
};
const tmp = `${cfgPath}.tmp`;
fs.writeFileSync(tmp, JSON.stringify(parsed, null, 2) + '\n', 'utf8');
fs.renameSync(tmp, cfgPath);
EOF
  echo "[OK] Registered 'edgedock' MCP server in Gemini/Antigravity ($GEMINI_CFG)."
fi

# 3. Sync rules into Claude Code, Codex, and Antigravity/Gemini global instruction files
RULES_FILE="$ROOT_DIR/docs/EDGEDOCK_AGENT_RULES.md"
if [ -f "$RULES_FILE" ]; then
  mkdir -p "$HOME/.claude" "$HOME/.codex" "$HOME/.gemini/config"
  "$NODE_BIN" - "$RULES_FILE" "$HOME/.claude/CLAUDE.md" "$HOME/.codex/AGENTS.md" "$HOME/.gemini/config/GEMINI.md" "$HOME/.gemini/GEMINI.md" <<'EOF'
import fs from 'node:fs';

const [rulesPath, ...targets] = process.argv.slice(2);
const block = fs.readFileSync(rulesPath, 'utf8').trim();
const START = '<!-- edgedock-mcp-rules:start -->';
const END = '<!-- edgedock-mcp-rules:end -->';

for (const target of targets) {
  const existing = fs.existsSync(target) ? fs.readFileSync(target, 'utf8') : '';
  const startIdx = existing.indexOf(START);
  const endIdx = existing.indexOf(END);
  let next;
  if (startIdx !== -1 && endIdx !== -1 && endIdx > startIdx) {
    const before = existing.slice(0, startIdx).trimEnd();
    const after = existing.slice(endIdx + END.length).trimStart();
    next = [before, block, after].filter(Boolean).join('\n\n') + '\n';
  } else {
    const trimmed = existing.trim();
    next = trimmed ? `${trimmed}\n\n${block}\n` : `${block}\n`;
  }
  fs.writeFileSync(target, next, 'utf8');
  console.log(`[OK] Synced EdgeDock agent rules to ${target}`);
}
EOF
fi
