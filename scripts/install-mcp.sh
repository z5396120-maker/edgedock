#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MCP_SCRIPT="$ROOT_DIR/bin/vibeplan-mcp.mjs"
NODE_BIN="$(command -v node)"

if [ ! -x "$MCP_SCRIPT" ]; then
  chmod +x "$MCP_SCRIPT"
fi

echo "Using node: $NODE_BIN"
echo "Using MCP server: $MCP_SCRIPT"

# 1. Register into Claude Code (user scope)
if command -v claude >/dev/null 2>&1; then
  claude mcp remove -s user vibeplan >/dev/null 2>&1 || true
  claude mcp add --scope user vibeplan -- "$NODE_BIN" "$MCP_SCRIPT"
  echo "[OK] Registered 'vibeplan' MCP server in Claude Code (user scope)."
else
  echo "[SKIP] 'claude' CLI not found in PATH."
fi

# 2. Register into Codex App (~/.codex/config.toml) safely & idempotently
CODEX_DIR="$HOME/.codex"
CODEX_CFG="$CODEX_DIR/config.toml"
mkdir -p "$CODEX_DIR"

if [ -f "$CODEX_CFG" ]; then
  if [ ! -f "$CODEX_CFG.bak" ]; then
    cp "$CODEX_CFG" "$CODEX_CFG.bak"
  fi
  "$NODE_BIN" - "$CODEX_CFG" "$NODE_BIN" "$MCP_SCRIPT" <<'EOF'
import fs from 'node:fs';

const [cfgPath, nodeBin, mcpScript] = process.argv.slice(2);
const raw = fs.readFileSync(cfgPath, 'utf8');
const lines = raw.split(/\r?\n/);

const out = [];
let skipping = false;
for (const line of lines) {
  const trimmed = line.trim();
  if (trimmed === '[mcp_servers.vibeplan]' || trimmed.startsWith('[mcp_servers.vibeplan.')) {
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
out.push('[mcp_servers.vibeplan]');
out.push(`command = ${JSON.stringify(nodeBin)}`);
out.push(`args = [${JSON.stringify(mcpScript)}]`);
out.push('');

fs.writeFileSync(cfgPath, out.join('\n'), 'utf8');
EOF
  echo "[OK] Registered 'vibeplan' MCP server in Codex ($CODEX_CFG)."
else
  cat >"$CODEX_CFG" <<EOF
[mcp_servers.vibeplan]
command = "$NODE_BIN"
args = ["$MCP_SCRIPT"]
EOF
  echo "[OK] Created $CODEX_CFG with 'vibeplan' MCP server."
fi

# 2b. Register into Gemini / Antigravity (~/.gemini/config/mcp_config.json) safely & idempotently
GEMINI_CFG="$HOME/.gemini/config/mcp_config.json"
if [ -d "$HOME/.gemini/config" ] || [ -f "$GEMINI_CFG" ]; then
  mkdir -p "$HOME/.gemini/config"
  if [ -f "$GEMINI_CFG" ] && [ ! -f "$GEMINI_CFG.bak" ]; then
    cp "$GEMINI_CFG" "$GEMINI_CFG.bak"
  fi
  "$NODE_BIN" - "$GEMINI_CFG" "$NODE_BIN" "$MCP_SCRIPT" <<'EOF'
import fs from 'node:fs';

const [cfgPath, nodeBin, mcpScript] = process.argv.slice(2);
let parsed = { mcpServers: {} };
if (fs.existsSync(cfgPath)) {
  const raw = fs.readFileSync(cfgPath, 'utf8').trim();
  if (raw) parsed = JSON.parse(raw);
}
parsed.mcpServers = parsed.mcpServers && typeof parsed.mcpServers === 'object' ? parsed.mcpServers : {};
parsed.mcpServers.vibeplan = {
  command: nodeBin,
  args: [mcpScript],
};
const tmp = `${cfgPath}.tmp`;
fs.writeFileSync(tmp, JSON.stringify(parsed, null, 2) + '\n', 'utf8');
fs.renameSync(tmp, cfgPath);
EOF
  echo "[OK] Registered 'vibeplan' MCP server in Gemini/Antigravity ($GEMINI_CFG)."
fi

# 3. Sync rules into Claude Code, Codex, and Antigravity/Gemini global instruction files
RULES_FILE="$ROOT_DIR/docs/VIBEPLAN_AGENT_RULES.md"
if [ -f "$RULES_FILE" ]; then
  mkdir -p "$HOME/.claude" "$HOME/.codex" "$HOME/.gemini/config"
  "$NODE_BIN" - "$RULES_FILE" "$HOME/.claude/CLAUDE.md" "$HOME/.codex/AGENTS.md" "$HOME/.gemini/config/GEMINI.md" "$HOME/.gemini/GEMINI.md" <<'EOF'
import fs from 'node:fs';

const [rulesPath, ...targets] = process.argv.slice(2);
const block = fs.readFileSync(rulesPath, 'utf8').trim();
const START = '<!-- vibeplan-mcp-rules:start -->';
const END = '<!-- vibeplan-mcp-rules:end -->';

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
  console.log(`[OK] Synced VibePlan agent rules to ${target}`);
}
EOF
fi
