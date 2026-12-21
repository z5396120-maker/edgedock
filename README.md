# EdgeDock

**English** · [简体中文](README.zh-CN.md)

<p align="center">
  <a href="https://github.com/z5396120-maker/edgedock/releases/latest"><img alt="Download for Mac" src="https://img.shields.io/github/v/release/z5396120-maker/edgedock?label=Download%20for%20Mac&logo=apple&color=0a84ff"></a>
  <img alt="macOS 13+ · Apple silicon" src="https://img.shields.io/badge/macOS-13%2B%20%C2%B7%20Apple%20silicon-333">
  <img alt="Works with Claude Code, Codex, Antigravity" src="https://img.shields.io/badge/works%20with-Claude%20Code%20%C2%B7%20Codex%20%C2%B7%20Antigravity-d97757">
  <img alt="MCP server" src="https://img.shields.io/badge/MCP-server-6e56cf">
  <a href="LICENSE"><img alt="License: PolyForm Noncommercial" src="https://img.shields.io/badge/license-PolyForm%20Noncommercial-555"></a>
</p>

**Every AI coding session on your Mac, on one rail at the edge of your screen.**

> **Before you install**
> - **macOS blocks the first launch**: the app has no paid Apple signature. Step 3 of [Get it](#get-it-mac) shows how to let it open.
> - **"Connect" edits your AI tools' settings**: it registers EdgeDock with Claude Code, Codex and Antigravity, and adds an approval hook and a short rules block. The exact files are [listed here](#what-connect-changes). Each file is first backed up as `<file>.edgedock.bak`.
> - **Your data stays on this Mac**: the board listens only on `127.0.0.1`, uploads nothing, and keeps its data in `~/Library/Application Support/EdgeDock`.
> - **You can undo it any time**: see [Removing EdgeDock](#removing-edgedock).

<p align="center">
  <img src="docs/media/en/overview.webp" alt="Hovering the bookmarks, checking quota and opening a session" width="640" />
</p>

EdgeDock keeps a slim rail docked at the screen edge. Each Claude Code, Codex and Antigravity session you have running gets a bookmark on it. At a glance you can see how far each one has got, which one is waiting for you, and how much quota each vendor has left. When a session needs you (a permission to approve, a question to answer, a result to review), its bookmark lights up, and you can answer it right there without hunting for the right window.

You keep working the way you already do. EdgeDock reads your sessions on its own and needs no new commands.

<p align="center">
  <img src="docs/media/en/01-rail.png" alt="EdgeDock's rail at the right edge of the screen, next to a code editor" width="900" />
</p>

## What it does

| | |
|---|---|
| **One rail for every session.** Claude Code, Codex and Antigravity sessions are found automatically. Each bookmark shows its step progress, what it is doing right now, and whether it waits for you. | <img src="docs/media/en/02-bookmark.png" width="420" /> |
| **A session panel that reads like the apps.** Steps, the conversation with Markdown, the current activity ("Running: npm test"), and a box to send a message to the real session. | <img src="docs/media/en/03-session.png" width="420" /> |
| **Approve from the rail.** When Claude Code or Codex asks to run a command or edit a file, click Allow / Deny (or Claude's own "always allow") on the rail. The app's own prompt stays; whichever you answer first counts. | <img src="docs/media/en/04-approval.png" width="420" /> |
| **Answer questions in place.** Multiple-choice questions from the sessions show as a card with the options. | <img src="docs/media/en/05-question.png" width="420" /> |
| **See what finished.** A finished turn shows its recap and the next step it suggests. | <img src="docs/media/en/06-next-step.png" width="420" /> |
| **Quota for every vendor.** The 5-hour and 7-day windows of OpenAI, Google and Anthropic, read from the tools' own data, with reset times. | <img src="docs/media/en/07-quota.png" width="420" /> |

When the pointer is away, the rail tucks into the screen edge and leaves only a thin strip per session in its status colour; a strip slowly pulses when that session waits for you, and touching the edge brings the rail back. Turn it off under the EdgeDock menu bar icon ("Tuck Into Edge When Idle").

The interface is in Chinese or English, following your Mac's language.

### Approving a command in one click

<p align="center"><img src="docs/media/en/approve.webp" alt="A Codex session asks to run a command; it is approved from the rail" width="640" /></p>

### A question waiting for you

<p align="center"><img src="docs/media/en/question.webp" alt="An Antigravity session asks which colors to use" width="640" /></p>

Full-length videos are attached to each [release](https://github.com/z5396120-maker/edgedock/releases/latest).

*All screenshots and videos use a made-up demo workspace.*

## Get it (Mac)

No Node, Rust or terminal needed.

1. Download `EdgeDock-…-mac-apple-silicon.dmg` from [Releases](https://github.com/z5396120-maker/edgedock/releases/latest) (Apple silicon, macOS 13 or later).
2. Open it and drag **EdgeDock** into **Applications**.
3. The first time, macOS blocks it, because the app has no paid Apple signature. It looks like nothing happens. Either:
   - close the message → **System Settings → Privacy & Security**, scroll to the bottom → **Open Anyway** → enter your password → **Open**; or
   - in Terminal run `xattr -dr com.apple.quarantine "/Applications/EdgeDock.app"`, then open the app.
4. When it asks **Connect EdgeDock to your AI coding tools?**, click **Connect**. It finds Claude Code, Codex and Antigravity on your Mac and backs up their settings before changing anything. Restart those tools (or start a new session) and they show up on the rail. You can connect again any time from the EdgeDock menu-bar icon → **Connect AI Coding Tools…**.

The board runs at `http://127.0.0.1:3456/` (another free port if that one is taken) and only answers its own page and local tools. Data stays in `~/Library/Application Support/EdgeDock`.

### What "Connect" changes

- **Claude Code**: registers the `edgedock` MCP server in `~/.claude.json`, adds a status line (for the official quota) and a `PermissionRequest` hook in `~/.claude/settings.json`, and adds a short rules block to `~/.claude/CLAUDE.md`.
- **Codex**: registers the MCP server and the `PermissionRequest` hook in `~/.codex/config.toml`, and adds the rules block to `~/.codex/AGENTS.md`. Codex runs a hook only once it is trusted. EdgeDock trusts its own hook the way Codex's `/hooks` screen does: it uses the hook fingerprint that Codex itself reports. Your other hooks still wait for your review. If a Codex update asks again, the board fixes it, or tells you once where to click.
- **Antigravity**: registers the MCP server in `~/.gemini/config/mcp_config.json`, and adds the rules block to `~/.gemini/GEMINI.md`.

Your own status line, hooks and servers are kept. With the board closed, the hooks step aside at once and the apps ask you as usual.

### Removing EdgeDock

The hooks, the status line and the MCP server all run the program inside the app, so clean the settings first, then delete the app.

1. Open the files listed above and delete the entries named `edgedock`, everything between `# >>> edgedock` and `# <<< edgedock`, and the rules between `<!-- edgedock-mcp-rules:start -->` and `<!-- edgedock-mcp-rules:end -->`.
   - Or put the backup `<file>.edgedock.bak` back in place. It is the file as it was before EdgeDock first touched it, so changes you made to that file since then are lost.
2. Quit EdgeDock and drag it from Applications to the Trash.
3. To delete the data, remove `~/Library/Application Support/EdgeDock`.

To pause it, just quit EdgeDock: with the board closed, the hooks step aside at once and the apps ask you as usual.

## Build from source

```bash
git clone https://github.com/z5396120-maker/edgedock.git
cd edgedock
npm install
npm run build
npm start            # builds the Rust backend, then serves the board
npm run build:app    # the macOS app: dist-app/EdgeDock.app
npm test             # Rust unit tests + end-to-end tests on an isolated port
```

The backend is a single Rust program (`backend/`). Node is only used to build the page.

## For agents and other tools

EdgeDock is also an MCP server with five small tools, so agents can report plans and progress themselves, hand work to each other, or ask which vendor has quota left:

- `edgedock_start_plan`: a plan with real steps and sub-agents
- `edgedock_update`: progress, extra steps, reports (`updates[]` for batches; `watch: { pid, logPath, total }` to follow a long command with no tokens)
- `edgedock_fork_plan`: a new version of a plan when the approach changes
- `edgedock_state`: the board's state, answers waiting for the agent, routing advice
- `edgedock_bus`: messages between Claude, Codex, Antigravity and local models (Ollama, LM Studio, any CLI; see [docs/peers.example.json](docs/peers.example.json))

Any MCP client (Cursor, Windsurf, Cline…) can use it:

```json
{ "mcpServers": { "edgedock": { "command": "/Applications/EdgeDock.app/Contents/MacOS/edgedock", "args": ["mcp"] } } }
```

There is also an HTTP API (`POST /api/plans/quick-start`, `POST /api/tasks/:id/progress`, `/api/bus/*`, `GET /api/export?format=md`) and a CLI (`edgedock report-task …`).

## License

[PolyForm Noncommercial 1.0.0](LICENSE). The source is available: you may read, change and share it for personal, study, research and non-profit use. Commercial use needs the author's permission. Earlier versions released under MIT stay under MIT.
