# EdgeDock

**English** · [简体中文](README.zh-CN.md)

<p align="center">
  <a href="https://github.com/z5396120-maker/edgedock/releases/latest"><img alt="Download for Mac" src="https://img.shields.io/github/v/release/z5396120-maker/edgedock?label=Download%20for%20Mac&logo=apple&color=0a84ff"></a>
  <img alt="macOS 13+ · Apple silicon" src="https://img.shields.io/badge/macOS-13%2B%20%C2%B7%20Apple%20silicon-333">
  <img alt="Works with Claude Code, Codex, Antigravity" src="https://img.shields.io/badge/works%20with-Claude%20Code%20%C2%B7%20Codex%20%C2%B7%20Antigravity-d97757">
  <img alt="MCP server" src="https://img.shields.io/badge/MCP-server-6e56cf">
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-2ea44f"></a>
</p>

## Be the boss of your coding agents. It's easy.

EdgeDock is a **control desk for running many AI coding sessions at once** on your Mac. Claude Code, Codex and Antigravity work in parallel; you watch them all, make the calls, hand out work and review the results from one slim rail at the screen edge.

<p align="center">
  <img src="docs/media/en/overview.webp" alt="Hovering the bookmarks, checking quota and opening a session" width="640" />
</p>

Once you run three or five agents, the slow part is often no longer them. It is you, going from window to window: which one is done, which one stopped to wait for you, which ones are changing the same project. EdgeDock puts that in one place, so you can get on with deciding.

- **It is not another coding agent**, and it does not replace your tools. Keep using the apps you have; EdgeDock finds their sessions on its own.
- **It is for** people who keep several AI coding sessions open, or use more than one vendor's agent.

[Get it for Mac](#get-it-mac) · Before installing, see [which settings it changes](#what-connect-changes) and [how to undo it](#removing-edgedock) · Tried it? [Tell me what to improve](#tell-me-what-to-improve)

<p align="center">
  <img src="docs/media/en/01-rail.png" alt="EdgeDock's rail at the right edge of the screen, next to a code editor" width="900" />
</p>

## Being the boss takes four things

### 1. See everyone: who is doing what, at a glance

| | |
|---|---|
| **One bookmark per session.** Claude Code, Codex and Antigravity sessions are found automatically. Each shows its step progress, what it is doing right now, and whether it waits for you. | <img src="docs/media/en/02-bookmark.png" width="420" /> |
| **Quota for every vendor.** The 5-hour and 7-day windows of OpenAI, Google and Anthropic, read from the tools' own data, with reset times. | <img src="docs/media/en/07-quota.png" width="420" /> |

- **One project, one group.** Sessions working in the same folder share a bookmark, with a row of avatars showing each one's state. Click an avatar to talk to that session.
- **Point to switch.** With one session open, rest the pointer on another bookmark to switch to it. Click any other app or the desktop and it closes.
- **They come and go by themselves.** New sessions appear on their own; archive or delete one in its app and it leaves the rail too.
- **Out of the way when idle.** When the pointer leaves, the rail tucks into the screen edge, with a thin strip per session in its status colour. A strip slowly pulses when that session waits for you. Turn it off under the EdgeDock menu bar icon ("Tuck Into Edge When Idle").

### 2. Make the calls: you are asked only when it matters

| | |
|---|---|
| **Approve.** When Claude Code or Codex asks to run a command or edit a file, click Allow / Deny (or Claude's own "always allow") on the rail. The app's own prompt stays; whichever you answer first counts. | <img src="docs/media/en/04-approval.png" width="420" /> |
| **Answer.** Multiple-choice questions from the sessions show as a card with the options. | <img src="docs/media/en/05-question.png" width="420" /> |

When Claude ends a turn with a suggested next step, it shows greyed in the chat box. Press Tab to fill it in, edit, then send. It costs no extra quota.

<p align="center"><img src="docs/media/en/approve.webp" alt="A Codex session asks to run a command; it is approved from the rail" width="640" /></p>

### 3. Lead a team: several vendors' agents on one task

Tell a session that is already working "bring Codex in on this". It becomes the **lead**: it brings members in, hands out the work and manages their permissions. You can also click **Team up** on the rail.

- **Across vendors.** Members can be Codex, Claude or Antigravity. Each has a session of its own that you can open and talk to at any time.
- **Three ways to work.** Split the task, each take a separate part, or all do the same task and then discuss their way to the best result.
- **No overwriting each other.** In a Git project each member edits its own copy, and the lead and you decide what gets merged. Without Git they share one folder and tell each other which files they are about to change.
- **No one outranks the lead.** A member never gets more permission than its lead has. Ordinary requests from Claude and Codex members go to the lead first; deleting, publishing or touching files outside the project still comes to you.

### 4. Review the results: see what got done

| | |
|---|---|
| **Recap and next step.** A finished turn shows its recap and the next step it suggests. | <img src="docs/media/en/06-next-step.png" width="420" /> |
| **Session panel.** Steps, the conversation with Markdown, the current activity ("Running: npm test"), and a box to send a message to the real session. It opens on the latest three rounds. | <img src="docs/media/en/03-session.png" width="420" /> |

- **Open the results in one click.** Web addresses and file paths in the chat are clickable; right-click to copy the full path or show the file in Finder.

The interface is in Chinese or English, following your Mac's language. *All screenshots and videos use a made-up demo workspace.*

## Get it (Mac)

> **Before you install**
> - **macOS blocks the first launch**: the app has no paid Apple signature. Step 3 of [Get it](#get-it-mac) shows how to let it open.
> - **"Connect" edits your AI tools' settings**: it registers EdgeDock with Claude Code, Codex and Antigravity, and adds an approval hook and a short rules block. The exact files are [listed here](#what-connect-changes). Each file is first backed up as `<file>.edgedock.bak`.
> - **Your data stays on this Mac**: the board listens only on `127.0.0.1`, uploads nothing, and keeps its data in `~/Library/Application Support/EdgeDock`.
> - **Agents it starts run as themselves**: if one asks macOS for access, the prompt shows that tool's name, and EdgeDock's own permissions are not passed on. EdgeDock tells them to look only inside the project; for Claude it also blocks common searches of your whole home folder.
> - **You can undo it any time**: see [Removing EdgeDock](#removing-edgedock).

No Node, Rust or terminal needed.

1. Download `EdgeDock-…-mac-apple-silicon.dmg` from [Releases](https://github.com/z5396120-maker/edgedock/releases/latest) (Apple silicon, macOS 13 or later).
2. Open it and drag **EdgeDock** into **Applications**.
3. The first time, macOS blocks it, because the app has no paid Apple signature. It looks like nothing happens. Either:
   - close the message → **System Settings → Privacy & Security**, scroll to the bottom → **Open Anyway** → enter your password → **Open**; or
   - in Terminal run `xattr -dr com.apple.quarantine "/Applications/EdgeDock.app"`, then open the app.
4. When it asks **Connect EdgeDock to your AI coding tools?**, click **Connect**. It finds Claude Code, Codex and Antigravity on your Mac and backs up their settings before changing anything. Restart those tools (or start a new session) and they show up on the rail. You can connect again any time from the EdgeDock menu-bar icon → **Connect AI Coding Tools…**.

The board runs at `http://127.0.0.1:3456/` (another free port if that one is taken) and only answers its own page and local tools. Data stays in `~/Library/Application Support/EdgeDock`.

The first time you open it, EdgeDock explains which permissions it uses and why (Documents, Desktop and Downloads folders, microphone, speech recognition), then asks for all of them in one go. Refuse any you don't need. Without a paid Apple signature, macOS asks again after each update. You can reopen this from **Permissions…** in the menu.

When a new version is out, a small dot appears on the menu bar icon; its menu takes you to the download or skips that version. EdgeDock asks GitHub for the latest version number at most once a day. It sends nothing about you and downloads nothing by itself. Turn it off with **Remind Me of New Versions** in the menu.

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

## Tell me what to improve

EdgeDock is still young, and what you say decides what gets fixed next. **[Leave a comment](https://github.com/z5396120-maker/edgedock/issues/new)**: a sentence or two is enough, in English or Chinese. For example:

- How many sessions do you run at once, and what is the most annoying part?
- What didn't work, or confused you? Your EdgeDock and macOS versions help.
- What do you wish it could do?

You need a GitHub account, and comments are public, so please cover private code or project names in screenshots.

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

EdgeDock is also an MCP server with seven small tools, so agents can team up, hand work to each other, report plans and progress, or ask which vendor has quota left:

- `edgedock_team`: bring other agents in, hand out work, answer members' requests, finish
- `edgedock_crew`: see who else is working in the project, state your role, hand something over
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

[MIT](LICENSE). EdgeDock is open source: use it, change it and share it, commercial use included. Just keep the copyright notice.
