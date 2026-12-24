import { createPortal } from 'react-dom';
import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type PointerEvent as ReactPointerEvent } from 'react';
import { api } from '../api';
import { LinkMenu, MessageText, type LinkAction } from './MessageText';
import { QuestionCard } from './QuestionCard';
import { CrewStrip, type CrewSeat } from './CrewStrip';
import {
  AlertTriangle,
  ArrowLeft,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  List,
  ExternalLink,
  GitBranch,
  MessageSquare,
  Moon,
  Sun,
  SunMoon,
  Pin,
  RotateCcw,
  Scale,
  ArrowUp,
  Mic,
  Shield,
  User,
  X,
  Eye,
  EyeOff,
  Gauge,
  Settings,
  Bell,
  BellOff,
  Users,
} from 'lucide-react';
import {
  AGENT_STATUS_LABEL,
  TIER_LABEL,
  TRACK_STATUS_LABEL,
  type Agent,
  type Department,
  type Epic,
  type HarnessSession,
  type MasterMessage,
  type Milestone,
  type ModelQuota,
  type NotificationItem,
  type RevisionEvent,
  type Task,
  type Team,
  type CrewRole,
  type CrewEvent,
  type TeamProvider,
  type Track,
  type UiSkin,
  indexQuotasByModel,
} from '../types';
import { ProgressRing } from './ProgressRing';
import { tr } from '../i18n';

export type DockState = 'collapsed' | 'peek' | 'expanded';
export type DockSide = 'right' | 'left';

type BookmarkTarget = { kind: 'master' } | { kind: 'agent'; agentId: string } | null;

interface SideDockWidgetProps {
  dockState: DockState;
  dockSide: DockSide;
  uiSkin?: UiSkin;
  onToggleSkin?: () => void;
  selectedTrackId: string | null;
  milestones: Milestone[];
  epics: Epic[];
  tracks: Track[];
  tasks: Task[];
  agents: Agent[];
  departments: Department[];
  modelQuotas: ModelQuota[];
  revisions: RevisionEvent[];
  notifications: NotificationItem[];
  masterMessages: MasterMessage[];
  masterChatOpen: boolean;
  openMasterNonce: number;
  quotaBalanceEnabled?: boolean;
  harnessSession?: HarnessSession | null;
  harnessSessions?: HarnessSession[];
  teams?: Team[];
  crewRoles?: Record<string, CrewRole>;
  crewEvents?: CrewEvent[];
  crewLinks?: Record<string, string>;
  onToggleQuotaBalance?: () => Promise<void>;
  onChangeDockState: (state: DockState) => void;
  onToggleSide: () => void;
  onSelectTrack: (trackId: string | null) => void;
  onEnterFullMode: (initialView?: 'org' | 'graph') => void;
  /** Whether the full-screen workbench can be opened (hidden for now). */
  showFullMode?: boolean;
  onToggleMasterChat: () => void;
  onOpenFork: (trackId: string) => void;
  onRestoreTrack: (trackId: string) => Promise<void>;
  onRespond: (
    trackId: string,
    payload: { action: 'reply' | 'approve' | 'reject'; message?: string; selectedOption?: string }
  ) => Promise<void>;
  onMasterChat: (payload: {
    message: string;
    trackId?: string;
    selectedOption?: string;
    action?: 'reply' | 'approve' | 'reject';
  }) => Promise<void>;
}

const PRIORITY_ORDER: Record<Track['status'], number> = {
  needs_input: 0,
  running: 1,
  pending: 2,
  review_ready: 3,
  done: 4,
  superseded: 5,
};

function calcTrackProgress(trackTasks: Task[]): number {
  const active = trackTasks.filter((t) => t.status !== 'cancelled');
  if (active.length === 0) return 0;
  return Math.round(active.reduce((s, t) => s + t.progress, 0) / active.length);
}

// Matches the "x/y 步" count beside it: finished steps count in full, and a step only
// counts partly while its session is actually working on it.
function calcStepProgress(stepTasks: Task[], live: boolean): number {
  const active = stepTasks.filter((t) => t.status !== 'cancelled');
  if (active.length === 0) return 0;
  const sum = active.reduce(
    (s, t) => s + (t.status === 'done' ? 100 : t.status === 'running' && live ? t.progress : 0),
    0
  );
  return Math.round(sum / active.length);
}

function formatShortSec(sec: number): string {
  const s = Math.max(0, Math.round(sec));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  const remM = m % 60;
  return remM > 0 ? `${h}h${remM}m` : `${h}h`;
}

function formatElapsedShort(iso?: string, nowMs = Date.now()): string {
  if (!iso) return '';
  const start = Date.parse(iso);
  if (!Number.isFinite(start)) return '';
  return formatShortSec(Math.max(0, (nowMs - start) / 1000));
}

/** What the user changed about the side rail: pinned sessions in their order, and the ones
 * taken off it. Only the rail changes; the sessions themselves are never touched. */
interface RailPrefs {
  pinned: string[];
  hidden: string[];
  /** Quota lines the user chose not to show on the rail. */
  quotaHidden: string[];
}
const RAIL_KEY = 'edgedock-rail';
const RAIL_AUTO_MAX = 8;
/** Rounds of a conversation shown without asking for earlier ones. */
const CHAT_ROUNDS_OPEN = 3;
const RAIL_RECENT_MS = 24 * 60 * 60_000;

function loadRailPrefs(): RailPrefs {
  try {
    const v = JSON.parse(window.localStorage.getItem(RAIL_KEY) || '{}');
    return {
      pinned: Array.isArray(v.pinned) ? v.pinned.filter((x: unknown) => typeof x === 'string') : [],
      hidden: Array.isArray(v.hidden) ? v.hidden.filter((x: unknown) => typeof x === 'string') : [],
      quotaHidden: Array.isArray(v.quotaHidden) ? v.quotaHidden.filter((x: unknown) => typeof x === 'string') : [],
    };
  } catch {
    return { pinned: [], hidden: [], quotaHidden: [] };
  }
}

/** "想要运行命令": what a permission request is about, by tool. */
const TOOL_ACTION: Record<string, string> = {
  Bash: tr('运行命令', 'run a command'),
  Monitor: tr('运行命令', 'run a command'),
  Edit: tr('修改文件', 'edit a file'),
  MultiEdit: tr('修改文件', 'edit a file'),
  Write: tr('写入文件', 'write a file'),
  NotebookEdit: tr('修改笔记本', 'edit a notebook'),
  apply_patch: tr('修改文件', 'edit files'),
  WebFetch: tr('访问网页', 'fetch a web page'),
  WebSearch: tr('搜索网页', 'search the web'),
  Read: tr('读取文件', 'read a file'),
};

/** "回到原会话": the server opens the session in the app it runs in. Codex threads and
 * Claude Code sessions (desktop or terminal) can be opened; Antigravity has no such link. */
function nativeOpener(m: Agent): { label: string; run: () => void } | null {
  const sid = m.sessionId || '';
  const app = sid.startsWith('codex-')
    ? 'Codex'
    : sid.startsWith('agy-')
    ? 'Antigravity'
    : /^[0-9a-f]{8}-[0-9a-f]{4}-/.test(sid) && m.id.startsWith('agent-auto-claude-')
    ? 'Claude'
    : null;
  if (!app) return null;
  const label = m.openNotice?.state === 'waiting' ? tr('做完后打开 · 取消', 'Opens when done · Cancel') : tr(`回到 ${app}`, `Open in ${app}`);
  return { label, run: () => void api.openSession(sid).catch(() => undefined) };
}

/** "刚刚" / "25 分钟前" / "3 小时前" / "2 天前" — how long ago a session last wrote anything. */
function formatAgo(iso?: string, nowMs = Date.now()): string {
  if (!iso) return '';
  const at = Date.parse(iso);
  if (!Number.isFinite(at)) return '';
  const min = Math.max(0, Math.floor((nowMs - at) / 60000));
  if (min < 1) return tr('刚刚', 'just now');
  if (min < 60) return tr(`${min} 分钟前`, `${min}m ago`);
  const h = Math.floor(min / 60);
  if (h < 24) return tr(`${h} 小时前`, `${h}h ago`);
  return tr(`${Math.floor(h / 24)} 天前`, `${Math.floor(h / 24)}d ago`);
}

/** "13:47" for a reading taken today, "12/13 13:47" otherwise. */
function formatReadingTime(ms?: number): string {
  if (!ms || !Number.isFinite(ms)) return '';
  const d = new Date(ms);
  const hm = d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', hour12: false });
  return d.toDateString() === new Date().toDateString() ? hm : `${d.getMonth() + 1}/${d.getDate()} ${hm}`;
}

/** "1时3分" / "6天14时" / "50分" — the same, short enough for one column. */
function formatUntilShort(atMs: number, nowMs = Date.now()): string {
  const min = Math.max(0, Math.round((atMs - nowMs) / 60000));
  if (min < 60) return tr(`${min}分`, `${min}m`);
  const h = Math.floor(min / 60);
  if (h < 24) return min % 60 ? tr(`${h}时${min % 60}分`, `${h}h${min % 60}m`) : tr(`${h}时`, `${h}h`);
  const d = Math.floor(h / 24);
  return h % 24 ? tr(`${d}天${h % 24}时`, `${d}d${h % 24}h`) : tr(`${d}天`, `${d}d`);
}

/** "1 小时 3 分" / "2 天" — time left until a limit resets. */
function formatUntil(atMs: number, nowMs = Date.now()): string {
  const min = Math.max(0, Math.round((atMs - nowMs) / 60000));
  if (min < 60) return tr(`${min} 分钟`, `${min} min`);
  const h = Math.floor(min / 60);
  if (h < 24) return min % 60 ? tr(`${h} 小时 ${min % 60} 分`, `${h} h ${min % 60} min`) : tr(`${h} 小时`, `${h} h`);
  const d = Math.floor(h / 24);
  return h % 24 ? tr(`${d} 天 ${h % 24} 小时`, `${d} d ${h % 24} h`) : tr(`${d} 天`, `${d} d`);
}

function quotaFillClass(pct: number): string {
  return `dock-qfill ${pct <= 15 ? 'is-low' : pct <= 35 ? 'is-warn' : ''}`;
}

/** One line of the quota card: a product the user works in and its limit windows. */
interface QuotaLine {
  key: string;
  name: string;
  /** Which models the line covers, when one product has several pools. */
  scope?: string;
  windows: { label: '5h' | '7d'; remainingPct: number; resetsAtMs?: number | null }[];
  observedAtMs?: number;
  /** Shown instead of the windows when the vendor gave no figure. */
  note: string;
}

/** The app icon a quota line belongs to. */
const quotaIcon = (key: string) => `/app-icons/${key.startsWith('agy') ? 'agy' : key}.png`;

function buildQuotaLines(quotas: ModelQuota[]): QuotaLine[] {
  const lines: QuotaLine[] = [];
  const fromRow = (key: string, name: string, q: ModelQuota | undefined, missing: string): QuotaLine => ({
    key,
    name,
    windows: (q?.windows || []).filter((w): w is QuotaLine['windows'][number] => w.label === '5h' || w.label === '7d'),
    observedAtMs: q?.observedAtMs,
    note: q?.windows?.length ? '' : missing,
  });
  const codex = quotas.filter((q) => q.source === 'codex-live');
  if (codex.length) {
    const q = codex.find((x) => x.windows?.length) || codex[0];
    lines.push(fromRow('codex', 'Codex', q, tr(`未读到官方额度 · ${q.remainingLabel}`, `No official quota yet · ${q.remainingLabel}`)));
  }
  const agy = quotas.filter((q) => q.source === 'antigravity-live');
  const agyOfficial = agy.filter((q) => q.windows?.length);
  if (agyOfficial.length) {
    for (const q of agyOfficial) {
      lines.push({
        ...fromRow(`agy-${q.model}`, 'Antigravity', q, ''),
        scope: q.model.startsWith('Gemini') ? tr('Gemini 模型', 'Gemini models') : tr('Claude / GPT 模型', 'Claude / GPT models'),
      });
    }
  } else if (agy.length) {
    lines.push(fromRow('agy', 'Antigravity', undefined, tr('正在向 Antigravity 查询，或它没有登录', 'Asking Antigravity, or it is not signed in')));
  }
  const claude = quotas.find((q) => q.source === 'claude-live');
  if (claude) {
    lines.push(
      fromRow(
        'claude',
        'Claude Code',
        claude,
        tr(
          `未连接官方额度（在终端用一次 Claude Code 即可）· ${claude.remainingLabel.replace(/^5h 已用/, '5 小时已用')}`,
          `Official quota not connected (run Claude Code once in a terminal) · ${claude.remainingLabel.replace(/^5h 已用/, '5h used')}`
        )
      )
    );
  }
  return lines;
}

function ringColor(status: Track['status']): string {
  if (status === 'needs_input') return 'var(--amber-accent)';
  if (status === 'review_ready' || status === 'done') return 'var(--emerald-accent)';
  if (status === 'superseded') return 'var(--text-dim)';
  return 'var(--primary)';
}

function quotaTone(pct: number): string {
  if (pct <= 25) return 'var(--rose)';
  if (pct <= 55) return 'var(--amber)';
  return 'var(--emerald)';
}

/** Which app a session lives in: its tag on the rail and its name in the chat. */
/** The Claude desktop app's own next-step actions, in its words. */
const APP_ACTION_LABELS: Record<string, string> = {
  commit: tr('提交', 'Commit'),
  create_pr: tr('创建 PR', 'Create PR'),
  merge: tr('合并', 'Merge'),
  fix_ci: tr('修 CI', 'Fix CI'),
  address_comments: tr('处理评论', 'Address comments'),
  resolve_conflicts: tr('解决冲突', 'Resolve conflicts'),
  verify: tr('验证', 'Verify'),
  archive: tr('归档', 'Archive'),
  new_session: tr('新会话', 'New session'),
};

const VOICE_NAMES: Record<string, string> = {
  claude: tr('Claude 语音', 'Claude voice'),
  codex: tr('Codex 语音', 'Codex voice'),
  antigravity: tr('Antigravity 语音', 'Antigravity voice'),
  apple: tr('本机识别', 'On-device dictation'),
};

/** The start of a title, enough to tell bookmarks apart at a glance. */
function shortLabel(title: string): string {
  const t = title.replace(/^[\s"'“「（(【\[]+/, '');
  // As much as the bookmark can show; the rest is cut off by its width.
  return t.slice(0, 12);
}

function clientOf(m: { name: string; model: string }) {
  const label = `${m.name} ${m.model}`.toLowerCase();
  if (label.includes('antigravity') || label.includes('gemini'))
    return { text: 'AGY', cls: 'agy', name: 'Antigravity', glyph: 'G' };
  if (label.includes('codex') || label.includes('gpt'))
    return { text: 'CDX', cls: 'codex', name: 'Codex', glyph: 'X' };
  return { text: 'CC', cls: 'claude', name: 'Claude', glyph: 'C' };
}

/** A session that wrote nothing for this long leaves its crew. */
const CREW_ACTIVE_MS = 2 * 60 * 60 * 1000;
const PANEL_SIZE_KEY = 'edgedock.chatPanelSize';
const CREW_ORDER_KEY = 'edgedock.crewOrder';
type TabTone = 'error' | 'alert' | 'running' | 'done';
/** A crew's bookmark shows the most urgent of its members' states. */
function crewTone(tones: string[]): TabTone {
  for (const t of ['error', 'alert', 'running'] as const) if (tones.includes(t)) return t;
  return 'done';
}
function crewStatus(states: { tone: string; asking: boolean; approving: boolean }[]): string {
  const n = states.length;
  const waiting = states.filter((x) => x.tone === 'alert' || x.tone === 'error').length;
  const running = states.filter((x) => x.tone === 'running').length;
  return [
    tr(`${n} 个会话`, `${n} sessions`),
    waiting ? tr(`${waiting} 个等你`, `${waiting} waiting for you`) : '',
    running ? tr(`${running} 个在干活`, `${running} working`) : '',
  ]
    .filter(Boolean)
    .join(' · ');
}

/** What a rail bookmark is doing, as far as sounds care. */
type DockSoundKind = 'error' | 'attention' | 'review' | 'running' | 'idle';
type DockSound = 'error' | 'attention' | 'done';
const SOUND_KEY = 'edgedock-sound';
const SOUND_RANK: Record<DockSound, number> = { error: 3, attention: 2, done: 1 };

/** Which sound a change from `prev` to `next` deserves, if any. */
function soundFor(prev: DockSoundKind, next: DockSoundKind): DockSound | null {
  if (next === prev) return null;
  if (next === 'error') return 'error';
  if (next === 'attention') return 'attention';
  if (next === 'review' || (next === 'idle' && prev === 'running')) return 'done';
  return null;
}

/** A soft tone for the board opened in a browser, where the app cannot play system sounds. */
function playWebTone(sound: DockSound) {
  try {
    const Ctx = window.AudioContext || (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!Ctx) return;
    const ctx = new Ctx();
    const notes = sound === 'error' ? [330, 247] : sound === 'attention' ? [880, 1175] : [660, 990];
    notes.forEach((f, i) => {
      const o = ctx.createOscillator();
      const g = ctx.createGain();
      const t = ctx.currentTime + i * 0.14;
      o.frequency.value = f;
      g.gain.setValueAtTime(0.0001, t);
      g.gain.exponentialRampToValueAtTime(0.12, t + 0.02);
      g.gain.exponentialRampToValueAtTime(0.0001, t + 0.22);
      o.connect(g).connect(ctx.destination);
      o.start(t);
      o.stop(t + 0.24);
    });
    window.setTimeout(() => void ctx.close(), 800);
  } catch {
    /* no sound is fine */
  }
}

/**
 * Plays one short sound when a session on the rail starts waiting on you, finishes, or breaks.
 * Nothing plays for what was already so when the board opened, the same sound for the same
 * session stays quiet for a while, and several changes at once give one sound, the most urgent.
 */
function useDockSounds(
  kinds: Record<string, DockSoundKind>,
  on: boolean,
  bridge: { postMessage: (b: unknown) => void } | undefined
) {
  const seen = useRef<Record<string, DockSoundKind> | null>(null);
  const lastFor = useRef<Record<string, number>>({});
  const lastAny = useRef(0);
  useEffect(() => {
    const before = seen.current;
    seen.current = { ...(before || {}), ...kinds };
    if (!before || !on) return;
    const now = Date.now();
    let pick: DockSound | null = null;
    for (const [id, next] of Object.entries(kinds)) {
      const sound = soundFor(before[id] ?? 'idle', next);
      if (!sound) continue;
      const key = `${id}:${sound}`;
      if (now - (lastFor.current[key] || 0) < 15000) continue;
      lastFor.current[key] = now;
      if (!pick || SOUND_RANK[sound] > SOUND_RANK[pick]) pick = sound;
    }
    if (!pick || now - lastAny.current < 1500) return;
    lastAny.current = now;
    if (bridge) bridge.postMessage({ sound: pick });
    else playWebTone(pick);
  });
}

export function SideDockWidget({
  dockState,
  dockSide,
  selectedTrackId,
  milestones,
  epics,
  tracks,
  tasks,
  agents,
  departments,
  modelQuotas,
  revisions,
  notifications,
  masterMessages,
  masterChatOpen,
  openMasterNonce,
  quotaBalanceEnabled = false,
  harnessSession = null,
  harnessSessions = [],
  teams = [],
  crewRoles = {},
  crewEvents = [],
  crewLinks = {},
  onToggleQuotaBalance,
  onChangeDockState,
  onToggleSide,
  onSelectTrack,
  onToggleMasterChat,
  onOpenFork,
  onRestoreTrack,
  onRespond,
  onMasterChat,
}: SideDockWidgetProps) {
  const [activeBookmark, setActiveBookmark] = useState<BookmarkTarget>(null);
  const [detailTab, setDetailTab] = useState<'plan' | 'lineage' | 'logs'>('plan');
  const [selectedOption, setSelectedOption] = useState('');
  const [replyText, setReplyText] = useState('');
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [sendError, setSendError] = useState<string | null>(null);
  /** Next-step boxes you already acted on or closed, so they leave the chat at once. */
  const [doneSteps, setDoneSteps] = useState<string[]>(() => {
    try {
      return JSON.parse(localStorage.getItem('edgedock.doneNextSteps') || '[]');
    } catch {
      return [];
    }
  });
  useEffect(() => {
    try {
      localStorage.setItem('edgedock.doneNextSteps', JSON.stringify(doneSteps));
    } catch {
      /* storage off: the box still closes for now */
    }
  }, [doneSteps]);
  const [submitting, setSubmitting] = useState(false);
  // "拉人协作": bring other agents in on the open session's task.
  const [teamFormOpen, setTeamFormOpen] = useState(false);
  const [teamPick, setTeamPick] = useState<TeamProvider[]>([]);
  const [teamMode, setTeamMode] = useState<'split' | 'solo' | 'race'>('split');
  const [teamNote, setTeamNote] = useState('');
  const [teamSending, setTeamSending] = useState(false);
  const [teamNotice, setTeamNotice] = useState<string | null>(null);
  // Who can be pulled in: the other two apps (a session doesn't pull in its own kind).
  const teamCandidates = (sid?: string): TeamProvider[] => {
    const own: TeamProvider = (sid || '').startsWith('codex-') ? 'codex' : (sid || '').startsWith('agy-') ? 'antigravity' : 'claude';
    return (['codex', 'claude', 'antigravity'] as TeamProvider[]).filter((p) => p !== own);
  };
  const [selectedMasterId, setSelectedMasterId] = useState<string | null>(null);
  const [expandedTracks, setExpandedTracks] = useState<Record<string, boolean>>({});
  const [showHistoryStages, setShowHistoryStages] = useState(false);
  const [showClosedSubs, setShowClosedSubs] = useState(false);
  const [expandedAgents, setExpandedAgents] = useState<Record<string, boolean>>({});
  const [hoveredTab, setHoveredTab] = useState<string | null>(null);
  // Dark, white, or whatever the system is using right now.
  const [toneChoice, setToneChoice] = useState<'auto' | 'dark' | 'light'>(() => {
    try {
      const saved = window.localStorage.getItem('edgedock-dock-tone');
      return saved === 'light' || saved === 'dark' ? saved : 'auto';
    } catch {
      return 'auto';
    }
  });
  const [systemLight, setSystemLight] = useState(
    () => window.matchMedia?.('(prefers-color-scheme: light)').matches ?? false
  );
  useEffect(() => {
    const mq = window.matchMedia?.('(prefers-color-scheme: light)');
    if (!mq) return;
    const onChange = (e: MediaQueryListEvent) => setSystemLight(e.matches);
    mq.addEventListener('change', onChange);
    return () => mq.removeEventListener('change', onChange);
  }, []);
  const dockTone: 'dark' | 'light' = toneChoice === 'auto' ? (systemLight ? 'light' : 'dark') : toneChoice;
  const cycleTone = () => {
    setToneChoice((prev) => {
      const next = prev === 'auto' ? 'dark' : prev === 'dark' ? 'light' : 'auto';
      try {
        window.localStorage.setItem('edgedock-dock-tone', next);
      } catch {
        // ignore storage errors
      }
      return next;
    });
  };
  const toneNext = toneChoice === 'auto' ? tr('深色', 'Dark') : toneChoice === 'dark' ? tr('白色', 'Light') : tr('跟随系统', 'System');
  const toneNow =
    toneChoice === 'auto' ? tr('跟随系统', 'System') : toneChoice === 'dark' ? tr('深色', 'Dark') : tr('白色', 'Light');
  const [showSteps, setShowSteps] = useState(true);
  /** The file card whose right-click menu is open, and the one whose path was just copied. */
  const [fileMenu, setFileMenu] = useState<{ path: string; at: { x: number; y: number }; within: DOMRect } | null>(null);
  const [copiedFile, setCopiedFile] = useState<string | null>(null);
  const onFileMenu = (action: LinkAction) => {
    const path = fileMenu?.path;
    setFileMenu(null);
    if (!path) return;
    if (action !== 'copy') {
      void api.openSessionFile(path, action === 'reveal').catch(() => undefined);
      return;
    }
    void api
      .copySessionFilePath(path)
      .then((r) => {
        if (!r.ok) return;
        setCopiedFile(path);
        window.setTimeout(() => setCopiedFile((p) => (p === path ? null : p)), 1800);
      })
      .catch(() => undefined);
  };
  const [showOlderRounds, setShowOlderRounds] = useState(false);
  const [railPrefs, setRailPrefs] = useState<RailPrefs>(loadRailPrefs);
  const [railMenu, setRailMenu] = useState<string | null>(null);
  const [railMerge, setRailMerge] = useState(false);
  // The chat panel's size, set by dragging its edges and kept between openings.
  const [panelSize, setPanelSize] = useState<{ w?: number; h?: number }>(() => {
    try {
      return JSON.parse(window.localStorage.getItem(PANEL_SIZE_KEY) || '{}') || {};
    } catch {
      return {};
    }
  });
  const fitPanel = (size: { w?: number; h?: number }) => ({
    w: size.w == null ? undefined : Math.round(Math.min(Math.max(size.w, 360), Math.max(360, window.innerWidth - 110))),
    h: size.h == null ? undefined : Math.round(Math.min(Math.max(size.h, 360), Math.max(360, window.innerHeight - 24))),
  });
  /** Drag one edge (or corner) of the chat panel. The panel sits beside the rail, centred top
   *  to bottom, so the far side moves 1:1 and a top or bottom edge moves both ends (×2). */
  const startPanelResize = (edges: { x?: boolean; top?: boolean; bottom?: boolean }) => (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    const stack = (e.currentTarget as HTMLElement).closest('.master-popover-stack') as HTMLElement | null;
    const card = stack?.querySelector('.master-chat-subcard') as HTMLElement | null;
    if (!stack || !card) return;
    const start = { x: e.clientX, y: e.clientY, w: stack.getBoundingClientRect().width, h: card.getBoundingClientRect().height };
    const away = dockSide === 'right' ? -1 : 1;
    let last = { w: panelSize.w, h: panelSize.h };
    const move = (ev: PointerEvent) => {
      const dx = ev.clientX - start.x;
      const dy = ev.clientY - start.y;
      last = fitPanel({
        w: edges.x ? start.w + away * dx : panelSize.w,
        h: edges.top ? start.h - 2 * dy : edges.bottom ? start.h + 2 * dy : panelSize.h,
      });
      setPanelSize(last);
    };
    const up = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      document.body.classList.remove('is-panel-resizing');
      try {
        window.localStorage.setItem(PANEL_SIZE_KEY, JSON.stringify(last));
      } catch {
        /* private mode: the size just isn't kept */
      }
    };
    document.body.classList.add('is-panel-resizing');
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  };
  const resetPanelSize = () => {
    setPanelSize({});
    try {
      window.localStorage.removeItem(PANEL_SIZE_KEY);
    } catch {
      /* ignore */
    }
  };
  const fittedPanel = fitPanel(panelSize);
  // The order you dragged each crew's avatars into, by crew (kept between openings).
  const [crewOrder, setCrewOrder] = useState<Record<string, string[]>>(() => {
    try {
      return JSON.parse(window.localStorage.getItem(CREW_ORDER_KEY) || '{}') || {};
    } catch {
      return {};
    }
  });
  const saveCrewOrder = (key: string, ids: string[]) => {
    setCrewOrder((cur) => {
      const next = { ...cur, [key]: ids };
      try {
        window.localStorage.setItem(CREW_ORDER_KEY, JSON.stringify(next));
      } catch {
        /* not kept */
      }
      return next;
    });
  };
  const railOrderRef = useRef<string[]>([]);
  // Dragging a bookmark up or down the rail: where it started, and where it would land.
  const [railDrag, setRailDrag] = useState<{
    id: string; startX: number; startY: number; dy: number; moved: boolean;
    /** Dragged sideways: the whole rail is being moved to the other side. `gx` is the
     * pointer, `armed` means it is past the middle, so letting go switches sides. */
    side?: boolean; gx?: number; armed?: boolean;
    /** Where it started, where it would land, slot centres and spacing measured at press. */
    from: number; to: number; centers: number[]; pitch: number;
  } | null>(null);
  const [railLanded, setRailLanded] = useState(false);
  // In the desktop app the rail's window covers only one side of the screen, so the app
  // itself draws the outline that follows the pointer and decides where it lands.
  const sideBridge = (window as Window & { webkit?: { messageHandlers?: { edgedock?: { postMessage: (b: unknown) => void } } } })
    .webkit?.messageHandlers?.edgedock;
  useEffect(() => {
    const w = window as Window & { __edgedockSideDragEnd?: () => void };
    w.__edgedockSideDragEnd = () => setRailDrag((d) => (d?.side ? null : d));
    return () => { delete w.__edgedockSideDragEnd; };
  }, []);
  // Esc or leaving the window drops nothing: the bookmark goes back where it was.
  useEffect(() => {
    if (!railDrag) return;
    const cancel = (e?: KeyboardEvent) => {
      if (e && e.key !== 'Escape') return;
      e?.preventDefault();
      sideBridge?.postMessage({ sideDrag: 'cancel' });
      suppressClickRef.current = true;
      window.setTimeout(() => { suppressClickRef.current = false; }, 0);
      setRailDrag(null);
    };
    const onBlur = () => cancel();
    window.addEventListener('keydown', cancel, true);
    window.addEventListener('blur', onBlur);
    return () => { window.removeEventListener('keydown', cancel, true); window.removeEventListener('blur', onBlur); };
  }, [railDrag !== null]);
  const suppressClickRef = useRef(false);
  const updateRail = (fn: (p: RailPrefs) => RailPrefs) =>
    setRailPrefs((prev) => {
      const next = fn(prev);
      try {
        window.localStorage.setItem(RAIL_KEY, JSON.stringify(next));
      } catch {
        /* private mode: the change lasts until the page reloads */
      }
      return next;
    });
  const [showSubs, setShowSubs] = useState(false);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const chatEndRef = useRef<HTMLDivElement | null>(null);
  // Follow new messages only while you are at the bottom, as the agent apps do: reading an
  // earlier reply is not interrupted by the next one arriving.
  const chatAtBottom = useRef(true);

  const hasRunningTasks = tasks.some((t) => t.status === 'running');
  useEffect(() => {
    if (!hasRunningTasks) return;
    setNowMs(Date.now());
    const id = setInterval(() => setNowMs(Date.now()), 10_000);
    return () => clearInterval(id);
  }, [hasRunningTasks]);

  const targetTrack = selectedTrackId ? tracks.find((track) => track.id === selectedTrackId) : null;
  const targetMaster = targetTrack && (
    agents.find((agent) => agent.role === 'master' && agent.id === targetTrack.ownerAgentId) ||
    agents.find((agent) => agent.role === 'master' && targetTrack.sessionId && agent.sessionId === targetTrack.sessionId)
  );
  const handledOpen = useRef(0);
  useEffect(() => {
    if (openMasterNonce === handledOpen.current) return;
    handledOpen.current = openMasterNonce;
    if (targetMaster) setSelectedMasterId(targetMaster.id);
    setActiveBookmark({ kind: 'master' });
    setDetailTab('plan');
    setShowSteps(true);
    setShowSubs(false);
  }, [openMasterNonce, targetMaster]);

  useEffect(() => {
    if (dockState === 'expanded' && masterChatOpen && chatAtBottom.current) {
      chatEndRef.current?.scrollIntoView({ behavior: 'smooth' });
    }
  }, [masterMessages.length, dockState, masterChatOpen]);

  const effectiveBookmark: BookmarkTarget = selectedTrackId
    ? { kind: 'master' }
    : activeBookmark;

  const agentsById = new Map(agents.map((a) => [a.id, a]));
  const deptsById = new Map(departments.map((d) => [d.id, d]));
  const quotaByModel = indexQuotasByModel(modelQuotas);
  const epicsById = new Map(epics.map((e) => [e.id, e]));
  const milestonesById = new Map(milestones.map((m) => [m.id, m]));
  const masterAgents = agents.filter((a) => a.role === 'master');
  const effectiveMasters = masterAgents.length > 0 ? masterAgents : agents.slice(0, 1);
  const selectedMaster =
    targetMaster || effectiveMasters.find((m) => m.id === selectedMasterId) || effectiveMasters[0] || null;
  const master = selectedMaster;
  // Switching conversations while the panel is open: the new one shows its latest message and
  // none of what was opened or scrolled in the previous one.
  const shownMasterId = selectedMaster?.id ?? null;
  useLayoutEffect(() => {
    chatAtBottom.current = true;
    setTeamFormOpen(false);
    chatEndRef.current?.scrollIntoView({ block: 'nearest' });
    document.querySelector('.bookmark-popover .chat-fold-area')?.scrollTo({ top: 0 });
  }, [shownMasterId]);
  const subAgents = agents.filter((a) => a.role === 'sub');

  const unresolved = notifications.filter((n) => !n.resolved);
  const allActiveTracks = tracks
    .filter((t) => t.status !== 'superseded')
    .sort((a, b) => {
      const pa = PRIORITY_ORDER[a.status];
      const pb = PRIORITY_ORDER[b.status];
      if (pa !== pb) return pa - pb;
      return (
        Date.parse(b.updatedAt || b.createdAt || '') -
        Date.parse(a.updatedAt || a.createdAt || '')
      );
    });
  const allSupersededTracks = tracks
    .filter((t) => t.status === 'superseded')
    .sort((a, b) => b.version - a.version);

  const getMasterScope = (m: Agent | null) => {
    if (!m) {
      return {
        mSubs: [] as Agent[],
        mActiveTracks: allActiveTracks,
        mSupersededTracks: allSupersededTracks,
        mTrackIds: new Set(allActiveTracks.map((t) => t.id)),
        mTasks: [] as Task[],
        mProgress: 0,
        mIsWorking: false,
        mHasAlert: false,
      };
    }
    const isSingle = effectiveMasters.length <= 1;
    const directSubIds = new Set(
      subAgents
        .filter((a) => isSingle || a.ownerMasterId === m.id || a.reportsToAgentId === m.id)
        .map((a) => a.id)
    );
    const mActiveTracks = allActiveTracks.filter((tr) => {
      if (isSingle || tr.ownerAgentId === m.id) return true;
      return tasks.some(
        (t) =>
          t.trackId === tr.id &&
          (t.assignedAgentId === m.id || directSubIds.has(t.assignedAgentId))
      );
    });
    const mTrackIds = new Set(mActiveTracks.map((t) => t.id));
    const mSupersededTracks = allSupersededTracks.filter(
      (tr) => isSingle || tr.ownerAgentId === m.id
    );
    const mTasks = tasks
      .filter((t) => mTrackIds.has(t.trackId) && t.status !== 'cancelled')
      .sort((a, b) => (a.order || 0) - (b.order || 0));

    const assignedSubIds = new Set(mTasks.map((t) => t.assignedAgentId));
    const mSubs = subAgents
      .filter(
        (a) =>
          isSingle ||
          a.ownerMasterId === m.id ||
          a.reportsToAgentId === m.id ||
          assignedSubIds.has(a.id)
      )
      .sort((a, b) => {
        const da = a.departmentId || 'zzz';
        const db = b.departmentId || 'zzz';
        if (da !== db) return da.localeCompare(db);
        return a.name.localeCompare(b.name);
      });

    const liveStages = mActiveTracks.filter((tr) => tr.status !== 'done');
    const progressTracks = liveStages.length > 0 ? liveStages : mActiveTracks.slice(0, 1);
    const mCurrentStageIds = new Set(progressTracks.map((tr) => tr.id));

    const mLive = !m.sessionId || m.status === 'working';
    const mProgress = calcStepProgress(mTasks.filter((task) => mCurrentStageIds.has(task.trackId)), mLive);
    const mIsWorking =
      mTasks.some((t) => t.status === 'running') || m.status === 'working';
    // Only a question that is still open counts. Review notices are covered by the track's
    // own review state, and anything left on a finished track is history.
    const openTrackIds = new Set(
      mActiveTracks.filter((tr) => tr.status !== 'done').map((tr) => tr.id)
    );
    const mHasAlert =
      mActiveTracks.some((tr) => tr.status === 'needs_input') ||
      unresolved.some((n) => n.kind === 'needs_input' && openTrackIds.has(n.trackId));

    return {
      mSubs,
      mActiveTracks,
      mSupersededTracks,
      mTrackIds,
      mCurrentStageIds,
      mTasks,
      mProgress,
      mIsWorking,
      mHasAlert,
    };
  };

  const quotaLines = buildQuotaLines(modelQuotas);
  const selectedScope = getMasterScope(selectedMaster);
  const activeTracks = selectedScope.mActiveTracks;
  const overallProgress = selectedScope.mProgress;
  // Use the same stages for both counters; older stages belong in history.
  const currentTasks = selectedScope.mTasks.filter((task) => selectedScope.mCurrentStageIds?.has(task.trackId));
  const runningSubsCount = selectedScope.mSubs.filter(
    (sub) => sub.lifecycle !== 'closed' && sub.status === 'working'
  ).length;

  // The side rail: pinned sessions first, in the order the user gave them; then up to eight
  // others that were active in the last 24 hours (or need you now), most recent first.
  // Everything else waits in the "会话" list.
  /** How you recognise a session: its title, the project folder it works in, when it last did
   * anything — read from its newest task, which carries the live session. */
  const sessionInfo = (m: Agent) => {
    const own = tracks
      .filter((tr) => tr.ownerAgentId === m.id)
      .sort((a, b) => Date.parse(b.updatedAt || b.createdAt || '') - Date.parse(a.updatedAt || a.createdAt || ''));
    const tr = own[0] as (typeof own)[number] & { cwd?: string; harnessSession?: { cwd?: string; updatedAt?: string; name?: string } };
    const hs = tr?.harnessSession;
    const cwd = hs?.cwd || tr?.cwd || (m as Agent & { cwd?: string }).cwd || '';
    const title = (tr?.title || hs?.name || m.name.replace(/^(Claude|Codex|Antigravity)\s*·\s*/, '') || m.name).trim();
    // The session's own last write is the truth; the board touches its tasks for other reasons.
    const at =
      Date.parse(hs?.updatedAt || '') ||
      Math.max(Date.parse(m.lastActivityAt || '') || 0, Date.parse(tr?.updatedAt || '') || 0, Date.parse(m.createdAt || '') || 0);
    return { title, folder: cwd.split('/').filter(Boolean).pop() || '', cwd, at };
  };
  const lastActive = (m: Agent) => sessionInfo(m).at;
  /** The running team a session leads or belongs to. */
  const teamOf = (sid?: string | null): Team | undefined =>
    sid
      ? teams.find((t) => t.status === 'running' && (t.lead.sessionId === sid || t.members.some((mem) => mem.sessionId === sid)))
      : undefined;
  const pinnedMasters = railPrefs.pinned
    .map((id) => effectiveMasters.find((m) => m.id === id))
    .filter((m): m is Agent => Boolean(m));
  const autoMasters = effectiveMasters
    .filter((m) => !railPrefs.pinned.includes(m.id) && !railPrefs.hidden.includes(m.id))
    .filter((m) => {
      const sc = getMasterScope(m);
      return sc.mHasAlert || m.status === 'working' || nowMs - lastActive(m) < RAIL_RECENT_MS;
    })
    .sort((a, b) => lastActive(b) - lastActive(a));
  let railIds = [...pinnedMasters, ...autoMasters].map((m) => m.id);
  // A team's members sit right below its lead, so the sessions of one task read as one group.
  const masterOfSession = (sid?: string | null) => (sid ? effectiveMasters.find((m) => m.sessionId === sid) : undefined);
  for (const team of teams.filter((t) => t.status === 'running')) {
    const lead = masterOfSession(team.lead.sessionId);
    if (!lead || !railIds.includes(lead.id)) continue;
    const memberIds = team.members
      .map((mem) => masterOfSession(mem.sessionId)?.id)
      .filter((id): id is string => Boolean(id) && !railPrefs.hidden.includes(id as string));
    railIds = railIds.filter((id) => !memberIds.includes(id));
    railIds.splice(railIds.indexOf(lead.id) + 1, 0, ...memberIds);
  }
  // Crews: the sessions on the rail that work in one project folder right now (or on one
  // running team) share one bookmark, whichever app each runs in. Each session stays its own
  // avatar inside it, two of the same app included.
  const crewKeyOf = (m: Agent): string | null => {
    const team = teamOf(m.sessionId);
    if (team) return `team:${team.id}`;
    const cwd = sessionInfo(m).cwd.replace(/\/+$/, '');
    if (!cwd) return null;
    const live =
      m.status === 'working' ||
      m.status === 'waiting_human' ||
      Boolean(m.pendingApproval || m.pendingQuestion) ||
      nowMs - lastActive(m) < CREW_ACTIVE_MS;
    if (!live) return null;
    const t = teams.find((x) => x.status === 'running' && x.cwd.replace(/\/+$/, '') === cwd);
    return t ? `team:${t.id}` : `cwd:${cwd}`;
  };
  // Sessions you grouped by hand join, with everything their own crews hold: one key per
  // connected set (a tiny union-find over the keys).
  const keyParent = new Map<string, string>();
  const findKey = (k: string): string => {
    const p = keyParent.get(k);
    if (!p || p === k) return k;
    const root = findKey(p);
    keyParent.set(k, root);
    return root;
  };
  const joinKeys = (a: string, b: string) => {
    const ra = findKey(a);
    const rb = findKey(b);
    if (ra !== rb) keyParent.set(rb, ra);
  };
  const baseKeys = new Map<string, string>();
  for (const id of railIds) {
    const m = effectiveMasters.find((x) => x.id === id);
    if (!m) continue;
    const base = crewKeyOf(m);
    const group = m.sessionId ? crewLinks[m.sessionId] : undefined;
    const key = group ? `link:${group}` : base;
    if (!key) continue;
    if (group && base) joinKeys(key, base);
    baseKeys.set(id, key);
  }
  const crewByKey = new Map<string, Agent[]>();
  for (const id of railIds) {
    const m = effectiveMasters.find((x) => x.id === id);
    const key = baseKeys.get(id);
    if (!m || !key) continue;
    const root = findKey(key);
    crewByKey.set(root, [...(crewByKey.get(root) || []), m]);
  }
  /** Crew of each member, avatars in a steady order (a team's lead first, then by start). */
  const crewOfMember = new Map<string, Agent[]>();
  const crewKeyOfMember = new Map<string, string>();
  for (const [key, list] of crewByKey) {
    if (list.length < 2) continue;
    const team = key.startsWith('team:') ? teams.find((t) => `team:${t.id}` === key) : undefined;
    // Your dragged order first; sessions it doesn't name yet go after, oldest first.
    const saved = crewOrder[key] || [];
    const rank = (x: Agent) => {
      const i = saved.indexOf(x.sessionId || '');
      return i < 0 ? saved.length : i;
    };
    const sorted = [...list].sort((a, b) => {
      const la = team && team.lead.sessionId === a.sessionId ? 0 : 1;
      const lb = team && team.lead.sessionId === b.sessionId ? 0 : 1;
      return (
        rank(a) - rank(b) ||
        la - lb ||
        Date.parse(a.createdAt || '') - Date.parse(b.createdAt || '') ||
        a.id.localeCompare(b.id)
      );
    });
    for (const x of list) {
      crewOfMember.set(x.id, sorted);
      crewKeyOfMember.set(x.id, key);
    }
  }
  // The crew's bookmark takes the place of whichever member sits highest on the rail.
  const crewOfRep = new Map<string, Agent[]>();
  railIds = railIds.filter((id) => {
    const crew = crewOfMember.get(id);
    if (!crew) return true;
    const first = railIds.find((x) => crewOfMember.get(x) === crew);
    if (first !== id) return false;
    crewOfRep.set(id, crew);
    return true;
  });
  // The limit is on bookmarks, not sessions: a crew counts once and never loses a member to it.
  let autoShown = 0;
  railIds = railIds.filter((id) => {
    const held = (crewOfRep.get(id) || []).map((x) => x.id).concat(id);
    if (held.some((x) => railPrefs.pinned.includes(x))) return true;
    autoShown += 1;
    return autoShown <= RAIL_AUTO_MAX;
  });
  /** What a crew is called: its team's title, else its project folder. */
  const crewTitle = (crew: Agent[]) => {
    const key = crewKeyOfMember.get(crew[0].id) || '';
    const team = key.startsWith('team:') ? teams.find((t) => `team:${t.id}` === key) : undefined;
    if (team?.title) return team.title;
    // A hand-made group may span folders: name each once.
    const folders = [...new Set(crew.map((x) => sessionInfo(x).cwd.replace(/\/+$/, '').split('/').filter(Boolean).pop() || ''))].filter(Boolean);
    return folders.join(' + ') || sessionInfo(crew[0]).title;
  };
  /** Rail bookmarks a session (or crew) can be merged with: every other one. */
  const mergeTargets = (crew: Agent[] | undefined, self: Agent) =>
    railIds
      .filter((id) => id !== self.id && !(crew || []).some((x) => x.id === id))
      .map((id) => effectiveMasters.find((x) => x.id === id))
      .filter((x): x is Agent => Boolean(x && x.sessionId));
  // While the pointer is on the rail or a chat is open, nothing jumps: keep the order the
  // user is looking at and only drop or append what came and went.
  if (hoveredTab !== null || dockState === 'expanded') {
    const kept = railOrderRef.current.filter((id) => railIds.includes(id));
    railIds = [...kept, ...railIds.filter((id) => !kept.includes(id))];
  }
  railOrderRef.current = railIds;
  const orderedMasters = railIds
    .map((id) => effectiveMasters.find((m) => m.id === id))
    .filter((m): m is Agent => Boolean(m));
  const offRailMasters = effectiveMasters
    .filter((m) => !railIds.includes(m.id))
    .sort((a, b) => lastActive(b) - lastActive(a));
  const togglePin = (id: string) =>
    updateRail((p) =>
      p.pinned.includes(id)
        ? { ...p, pinned: p.pinned.filter((x) => x !== id) }
        : { ...p, pinned: [...p.pinned, id], hidden: p.hidden.filter((x) => x !== id) }
    );
  const movePinned = (id: string, delta: number) =>
    updateRail((p) => {
      const at = p.pinned.indexOf(id);
      const to = at + delta;
      if (at < 0 || to < 0 || to >= p.pinned.length) return p;
      const pinned = [...p.pinned];
      [pinned[at], pinned[to]] = [pinned[to], pinned[at]];
      return { ...p, pinned };
    });
  /** Drop a dragged bookmark at rail position `to`: it stays exactly where the preview showed.
   * Pinned bookmarks sit on top, so anything shown above it is pinned along with it. */
  const dropOnRail = (id: string, to: number) =>
    updateRail((p) => {
      const others = railOrderRef.current.filter((x) => x !== id);
      const keptPinned = p.pinned.filter((x) => x !== id);
      const above = others.slice(0, Math.max(0, to));
      const pinned = [...above, id, ...keptPinned.filter((x) => !above.includes(x))];
      return { ...p, pinned, hidden: p.hidden.filter((x) => x !== id) };
    });
  const hideFromRail = (id: string) =>
    updateRail((p) => ({ ...p, pinned: p.pinned.filter((x) => x !== id), hidden: [...p.hidden.filter((x) => x !== id), id] }));
  const restoreToRail = (id: string) =>
    updateRail((p) => ({ ...p, pinned: [...p.pinned.filter((x) => x !== id), id], hidden: p.hidden.filter((x) => x !== id) }));

  /** Everything a bookmark shows about one session: its tone (ring colour), status line, steps. */
  const tabState = (m: Agent) => {
          const scope = getMasterScope(m);
          const client = clientOf(m);
          const primaryTrack =
            scope.mActiveTracks.find((tr) => tr.status === 'needs_input' || tr.status === 'running') ||
            [...scope.mActiveTracks].sort(
              (a, b) => Date.parse(b.updatedAt || b.createdAt || '') - Date.parse(a.updatedAt || a.createdAt || '')
            )[0];
          const current = scope.mTasks.filter((task) => scope.mCurrentStageIds?.has(task.trackId));
          const doneTasks = current.filter((t) => t.status === 'done').length;
          const totalTasks = current.length;
          const hasError = scope.mTasks.some((t) => t.status === 'blocked');
          // A review card counts only while it is the latest thing its session touched: once the
          // same session has worked on another task since, the old card is not waiting on you.
          const sessionOf = (tr: (typeof scope.mActiveTracks)[number]) =>
            (tr as { sessionId?: string; harnessSession?: { sessionId?: string } }).sessionId ||
            (tr as { harnessSession?: { sessionId?: string } }).harnessSession?.sessionId ||
            '';
          const outdated = (tr: (typeof scope.mActiveTracks)[number]) =>
            sessionOf(tr) !== '' &&
            tracks.some(
              (other) =>
                other.id !== tr.id &&
                sessionOf(other as typeof tr) === sessionOf(tr) &&
                Date.parse(other.updatedAt || other.createdAt || '') > Date.parse(tr.updatedAt || tr.createdAt || '')
            );
          const needsReview = scope.mActiveTracks.some((tr) => tr.status === 'review_ready' && !outdated(tr));
          // A master bound to a live session is running only while that session is busy;
          // a step left "running" by a session that went quiet does not count.
          // Only the newest task of a session carries its live state; older ones keep a snapshot.
          const sessionBusy = scope.mActiveTracks.some(
            (tr) => !outdated(tr) && (tr as { harnessSession?: { status?: string } }).harnessSession?.status === 'busy'
          );
          const isRunning = m.sessionId ? m.status === 'working' || sessionBusy : scope.mIsWorking;
          const asking = Boolean(m.pendingQuestion);
          const confirming = !m.pendingApproval && m.status === 'working' && Boolean(m.activity?.confirmInApp);
          const approving = Boolean(m.pendingApproval) || confirming;
          const tone = hasError ? 'error' : asking || approving || scope.mHasAlert ? 'alert' : isRunning ? 'running' : needsReview ? 'alert' : 'done';
          const soundKind: DockSoundKind = hasError ? 'error' : asking || approving || scope.mHasAlert ? 'attention' : isRunning ? 'running' : needsReview ? 'review' : 'idle';
          const statusText = hasError
            ? tr('出错 / 卡住', 'Error / stuck')
            : asking
            ? tr('等你回答选择题', 'Waiting for your answer')
            : confirming
            ? tr('等你在 Claude 里确认电脑控制', 'Confirm computer control in Claude')
            : approving
            ? m.pendingApproval?.id
              ? tr('等你批准（点开就能批）', 'Waiting for your approval (open to approve)')
              : tr('等你在原 app 批准', 'Waiting for your approval in the app')
            : scope.mHasAlert
            ? tr('等你回复', 'Waiting for your reply')
            : isRunning
            ? tr('进行中', 'Working')
            : needsReview
            ? tr('等你验收', 'Ready for review')
            : isRunning
            ? tr('进行中', 'Working')
            : totalTasks > 0 && doneTasks === totalTasks
            ? tr('已完成', 'Done')
            : lastActive(m)
            ? tr(
                `空闲 · 最后活动 ${formatAgo(new Date(lastActive(m)).toISOString(), nowMs)}`,
                `Idle · active ${formatAgo(new Date(lastActive(m)).toISOString(), nowMs)}`
              )
            : tr('空闲', 'Idle');
          const runningSubs = scope.mSubs.filter(
            (sub) => sub.lifecycle !== 'closed' && sub.status === 'working'
          ).length;
          return { scope, client, primaryTrack, doneTasks, totalTasks, tone, soundKind, statusText, runningSubs, isRunning, asking, approving };
  };

  /** The avatars of the open session's crew, if it works with others right now. */
  const openCrew = master ? crewOfMember.get(master.id) : undefined;
  const crewSeats: CrewSeat[] = (openCrew || []).map((x) => {
    const st = tabState(x);
    const sid = x.sessionId || '';
    const role = crewRoles[sid];
    const app = clientOf(x).cls as CrewSeat['app'];
    const sameApp = (openCrew || []).filter((y) => clientOf(y).cls === app);
    const team = teamOf(sid);
    const waiting = Boolean(role?.waitingOn) || /等|wait/i.test(role?.role || '');
    const state: CrewSeat['state'] =
      st.tone === 'alert' || st.tone === 'error' ? 'ask' : st.tone === 'running' ? 'work' : waiting ? 'wait' : 'done';
    const fallbackRole =
      team && team.lead.sessionId === sid
        ? tr('组长', 'Lead')
        : state === 'ask'
        ? tr('等你', 'Needs you')
        : state === 'work'
        ? tr('在干活', 'Working')
        : tr('空闲', 'Idle');
    // A reported "doing" goes stale once the session has moved on since.
    const fresh = role?.doing && Date.parse(role.at || '') >= lastActive(x) - 10 * 60 * 1000;
    const doing =
      state === 'ask'
        ? st.statusText
        : (fresh && role?.doing) || (state === 'work' && x.activity?.text) || sessionInfo(x).title;
    return {
      id: x.id,
      sessionId: sid,
      app,
      num: sameApp.length > 1 ? sameApp.indexOf(x) + 1 : undefined,
      state,
      role: role?.role || fallbackRole,
      roleByUser: role?.by === 'user',
      doing,
      name: sessionInfo(x).title,
    };
  });

  // Resolve the EXACT bound live session & scoped messages for the currently selected Main Thread
  const currentPrimaryTrack =
    (selectedTrackId ? tracks.find((t) => t.id === selectedTrackId) : null) ||
    activeTracks[0] ||
    null;
  const activeThreadSession: HarnessSession | null =
    currentPrimaryTrack?.harnessSession ||
    (currentPrimaryTrack?.sessionId
      ? harnessSessions.find((s) => s.sessionId === currentPrimaryTrack.sessionId) || null
      : null) ||
    (master?.sessionId
      ? harnessSessions.find((s) => s.sessionId === master.sessionId) || null
      : null) ||
    (currentPrimaryTrack?.cwd
      ? harnessSessions.find((s) => s.cwd === currentPrimaryTrack.cwd) || null
      : null) ||
    (effectiveMasters.length <= 1 ? harnessSession : null);

  const scopedMasterMessages = masterMessages.filter((m) => {
    if (effectiveMasters.length <= 1) return true;
    if (m.relatedTrackId && selectedScope.mTrackIds.has(m.relatedTrackId)) return true;
    if (activeThreadSession?.sessionId && m.sessionId === activeThreadSession.sessionId) return true;
    if (master?.sessionId && m.sessionId === master.sessionId) return true;
    return false;
  })
    // A message picked up late still belongs where it was said.
    .sort((a, b) => (Date.parse(a.timestamp) || 0) - (Date.parse(b.timestamp) || 0));

  // One round = what you said (in one message or several in a row) plus the answers that
  // followed it. The latest three stay open; earlier ones fold away until asked for.
  const roundStarts = scopedMasterMessages.flatMap((m, i) =>
    m.role === 'user' && scopedMasterMessages[i - 1]?.role !== 'user' ? [i] : []
  );
  const olderRounds = Math.max(0, roundStarts.length - CHAT_ROUNDS_OPEN);
  const visibleMessages =
    showOlderRounds || olderRounds === 0 ? scopedMasterMessages : scopedMasterMessages.slice(roundStarts[olderRounds]);
  useEffect(() => setShowOlderRounds(false), [master?.id, currentPrimaryTrack?.id]);
  // Opening the quota card asks Antigravity for a fresh figure (the server limits it to once a minute).
  useEffect(() => {
    if (hoveredTab === 'quota') void api.refreshQuota().catch(() => undefined);
  }, [hoveredTab]);

  const showPopover = dockState === 'expanded' && effectiveBookmark !== null;

  // Tucked away: once the pointer has left the rail for a moment, the bookmarks slide almost all
  // the way into the screen edge and leave a thin strip in each one's status colour. Touching a
  // strip brings the rail back. On by default; the menu bar item turns it off.
  const [autoTuck, setAutoTuck] = useState(() => {
    try {
      return window.localStorage.getItem('edgedock-autotuck') !== '0';
    } catch {
      return true;
    }
  });
  useEffect(() => {
    const onSet = (e: Event) => setAutoTuck(Boolean((e as CustomEvent<boolean>).detail));
    window.addEventListener('edgedock-autotuck', onSet);
    return () => window.removeEventListener('edgedock-autotuck', onSet);
  }, []);
  // Short sounds when a session needs you, finishes or breaks. On by default; the
  // right-click menu on the quota meters turns them off.
  const [soundOn, setSoundOn] = useState(() => {
    try {
      return window.localStorage.getItem(SOUND_KEY) !== '0';
    } catch {
      return true;
    }
  });
  const toggleSound = () =>
    setSoundOn((on) => {
      try {
        window.localStorage.setItem(SOUND_KEY, on ? '0' : '1');
      } catch {
        /* keeps working for this window */
      }
      return !on;
    });
  const [railHot, setRailHot] = useState(false);
  const [tucked, setTucked] = useState(false);
  const wantTuck =
    autoTuck &&
    Boolean(sideBridge) &&
    dockState === 'peek' &&
    !showPopover &&
    !railHot &&
    !hoveredTab &&
    !railMenu &&
    !railDrag;
  useEffect(() => {
    if (!wantTuck) {
      setTucked(false);
      return;
    }
    const t = window.setTimeout(() => setTucked(true), 900);
    return () => window.clearTimeout(t);
  }, [wantTuck]);

  // The bookmark whose chat is open, if any.
  const openMasterId =
    dockState === 'expanded' && effectiveBookmark?.kind === 'master' ? selectedMaster?.id ?? null : null;

  // The member a crew's bookmark opens on: whoever waits on you, else the newest.
  const crewLeadOf = (crew: Agent[]) =>
    crew.find((x) => ['alert', 'error'].includes(tabState(x).tone)) ||
    [...crew].sort((a, b) => lastActive(b) - lastActive(a))[0];

  // With a panel open, resting the pointer on another bookmark switches to it. The click people
  // still make out of habit then keeps it open instead of closing what just appeared.
  const hoverOpened = useRef<string | null>(null);
  const toggleBookmark = (masterId: string) => {
    if (openMasterId === masterId) {
      if (hoverOpened.current === masterId) hoverOpened.current = null;
      else closePopover();
      return;
    }
    showBookmark(masterId);
  };
  const showBookmark = (masterId: string) => {
    setSelectedMasterId(masterId);
    setShowHistoryStages(false);
    setShowSteps(true);
    setShowSubs(false);
    onSelectTrack(null);
    setActiveBookmark({ kind: 'master' });
    onChangeDockState('expanded');
    if (!masterChatOpen) onToggleMasterChat();
  };

  const hoverSwitch = useRef<(tab: string) => void>(() => undefined);
  hoverSwitch.current = (tab) => {
    const rep = masterAgents.find((m) => m.id === tab);
    if (!openMasterId || !rep || !railIds.includes(tab) || railMenu || railDrag || voice.on) return;
    const group = crewOfRep.get(tab) || [rep];
    if (group.some((m) => m.id === openMasterId)) return;
    const target = crewLeadOf(group).id;
    hoverOpened.current = target;
    showBookmark(target);
  };
  useEffect(() => {
    hoverOpened.current = null;
    if (!hoveredTab) return;
    // Long enough that bookmarks crossed on the way to the panel do not flip it.
    const t = window.setTimeout(() => hoverSwitch.current(hoveredTab), 180);
    return () => window.clearTimeout(t);
  }, [hoveredTab]);

  // The desktop shell stops delivering mouse events once the pointer is off everything we
  // draw, so it tells us when that happens and the popped-out bookmark goes back in.
  useEffect(() => {
    const w = window as unknown as {
      __edgedockPointerLeft?: () => void;
      __edgedockPointerAt?: (x: number, y: number) => void;
    };
    w.__edgedockPointerLeft = () => {
      setHoveredTab(null);
      setRailMenu(null);
      setRailHot(false);
      const focused = document.activeElement;
      if (focused instanceof HTMLElement && focused.closest('.dock-tab')) focused.blur();
    };
    // While another app is in front the web view gets no mouse-move events at all, so the
    // shell reports where the pointer is and the bookmark under it pops out all the same.
    w.__edgedockPointerAt = (x, y) => {
      // At the very edge of the screen the shell's point can land one pixel past the page.
      const cx = Math.min(Math.max(x, 0), window.innerWidth - 1);
      const cy = Math.min(Math.max(y, 0), window.innerHeight - 1);
      let el = document.elementFromPoint(cx, cy);
      // Tucked away, only a 6px strip of each bookmark shows. A pointer against that edge picks
      // the strip at its height, so it neither has to land exactly on 6px nor miss in the gaps.
      const root = document.querySelector('.bookmark-dock-root');
      if (!el?.closest('[data-tab]') && root?.classList.contains('is-tucked')) {
        const left = root.classList.contains('left');
        if (left ? cx <= 14 : cx >= window.innerWidth - 15) {
          const tabs = [...document.querySelectorAll<HTMLElement>('.dock-tabs .dock-tab[data-tab]')];
          el =
            tabs.find((t) => {
              const r = t.getBoundingClientRect();
              return cy >= r.top - 5 && cy <= r.bottom + 5;
            }) ?? el;
        }
      }
      setRailHot(Boolean(el?.closest('.dock-tabs, .dock-tab-flyout, .bookmark-popover')));
      // The gear and its settings card sit inside the quota card but open no quota rows,
      // as with a real mouse.
      if (el?.closest('.dock-settings-btn, .dock-settings')) {
        setHoveredTab(null);
        return;
      }
      setHoveredTab(el?.closest<HTMLElement>('[data-tab]')?.dataset.tab ?? null);
    };
    return () => {
      delete w.__edgedockPointerLeft;
      delete w.__edgedockPointerAt;
    };
  }, []);

  const closePopover = () => {
    setActiveBookmark(null);
    setHoveredTab(null);
    onSelectTrack(null);
    onChangeDockState('peek');
  };

  // A click in another app puts an open bookmark back; only the desktop shell sees it. Dictation
  // keeps the panel open: its words are still coming in.
  useEffect(() => {
    if (!showPopover) return;
    const w = window as Window & { __edgedockOutsideClick?: () => void };
    w.__edgedockOutsideClick = () => {
      if (!voice.on) closePopover();
    };
    return () => { delete w.__edgedockOutsideClick; };
  });

  // Esc puts an open bookmark back.
  useEffect(() => {
    if (!showPopover) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') closePopover();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  });

  const getAgentLiveSummary = (agent: Agent) => {
    const activeTrackIds = new Set(activeTracks.map((t) => t.id));
    const myTasks = tasks.filter(
      (t) => t.assignedAgentId === agent.id && activeTrackIds.has(t.trackId)
    );
    const current =
      myTasks.find((t) => t.status === 'blocked') ||
      myTasks.find((t) => t.status === 'running') ||
      myTasks.find((t) => t.status === 'todo');
    if (current) {
      return { doing: current.title, pct: current.progress, tasks: myTasks };
    }
    const done = myTasks.find((t) => t.status === 'done');
    return {
      doing: done ? tr(`已完成：${done.title}`, `Done: ${done.title}`) : AGENT_STATUS_LABEL[agent.status],
      pct: done ? 100 : 0,
      tasks: myTasks,
    };
  };

  const draftKey = currentPrimaryTrack?.id ?? master?.id ?? 'default';
  const chatInput = drafts[draftKey] ?? '';
  // Voice input (desktop app only): the shell records, the words fill the box as you speak.
  const voiceBridge = (window as Window & { webkit?: { messageHandlers?: { edgedock?: { postMessage: (b: unknown) => void } } } })
    .webkit?.messageHandlers?.edgedock;
  const [voice, setVoice] = useState<{ on: boolean; note: string }>({ on: false, note: '' });
  // `live` turns off once the text has been sent, so late words never refill the box.
  const voiceBase = useRef<{ key: string; text: string; live: boolean }>({ key: '', text: '', live: false });
  useEffect(() => {
    const w = window as Window & { __edgedockVoice?: (e: { state: string; text: string; provider: string; message: string }) => void };
    w.__edgedockVoice = (e) => {
      const cur = voiceBase.current;
      const said = e.text.trim();
      if (cur.live && said && ['text', 'stopping', 'stopped'].includes(e.state)) {
        const base = cur.text;
        setDrafts((prev) => ({ ...prev, [cur.key]: base ? `${base}${/\s$/.test(base) ? '' : ' '}${said}` : said }));
      }
      if (e.state === 'listening') setVoice({ on: true, note: e.message || tr(`正在听 · ${VOICE_NAMES[e.provider] || '本机识别'}`, `Listening · ${VOICE_NAMES[e.provider] || 'On-device dictation'}`) });
      if (e.state === 'stopping') setVoice({ on: false, note: '' });
      if (e.state === 'stopped') {
        cur.live = false;
        setVoice({ on: false, note: '' });
      }
      if (e.state === 'error') {
        cur.live = false;
        setVoice({ on: false, note: e.message });
      }
    };
    return () => { delete w.__edgedockVoice; };
  }, []);
  const toggleVoice = () => {
    if (!voiceBridge) return;
    if (voice.on) {
      setVoice({ on: false, note: '' });
      voiceBridge.postMessage({ voice: 'stop' });
    } else {
      voiceBase.current = { key: draftKey, text: chatInput, live: true };
      // Each master's own dictation service: Claude, Codex or Antigravity.
      voiceBridge.postMessage({ voice: 'start', client: clientOf(master || { name: '', model: '' }).cls });
    }
  };
  // What you would likely say next: the reply on the first button of the session's "next step"
  // box. Shown greyed in the empty chat box; Tab puts it in, ready to edit, and sends nothing.
  const nextStep = master?.nextStep;
  const nextStepKey = nextStep ? nextStep.id || nextStep.recap : '';
  const suggestion =
    nextStep && master?.status !== 'working' && !submitting && !voice.on && !chatInput && !doneSteps.includes(nextStepKey)
      ? nextStep.actions?.find((a) => !a.action && a.label?.trim())?.label?.trim() ?? ''
      : '';
  const chatInputRef = useRef<HTMLInputElement | null>(null);
  const takeSuggestion = () => {
    setDrafts((prev) => ({ ...prev, [draftKey]: suggestion }));
    setSendError(null);
    chatInputRef.current?.focus();
  };

  const handleSendChat = async (e?: React.FormEvent) => {
    e?.preventDefault();
    const text = chatInput.trim();
    if (!text || submitting) return;
    // Whatever the mic still hears after this belongs to nothing: the text is sent.
    voiceBase.current.live = false;
    if (voice.on) {
      setVoice({ on: false, note: '' });
      voiceBridge?.postMessage({ voice: 'stop' });
    }
    setSendError(null);
    setSubmitting(true);
    try {
      await onMasterChat({
        message: text,
        ...(currentPrimaryTrack ? { trackId: currentPrimaryTrack.id } : {}),
      });
      setDrafts((prev) => prev[draftKey] === chatInput ? { ...prev, [draftKey]: '' } : prev);
      if (nextStepKey) setDoneSteps((all) => [...all.filter((k) => k !== nextStepKey).slice(-20), nextStepKey]);
    } catch {
      setSendError(draftKey);
    } finally {
      setSubmitting(false);
    }
  };

  const handleTrackAction = async (
    trackId: string,
    action: 'reply' | 'approve' | 'reject'
  ) => {
    setSubmitting(true);
    try {
      await onRespond(trackId, {
        action,
        selectedOption: selectedOption || undefined,
        message: replyText || undefined,
      });
      setSelectedOption('');
      setReplyText('');
    } finally {
      setSubmitting(false);
    }
  };

  const selectedTrack = targetTrack ?? null;

  const renderTaskLeaf = (rawTask: Task, stepIdx?: number) => {
    const inMember = stepIdx === undefined;
    // The plan says this step is under way, but its session has written nothing lately.
    // A step left "running" inside a task that is already over has stopped as well.
    const trackOver = tracks.find((tr) => tr.id === rawTask.trackId)?.status === 'done';
    const paused = rawTask.status === 'running' && (trackOver || (!inMember && Boolean(selectedMaster?.sessionId) &&
      selectedMaster?.status !== 'working'));
    const task: Task = rawTask;
    const assignee = agentsById.get(task.assignedAgentId);
    const showOwner = !inMember && assignee?.role === 'sub';
    const summary = (task.outputSummary || task.detail || '').trim();
    const showSummary = summary && summary !== task.title && (
      task.status === 'blocked' || task.status === 'running' || Boolean(task.outputSummary)
    );
    const elapsed =
      task.status === 'running'
        ? formatElapsedShort(task.startedAt || task.updatedAt || task.createdAt, nowMs)
        : '';
    const runningPill =
      task.watchState === 'exited'
        ? tr('已结束', 'Ended')
        : task.liveUnits
        ? `${task.liveUnits.done}/${task.liveUnits.total}${
            task.liveEtaSeconds ? tr(` · 余${formatShortSec(task.liveEtaSeconds)}`, ` · ${formatShortSec(task.liveEtaSeconds)} left`) : ''
          }`
        : task.progress > 0
        ? `${task.progress}%${elapsed ? ` · ${elapsed}` : ''}${
            task.liveEtaSeconds ? tr(` · 余${formatShortSec(task.liveEtaSeconds)}`, ` · ${formatShortSec(task.liveEtaSeconds)} left`) : ''
          }`
        : tr('进行中', 'In progress');
    const statusLabel =
      task.status === 'done'
        ? tr('已完成', 'Done')
        : task.status === 'running'
        ? paused ? tr('停在这一步', 'Stopped here') : runningPill
        : task.status === 'blocked'
        ? tr('需拍板', 'Needs your call')
        : tr('待执行', 'To do');

    return (
      <button
        key={task.id}
        className={`dock-task-leaf is-${task.status} ${paused ? 'is-paused' : ''} ${
          task.status === 'running' && !paused ? 'is-working-breathe' : ''
        }`}
        onClick={() => {
          setActiveBookmark({ kind: 'master' });
          setDetailTab('plan');
          onSelectTrack(task.trackId);
          onChangeDockState('expanded');
        }}
        title={`${task.title}${assignee ? ` · ${assignee.name}` : ''} (${task.progress}%)${summary ? ` · ${summary}` : ''}`}
      >
        <span className="dock-task-left">
          <span className={`dock-task-glyph is-${task.status}`}>
            {task.status === 'done' ? <Check size={9} strokeWidth={3} /> : null}
          </span>
          {stepIdx !== undefined && <span className="dock-task-step-num">{stepIdx + 1}.</span>}
          <span className="dock-task-copy">
            <span className="dock-task-title">{task.title}</span>
            {showSummary && <span className="dock-task-summary">{summary}</span>}
          </span>
        </span>
        <span className="dock-task-side">
          <span className={`dock-task-pill is-${task.status}`}>{statusLabel}</span>
          {showOwner && <span className="dock-assignee">{assignee.name}</span>}
        </span>
      </button>
    );
  };

  const compactModelLabel = (m: string) => {
    const lower = m.toLowerCase();
    if (lower.startsWith('gpt-')) {
      return m
        .replace(/^gpt-/i, 'GPT-')
        .replace(/-sol$/i, ' Sol')
        .replace(/-codex$/i, ' Codex');
    }
    if (lower.startsWith('claude-')) {
      const parts = m.replace(/^claude-/i, '').split('-');
      const family = parts[0] ? parts[0][0].toUpperCase() + parts[0].slice(1) : 'Claude';
      const ver = parts.slice(1).join('.');
      return ver ? `${family} ${ver}` : family;
    }
    return m.replace('Claude ', '').replace('Gemini 3 ', 'Gemini ');
  };

  // Filled in while the rail is drawn below; read once it is on screen.
  const soundKinds: Record<string, DockSoundKind> = {};
  useDockSounds(soundKinds, soundOn, sideBridge);

  return (
    <div className={`bookmark-dock-root ${dockSide} ${showPopover ? 'has-popover' : ''} is-${dockTone} ${tucked ? 'is-tucked' : ''}`}>
      {/* State 3: Compact Floating Popover beside the Bookmark Stack */}
      {showPopover && effectiveBookmark?.kind === 'master' && (
        <div className="master-popover-stack" style={fittedPanel.w ? { width: fittedPanel.w } : undefined}>
          {selectedTrack && (
          <section className="bookmark-popover plan-card">
          {/* Popover A2: Selected Track Plan Detail inside Master Atlas */}
          {effectiveBookmark?.kind === 'master' && selectedTrack && (() => {
            const epic = epicsById.get(selectedTrack.epicId);
            const ms = epic ? milestonesById.get(epic.milestoneId) : undefined;
            const trackTasks = tasks
              .filter((t) => t.trackId === selectedTrack.id)
              .sort((a, b) => a.order - b.order);
            const pct = calcTrackProgress(trackTasks);
            const lineageTracks = tracks
              .filter((t) => t.lineageId === selectedTrack.lineageId)
              .sort((a, b) => a.version - b.version);
            const lineageRevisions = revisions.filter((r) =>
              lineageTracks.some((lt) => lt.id === r.newTrackId || lt.id === r.oldTrackId)
            );

            return (
              <>
                <div className="popover-header">
                  <button
                    className="btn btn-ghost"
                    style={{ padding: '3px 6px' }}
                    onClick={() => {
                      onSelectTrack(null);
                      if (!masterChatOpen) onToggleMasterChat();
                    }}
                  >
                    <ArrowLeft size={13} />
                    {tr('返回计划列表', 'Back to plans')}
                  </button>
                  <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                    <button
                      className="btn btn-primary"
                      style={{ padding: '4px 9px', fontSize: 11.5 }}
                      onClick={onToggleMasterChat}
                    >
                      <MessageSquare size={12} />
                      {masterChatOpen ? tr('收纳对话', 'Hide chat') : tr(`与 ${master?.name || 'Atlas'} 对话`, `Chat with ${master?.name || 'Atlas'}`)}
                    </button>
                    <button className="btn btn-ghost" style={{ padding: 4 }} onClick={closePopover} aria-label={tr('关闭', 'Close')}>
                      <X size={14} />
                    </button>
                  </div>
                </div>

                <div className="dock-detail-header">
                  <div className="dock-crumb">
                    {ms ? `${ms.code} ${ms.title}` : ''} / {epic ? `${epic.code} ${epic.title}` : ''}
                  </div>
                  <div className="dock-detail-title-row">
                    <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                      <span className="version-pill">
                        {selectedTrack.code} · v{selectedTrack.version}
                      </span>
                      <span className={`status-pill pill-${selectedTrack.status}`}>
                        {TRACK_STATUS_LABEL[selectedTrack.status]}
                      </span>
                      <strong style={{ fontSize: 13.5 }}>{selectedTrack.title}</strong>
                    </div>
                    <ProgressRing
                      progress={pct}
                      size={20}
                      strokeWidth={2.4}
                      color={ringColor(selectedTrack.status)}
                    />
                  </div>
                </div>

                <div className="tabs">
                  <button
                    className={`tab-btn ${detailTab === 'plan' ? 'active' : ''}`}
                    onClick={() => setDetailTab('plan')}
                  >
                    {tr('具体计划与进度', 'Plan & progress')} ({trackTasks.length})
                  </button>
                  <button
                    className={`tab-btn ${detailTab === 'lineage' ? 'active' : ''}`}
                    onClick={() => setDetailTab('lineage')}
                  >
                    {tr('旧条线历史', 'Earlier versions')} ({lineageTracks.length})
                  </button>
                  <button
                    className={`tab-btn ${detailTab === 'logs' ? 'active' : ''}`}
                    onClick={() => setDetailTab('logs')}
                  >
                    {tr('日志', 'Log')} ({selectedTrack.logs.length})
                  </button>
                </div>

                <div className="popover-body">
                  {detailTab === 'plan' && (
                    <>
                      {selectedTrack.status === 'needs_input' && selectedTrack.pendingPrompt && (
                        <div
                          className="lineage-card"
                          style={{
                            borderColor: 'var(--amber-border)',
                            background: 'var(--amber-soft)',
                            marginBottom: 10,
                          }}
                        >
                          <div style={{ display: 'flex', alignItems: 'center', gap: 6, fontWeight: 600 }}>
                            <AlertTriangle size={14} color="var(--amber)" />
                            {selectedTrack.pendingPrompt.title}
                          </div>
                          <div style={{ fontSize: 12, color: 'var(--text-muted)', margin: '4px 0 8px' }}>
                            {selectedTrack.pendingPrompt.message}
                          </div>
                          {selectedTrack.pendingPrompt.options && (
                            <div style={{ display: 'flex', flexDirection: 'column', gap: 5, marginBottom: 8 }}>
                              {selectedTrack.pendingPrompt.options.map((opt) => (
                                <label
                                  key={opt}
                                  style={{
                                    display: 'flex',
                                    alignItems: 'center',
                                    gap: 7,
                                    padding: '5px 8px',
                                    borderRadius: 6,
                                    background: 'var(--bg-surface)',
                                    border:
                                      selectedOption === opt
                                        ? '1px solid var(--amber-accent)'
                                        : '1px solid var(--border)',
                                    cursor: 'pointer',
                                    fontSize: 11.5,
                                  }}
                                >
                                  <input
                                    type="radio"
                                    name="bmOpt"
                                    checked={selectedOption === opt}
                                    onChange={() => setSelectedOption(opt)}
                                  />
                                  <span>{opt}</span>
                                </label>
                              ))}
                            </div>
                          )}
                          <textarea
                            className="textarea"
                            rows={2}
                            placeholder={tr('给主控 Atlas 的指令...', 'Instructions for Atlas...')}
                            value={replyText}
                            onChange={(e) => setReplyText(e.target.value)}
                          />
                          <div style={{ marginTop: 8, display: 'flex', justifyContent: 'flex-end', gap: 6 }}>
                            <button
                              className="btn btn-amber"
                              disabled={submitting}
                              onClick={() => handleTrackAction(selectedTrack.id, 'reply')}
                            >
                              {tr('回复主控继续', 'Reply and continue')}
                            </button>
                          </div>
                        </div>
                      )}

                      {selectedTrack.status === 'review_ready' && selectedTrack.pendingPrompt && (
                        <div
                          className="lineage-card"
                          style={{
                            borderColor: 'var(--emerald-border)',
                            background: 'var(--emerald-soft)',
                            marginBottom: 10,
                          }}
                        >
                          <div style={{ display: 'flex', alignItems: 'center', gap: 6, fontWeight: 600 }}>
                            <CheckCircle2 size={14} color="var(--emerald)" />
                            {selectedTrack.pendingPrompt.title}
                          </div>
                          <div style={{ marginTop: 8, display: 'flex', justifyContent: 'flex-end', gap: 6 }}>
                            <button
                              className="btn"
                              disabled={submitting}
                              onClick={() => handleTrackAction(selectedTrack.id, 'reject')}
                            >
                              {tr('打回修改', 'Request changes')}
                            </button>
                            <button
                              className="btn btn-emerald"
                              disabled={submitting}
                              onClick={() => handleTrackAction(selectedTrack.id, 'approve')}
                            >
                              {tr('验收通过', 'Approve')}
                            </button>
                          </div>
                        </div>
                      )}

                      <div className="dock-plan-steps">
                        {trackTasks.map((task) => {
                          const assignee = agentsById.get(task.assignedAgentId);
                          return (
                            <div key={task.id} className="dock-step-row">
                              <span className={`task-status-circle st-${task.status}`}>
                                {task.status === 'done' ? (
                                  <Check size={10} />
                                ) : task.status === 'blocked' ? (
                                  '!'
                                ) : (
                                  task.order
                                )}
                              </span>
                              <div className="dock-step-body">
                                <div className="dock-step-top">
                                  <span className="dock-step-title">{task.title}</span>
                                  <span className="task-node-pct">{task.progress}%</span>
                                </div>
                                <div className="dock-step-detail">
                                  {task.outputSummary || task.detail}
                                </div>
                                <div className="dock-step-meta">
                                  <div className="progress-track" style={{ flex: 1, height: 5 }}>
                                    <div
                                      className={`progress-fill ${task.status}`}
                                      style={{ width: `${task.progress}%` }}
                                    />
                                  </div>
                                  {assignee && (
                                    <span className="assignee-chip">
                                      <span
                                        className="dot"
                                        style={{ background: assignee.avatarColor }}
                                      />
                                      {assignee.name} · {assignee.model}
                                    </span>
                                  )}
                                </div>
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    </>
                  )}

                  {detailTab === 'lineage' && (
                    <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                      {lineageTracks.map((lt) => (
                        <div
                          key={lt.id}
                          className={`lineage-card ${lt.status === 'superseded' ? 'superseded' : ''}`}
                          style={
                            lt.id === selectedTrack.id ? { borderColor: 'var(--primary)' } : undefined
                          }
                        >
                          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 6 }}>
                            <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                              <span className="version-pill">v{lt.version}</span>
                              <strong style={{ fontSize: 12 }}>{lt.title}</strong>
                            </div>
                            <div style={{ display: 'flex', gap: 5 }}>
                              {lt.id !== selectedTrack.id && (
                                <button
                                  className="btn"
                                  style={{ padding: '2px 7px', fontSize: 11 }}
                                  onClick={() => onSelectTrack(lt.id)}
                                >
                                  {tr('查看', 'View')}
                                </button>
                              )}
                              {lt.status === 'superseded' && (
                                <button
                                  className="btn btn-amber"
                                  style={{ padding: '2px 7px', fontSize: 11 }}
                                  onClick={() => onRestoreTrack(lt.id)}
                                >
                                  <RotateCcw size={11} /> {tr('恢复', 'Restore')}
                                </button>
                              )}
                            </div>
                          </div>
                          {lt.changeReason && (
                            <div style={{ fontSize: 11.5, color: 'var(--text-muted)', marginTop: 4 }}>
                              {lt.changeReason}
                            </div>
                          )}
                        </div>
                      ))}

                      {lineageRevisions.map((rev) => (
                        <div key={rev.id} className="lineage-card">
                          <div style={{ fontWeight: 600, fontSize: 11.5 }}>
                            v{rev.oldVersion} → v{rev.newVersion}
                          </div>
                          <div className="diff-grid">
                            {rev.addedTasks.map((t) => (
                              <div key={`a-${t}`} className="diff-add">+ {t}</div>
                            ))}
                            {rev.removedTasks.map((t) => (
                              <div key={`r-${t}`} className="diff-del">- {t}</div>
                            ))}
                          </div>
                        </div>
                      ))}
                    </div>
                  )}

                  {detailTab === 'logs' && (
                    <div style={{ display: 'flex', flexDirection: 'column', gap: 7 }}>
                      {selectedTrack.logs
                        .slice()
                        .reverse()
                        .map((log) => {
                          const a = agentsById.get(log.agentId);
                          return (
                            <div key={log.id} className="log-item">
                              <div className="log-meta">
                                <span>{a ? `${a.name} (${a.model})` : tr('系统', 'System')}</span>
                                <span>{new Date(log.timestamp).toLocaleTimeString()}</span>
                              </div>
                              <div>{log.message}</div>
                            </div>
                          );
                        })}
                    </div>
                  )}
                </div>

                <div className="panel-footer">
                  {selectedTrack.status === 'superseded' ? (
                    <button
                      className="btn btn-amber"
                      onClick={() => onRestoreTrack(selectedTrack.id)}
                    >
                      <RotateCcw size={12} />
                      {tr('恢复此旧条线', 'Restore this version')}
                    </button>
                  ) : (
                    <button
                      className="btn btn-primary"
                      onClick={() => onOpenFork(selectedTrack.id)}
                    >
                      <GitBranch size={12} />
                      {tr('修改计划 / 分叉新条线', 'Edit plan / fork a new version')}
                    </button>
                  )}
                </div>
              </>
            );
          })()}
          </section>
          )}

          {/* Chat with the opened task's master */}
          {masterChatOpen && (() => {
            const chatClient = clientOf(master || { name: '', model: '' });
            const headTone =
              master?.pendingQuestion || master?.pendingApproval
                ? 'alert'
                : master?.status === 'working' || activeThreadSession?.status === 'busy'
                ? 'running'
                : 'done';
            return (
            <section
              className={`bookmark-popover master-chat-subcard ${openCrew ? 'has-crew' : ''}`}
              style={fittedPanel.h ? { height: fittedPanel.h, maxHeight: 'none' } : undefined}
            >
              {/* Drag the far side, the top or the bottom (or a far corner) to resize; double-click resets. */}
              <div className="panel-resize is-x" onPointerDown={startPanelResize({ x: true })} onDoubleClick={resetPanelSize} aria-hidden="true" />
              <div className="panel-resize is-top" onPointerDown={startPanelResize({ top: true })} onDoubleClick={resetPanelSize} aria-hidden="true" />
              <div className="panel-resize is-bottom" onPointerDown={startPanelResize({ bottom: true })} onDoubleClick={resetPanelSize} aria-hidden="true" />
              <div className="panel-resize is-corner is-c-top" onPointerDown={startPanelResize({ x: true, top: true })} onDoubleClick={resetPanelSize} aria-hidden="true" />
              <div className="panel-resize is-corner is-c-bottom" onPointerDown={startPanelResize({ x: true, bottom: true })} onDoubleClick={resetPanelSize} aria-hidden="true" />
              <div className="chat-head">
                {/* The same icon and ring as this session's bookmark, so the two read as one. */}
                <span
                  className={`dock-tab-ring chat-head-ring is-${headTone}`}
                  aria-hidden="true"
                  style={{ '--p': overallProgress } as CSSProperties}
                >
                  <img src={`/app-icons/${chatClient.cls}.png`} alt="" draggable={false} />
                </span>
                <div className="chat-head-main">
                  <strong className="chat-head-title" title={currentPrimaryTrack?.title || master?.name}>
                    {currentPrimaryTrack?.title || master?.name || tr('主控', 'Main agent')}
                  </strong>
                  <span
                    className="chat-head-meta"
                    title={
                      activeThreadSession
                        ? tr(`已绑定会话 ${activeThreadSession.sessionId}`, `Linked session ${activeThreadSession.sessionId}`) +
                          (activeThreadSession.cwd ? ` (${activeThreadSession.cwd})` : '')
                        : undefined
                    }
                  >
                    {(master?.name || tr('主控', 'Main agent')).split(' · ')[0]}
                    {master?.model ? ` · ${compactModelLabel(master.model)}` : ''}
                    {activeThreadSession ? ` · ${activeThreadSession.sessionId.replace(/^(codex|agy)-/, '').slice(0, 6)}` : ''}
                  </span>
                </div>
                {master && nativeOpener(master) && (() => {
                  const opener = nativeOpener(master)!;
                  return (
                    <button className="chat-head-btn" title={tr('切到这个会话原来的窗口', 'Switch to this session’s own window')} onClick={opener.run}>
                      <ExternalLink size={11} /> {opener.label}
                    </button>
                  );
                })()}
                {master?.sessionId && !teamOf(master.sessionId) && (
                  <button
                    className={`chat-head-btn ${teamFormOpen ? 'is-on' : ''}`}
                    title={tr('把 Codex / Claude / Antigravity 拉进来一起做这个任务', 'Bring Codex / Claude / Antigravity in on this task')}
                    onClick={() => {
                      setTeamPick(teamCandidates(master.sessionId));
                      setTeamNotice(null);
                      setTeamFormOpen((v) => !v);
                    }}
                  >
                    <Users size={11} /> {tr('拉人协作', 'Team up')}
                  </button>
                )}
                <button
                  className="chat-head-btn"
                  disabled={submitting}
                  onClick={() =>
                    onMasterChat({
                      message: tr('汇报一下当前进度', 'Give me a quick progress update'),
                      ...(currentPrimaryTrack ? { trackId: currentPrimaryTrack.id } : {}),
                    })
                  }
                >
                  {tr('汇报进度', 'Status update')}
                </button>
                <button className="chat-head-close" onClick={closePopover} title={tr('关闭', 'Close')} aria-label={tr('关闭', 'Close')}>
                  <X size={14} />
                </button>
              </div>

              {openCrew && (
                <CrewStrip
                  seats={crewSeats}
                  selectedId={master?.id || null}
                  events={crewEvents}
                  onSelect={(id) => {
                    if (id === master?.id) return;
                    setSelectedMasterId(id);
                    setShowHistoryStages(false);
                    onSelectTrack(null);
                  }}
                  onSetRole={(sid, role) => void api.setCrewRole(sid, role || '', role === null).catch(() => undefined)}
                  onReorder={(sids) => saveCrewOrder(crewKeyOfMember.get(openCrew[0].id) || '', sids)}
                />
              )}
              {teamFormOpen && master?.sessionId && !teamOf(master.sessionId) && (
                <div className="team-form">
                  <div className="team-form-label">{tr('拉谁进来', 'Who joins')}</div>
                  <div className="team-form-row">
                    {teamCandidates(master.sessionId).map((p) => (
                      <label key={p} className={`team-chip ${teamPick.includes(p) ? 'is-on' : ''}`}>
                        <input
                          type="checkbox"
                          checked={teamPick.includes(p)}
                          onChange={() => setTeamPick((cur) => (cur.includes(p) ? cur.filter((x) => x !== p) : [...cur, p]))}
                        />
                        <img src={`/app-icons/${p === 'antigravity' ? 'agy' : p}.png`} alt="" draggable={false} />
                        {p === 'codex' ? 'Codex' : p === 'claude' ? 'Claude' : 'Antigravity'}
                      </label>
                    ))}
                  </div>
                  <div className="team-form-label">{tr('怎么合作', 'How')}</div>
                  <div className="team-form-row">
                    {(
                      [
                        ['split', tr('分工合作', 'Split the work')],
                        ['solo', tr('各干各的', 'Each on their own')],
                        ['race', tr('都做一遍再讨论', 'All do it, then agree')],
                      ] as const
                    ).map(([mode, text]) => (
                      <label key={mode} className={`team-chip ${teamMode === mode ? 'is-on' : ''}`}>
                        <input type="radio" name="team-mode" checked={teamMode === mode} onChange={() => setTeamMode(mode)} />
                        {text}
                      </label>
                    ))}
                  </div>
                  <textarea
                    className="team-form-note-input"
                    rows={2}
                    value={teamNote}
                    placeholder={tr('补充说明（可不填），比如谁重点做什么', 'Anything to add (optional), e.g. who focuses on what')}
                    onChange={(e) => setTeamNote(e.target.value)}
                  />
                  <div className="team-form-actions">
                    <span className="team-form-hint">
                      {tr('这个会话当组长：它写好分工后，组员会在各自的 App 里开出新会话。', 'This session leads: once it writes the briefs, each member opens a new session in its own app.')}
                    </span>
                    <button className="chat-head-btn" onClick={() => setTeamFormOpen(false)}>
                      {tr('取消', 'Cancel')}
                    </button>
                    <button
                      className="chat-head-btn is-primary"
                      disabled={teamSending || teamPick.length === 0}
                      onClick={async () => {
                        setTeamSending(true);
                        setTeamNotice(null);
                        try {
                          await api.inviteTeam(master.sessionId!, teamPick, teamMode, teamNote);
                          setTeamNote('');
                          setTeamFormOpen(false);
                        } catch (err) {
                          setTeamNotice(err instanceof Error ? err.message : String(err));
                        } finally {
                          setTeamSending(false);
                        }
                      }}
                    >
                      {teamSending ? tr('正在开组…', 'Starting the team…') : tr('发起', 'Start')}
                    </button>
                  </div>
                  {teamNotice && <div className="team-form-error">{teamNotice}</div>}
                </div>
              )}
              {master?.sessionId && teamOf(master.sessionId) && (() => {
                const team = teamOf(master.sessionId)!;
                const people = [
                  { key: 'lead', name: tr('组长', 'Lead'), provider: team.lead.provider, sessionId: team.lead.sessionId, status: 'lead', branch: '', error: '' },
                  ...team.members.map((mem) => ({
                    key: mem.id,
                    name: mem.id,
                    provider: mem.provider,
                    sessionId: mem.sessionId || '',
                    status: mem.status,
                    branch: mem.branch || '',
                    error: mem.error || '',
                  })),
                ];
                const statusText: Record<string, string> = {
                  starting: tr('启动中', 'Starting'),
                  working: tr('工作中', 'Working'),
                  idle: tr('本轮完成', 'Turn done'),
                  failed: tr('没启动成功', 'Failed'),
                };
                const modeText = team.mode === 'race' ? tr('都做一遍再讨论', 'All do it, then agree') : team.mode === 'solo' ? tr('各干各的', 'Each on their own') : tr('分工合作', 'Split the work');
                return (
                  <div className="team-strip">
                    <div className="team-strip-head">
                      <Users size={12} />
                      <span className="team-strip-title" title={team.sharedDir}>
                        {tr('协作组', 'Team')} · {team.title} · {modeText}
                      </span>
                      {team.lead.sessionId === master.sessionId && (
                        <button className="team-strip-end" onClick={() => void api.finishTeam(team.id).catch(() => undefined)}>
                          {tr('结束协作', 'End team')}
                        </button>
                      )}
                    </div>
                    {!openCrew && <div className="team-strip-people">
                      {people.map((pp) => {
                        const target = masterOfSession(pp.sessionId);
                        const isMe = pp.sessionId === master.sessionId;
                        return (
                          <button
                            key={pp.key}
                            className={`team-person is-${pp.status} ${isMe ? 'is-me' : ''}`}
                            disabled={!target || isMe}
                            title={[pp.branch && tr(`分支 ${pp.branch}`, `Branch ${pp.branch}`), pp.error].filter(Boolean).join('\n') || undefined}
                            onClick={() => target && toggleBookmark(target.id)}
                          >
                            <img src={`/app-icons/${pp.provider === 'antigravity' ? 'agy' : pp.provider}.png`} alt="" draggable={false} />
                            <span>{pp.name}</span>
                            {pp.status !== 'lead' && <em>{statusText[pp.status] || pp.status}</em>}
                          </button>
                        );
                      })}
                    </div>}
                  </div>
                );
              })()}
              <div className="chat-fold-area">
            <button type="button" className="dock-fold-line" aria-expanded={showSteps} onClick={() => setShowSteps((v) => !v)}>
              <span className="dock-section-title">{tr('当前进度', 'Progress')}</span>
              {currentTasks.length > 0 && (
                <>
                  <span className="dock-step-count">
                    {tr(
                      `${currentTasks.filter((t) => t.status === 'done').length}/${currentTasks.length} 步`,
                      `${currentTasks.filter((t) => t.status === 'done').length}/${currentTasks.length} steps`
                    )}
                  </span>
                  <span className={`dock-current-meter tone-${headTone}`} aria-hidden="true">
                    <span style={{ width: `${overallProgress}%` }} />
                  </span>
                  <strong className="dock-current-pct">{overallProgress}%</strong>
                </>
              )}
              <ChevronRight size={12} className={`dock-quota-chevron ${showSteps ? 'is-open' : ''}`} />
            </button>
            {showSteps && (selectedScope.mActiveTracks.length === 0 ? (
              <div className="dock-empty-plan">
                {tr('这个会话没有列计划。', 'This session has no plan.')}
              </div>
            ) : (() => {
              const unfinished = selectedScope.mActiveTracks.filter((tr) => tr.status !== 'done');
              const primaryStages = unfinished.length ? unfinished : selectedScope.mActiveTracks.slice(0, 1);
              const primaryIds = new Set(primaryStages.map((tr) => tr.id));
              const historyStages = selectedScope.mActiveTracks.filter((tr) => !primaryIds.has(tr.id));

              const renderStageCard = (stage: Track, isHistory: boolean) => {
                const stageTasks = tasks
                  .filter((t) => t.trackId === stage.id && t.status !== 'cancelled')
                  .sort((a, b) => (a.order || 0) - (b.order || 0));
                const stageDone = stageTasks.filter((t) => t.status === 'done').length;
                const isRework = Boolean(stage.supersedesTrackId) && stage.status === 'running';
                // A stage marked done with steps still open is not done: say what is happening.
                const stageStopped = Boolean(selectedMaster?.sessionId) && selectedMaster?.status !== 'working';
                // Nor is one marked running while its session sits idle.
                const openDone =
                  (stage.status === 'done' && stageDone < stageTasks.length) ||
                  (stage.status === 'running' && stageStopped);
                const badgeKind = isRework ? 'rework' : openDone ? (stageStopped ? 'paused' : 'running') : stage.status;
                const badgeLabel = isRework
                  ? tr('修订中', 'Revising')
                  : openDone
                  ? stageStopped ? tr('空闲', 'Idle') : tr('进行中', 'In progress')
                  : TRACK_STATUS_LABEL[stage.status];
                const isOpen = expandedTracks[stage.id] ?? !isHistory;

                return (
                  <div
                    key={stage.id}
                    className={`dock-stage-card ${isRework ? 'is-rework' : ''} ${
                      isHistory ? 'is-history' : ''
                    }`}
                  >
                    <button
                      className="dock-plan-drop-head"
                      aria-expanded={isOpen}
                      onClick={() =>
                        setExpandedTracks((prev) => ({ ...prev, [stage.id]: !isOpen }))
                      }
                      title={`${stage.code} · ${stage.title}`}
                    >
                      <div className="dock-plan-drop-left">
                        {isOpen ? (
                          <ChevronDown size={13} className="dock-chevron-muted" />
                        ) : (
                          <ChevronRight size={13} className="dock-chevron-muted" />
                        )}
                        <span className={`dock-stage-badge is-${badgeKind}`}>{badgeLabel}</span>
                        <span className="dock-plan-drop-title">
                          {stage.code} · {stage.title}
                        </span>
                      </div>
                      <span className="dock-plan-drop-meta">
                        {stageDone}/{stageTasks.length}
                      </span>
                    </button>

                    {isOpen && (
                      <div className="dock-task-subtree">
                        {stageTasks.map((task, idx) => renderTaskLeaf(task, idx))}
                        {stageTasks.length === 0 && (
                          <div className="dock-task-empty">{tr('这个会话没有列计划。', 'This session has no plan.')}</div>
                        )}
                        {(stage.status === 'review_ready' || stage.status === 'needs_input') && (
                          <button type="button" className="dock-stage-action" onClick={() => {
                            setDetailTab('plan');
                            onSelectTrack(stage.id);
                          }}>
                            {stage.status === 'review_ready' ? tr('查看验收内容', 'Review the result') : tr('查看待回复问题', 'See the open question')}
                            <ChevronRight size={13} />
                          </button>
                        )}
                      </div>
                    )}
                  </div>
                );
              };

              return (
                <div className="dock-master-plan-dropdown">
                  {primaryStages.map((tr) => renderStageCard(tr, false))}

                  {historyStages.length > 0 && (
                    <div className="dock-history-stages-wrap">
                      <button
                        className="dock-history-stages-toggle"
                        onClick={() => setShowHistoryStages((v) => !v)}
                      >
                        <span>{tr(`已完成前置阶段（${historyStages.length}）`, `Earlier stages (${historyStages.length})`)}</span>
                        {showHistoryStages ? (
                          <ChevronUp size={12} />
                        ) : (
                          <ChevronDown size={12} />
                        )}
                      </button>
                      {showHistoryStages && (
                        <div className="dock-history-stages-list">
                          {historyStages.map((tr) => renderStageCard(tr, true))}
                        </div>
                      )}
                    </div>
                  )}
                </div>
              );
            })())}

            <button type="button" className="dock-fold-line" aria-expanded={showSubs} onClick={() => setShowSubs((v) => !v)}>
              <span className="dock-section-title">{tr('子 Agent', 'Subagents')}</span>
              <span className="dock-step-count">{runningSubsCount ? tr(`${runningSubsCount} 个运行中`, `${runningSubsCount} running`) : tr('暂无运行中任务', 'None running')}</span>
              <ChevronRight size={12} className={`dock-quota-chevron ${showSubs ? 'is-open' : ''}`} />
            </button>
            {/* Dynamic Sub-Agents: ONLY show active/invoked/re-opened sub-agents for this Master/task */}
            {showSubs && (() => {
              const activeDynamicSubs = selectedScope.mSubs.filter((sub) => {
                if (sub.lifecycle === 'closed') return false;
                if (
                  sub.status === 'working' ||
                  sub.status === 'waiting_human' ||
                  sub.status === 'reviewing'
                ) {
                  return true;
                }
                if (selectedScope.mTasks.some((t) => t.assignedAgentId === sub.id)) {
                  return true;
                }
                if (sub.lastActiveTrackId && selectedScope.mTrackIds.has(sub.lastActiveTrackId)) {
                  return true;
                }
                return false;
              });

              const activeSubIds = new Set(activeDynamicSubs.map((s) => s.id));
              const closedSubs = selectedScope.mSubs.filter(
                (sub) => sub.lifecycle === 'closed' && !activeSubIds.has(sub.id)
              );

              return (
                <>
                  {!activeDynamicSubs.length && !closedSubs.length && (
                    <div className="dock-task-empty">{tr('当前主线还没有子 Agent。', 'No subagents in this session yet.')}</div>
                  )}
                  {activeDynamicSubs.length > 0 && (
                    <div className="dock-subagents-section">
                      <div className="dock-subagents-head">
                        <span>{tr('动态 Sub-Agent', 'Subagents')} · {activeDynamicSubs.length}</span>
                      </div>

                      <div className="dock-dept-branch">
                        {activeDynamicSubs.map((member) => {
                          const dept = member.departmentId
                            ? deptsById.get(member.departmentId)
                            : undefined;
                          const accent = dept?.color || member.avatarColor || '#10b981';
                          const isReview = dept?.kind === 'review';
                          const memberTasks = selectedScope.mTasks.filter(
                            (t) => t.assignedAgentId === member.id
                          );
                          const hasRunningTask = memberTasks.some((t) => t.status === 'running');
                          const isWorking = member.status === 'working' || hasRunningTask;
                          const info = getAgentLiveSummary(member);
                          const isExpanded = expandedAgents[member.id] ?? isWorking;

                          return (
                            <div key={member.id} className="dock-member-branch">
                              <div
                                className={`dock-subagent-card ${
                                  isWorking ? 'is-working-breathe' : ''
                                }`}
                              >
                                <button
                                  className="dock-member-row"
                                  aria-expanded={isExpanded}
                                  onClick={() =>
                                    setExpandedAgents((prev) => ({
                                      ...prev,
                                      [member.id]: !isExpanded,
                                    }))
                                  }
                                  title={`${member.name} · ${member.title} · ${member.model}`}
                                >
                                  <div className="dock-member-left">
                                    <span
                                      className="dock-member-icon"
                                      style={{ background: `${accent}22`, color: accent }}
                                    >
                                      {isReview ? <Shield size={11} /> : <User size={11} />}
                                    </span>
                                    <span className="dock-member-name">{member.name}</span>
                                    {isWorking && <span className="dock-live-pulse-dot emerald" />}
                                    <span className="dock-member-role">
                                      {compactModelLabel(member.model)}
                                    </span>
                                  </div>
                                  <div className="dock-member-right">
                                    <span className="dock-member-pct">{info.pct}%</span>
                                    {isExpanded ? (
                                      <ChevronUp size={13} className="dock-chevron-muted" />
                                    ) : (
                                      <ChevronRight size={13} className="dock-chevron-muted" />
                                    )}
                                  </div>
                                </button>

                                {!isExpanded ? (
                                  <div className="dock-member-bar-wrap">
                                    <div className="dock-member-bar-track">
                                      <div
                                        className={`dock-member-bar-fill ${
                                          isReview ? 'amber' : 'emerald'
                                        } ${isWorking ? 'is-working-breathe' : ''}`}
                                        style={{ width: `${info.pct}%` }}
                                      />
                                    </div>
                                  </div>
                                ) : (
                                  <div className="dock-task-subtree">
                                    {memberTasks.length === 0 ? (
                                      <div className="dock-task-empty">{tr('待命中', 'Standing by')}</div>
                                    ) : (
                                      memberTasks.map((task) => renderTaskLeaf(task))
                                    )}
                                  </div>
                                )}
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    </div>
                  )}

                  {closedSubs.length > 0 && (
                    <div className="dock-closed-subs-wrap">
                      <button
                        className="dock-closed-subs-toggle"
                        onClick={() => setShowClosedSubs((v) => !v)}
                      >
                        <span>{tr(`已关闭的 Sub-Agent（${closedSubs.length}）`, `Closed subagents (${closedSubs.length})`)}</span>
                        {showClosedSubs ? <ChevronUp size={12} /> : <ChevronDown size={12} />}
                      </button>
                      {showClosedSubs && (
                        <div className="dock-closed-subs-list">
                          {closedSubs.map((sub) => (
                            <div key={sub.id} className="dock-closed-sub-row">
                              <span>{sub.name}</span>
                              <span style={{ color: 'var(--text-dim)', fontSize: 10 }}>
                                {tr('已关闭 · 新任务调用后重现', 'Closed · returns when called again')}
                              </span>
                            </div>
                          ))}
                        </div>
                      )}
                    </div>
                  )}
                </>
              );
            })()}
              </div>

              <div
                className="popover-chat-list"
                onScroll={(e) => {
                  const el = e.currentTarget;
                  chatAtBottom.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
                }}
              >
                {scopedMasterMessages.length === 0 ? (
                  <div style={{ fontSize: 11.5, color: 'var(--text-muted)', padding: '12px 4px', textAlign: 'center' }}>
                    {tr(
                      `此主线暂无对话记录，直接输入即可精准发送给 ${master?.name || '当前主控'}。`,
                      `No messages yet. Type below to message ${master?.name || 'the main agent'}.`
                    )}
                  </div>
                ) : (<>
                {olderRounds > 0 && (
                  <button
                    type="button"
                    className="chat-older-rounds"
                    onClick={() => setShowOlderRounds((v) => !v)}
                  >
                    {showOlderRounds ? tr('收起更早的对话', 'Hide earlier messages') : tr(`更早的 ${olderRounds} 轮对话`, `${olderRounds} earlier ${olderRounds === 1 ? 'round' : 'rounds'}`)}
                  </button>
                )}
                {visibleMessages.map((msg) => (
                  <div key={msg.id} className={`chat-bubble ${msg.role}`}>
                    {msg.role === 'master' && (
                      <span className={`chat-avatar is-${chatClient.cls} has-icon`} aria-hidden="true">
                        <img src={`/app-icons/${chatClient.cls}.png`} alt="" draggable={false} />
                      </span>
                    )}
                    <div className="chat-meta">
                      {msg.role === 'master' ? (
                        <>
                          <span className="chat-name">{chatClient.name}</span>
                          {master?.model && <span className="chat-model">{compactModelLabel(master.model)}</span>}
                        </>
                      ) : (
                        <span className="chat-name">{tr('你', 'You')}</span>
                      )}
                      <span className="chat-time">
                        {new Date(msg.timestamp).toLocaleTimeString([], {
                          hour: '2-digit',
                          minute: '2-digit',
                        })}
                      </span>
                    </div>
                    <MessageText id={msg.id} text={msg.content} markdown={msg.role === 'master'} />

                    {msg.role === 'master' &&
                      msg.kind === 'decision' &&
                      msg.resolved === false &&
                      msg.options && (
                        <div className="chat-quick-actions">
                          {msg.options.map((opt) => (
                            <button
                              key={opt}
                              className="chat-option-btn"
                              disabled={submitting}
                              onClick={() =>
                                msg.relatedTrackId
                                  ? onMasterChat({
                                      message: '',
                                      trackId: msg.relatedTrackId,
                                      selectedOption: opt,
                                      action: 'reply',
                                    })
                                  : onMasterChat({
                                      message: opt,
                                    })
                              }
                            >
                              {opt}
                            </button>
                          ))}
                        </div>
                      )}

                    {msg.role === 'master' &&
                      msg.kind === 'review' &&
                      msg.resolved === false &&
                      msg.relatedTrackId && (
                        <div className="chat-quick-actions row">
                          <button
                            className="btn btn-emerald"
                            style={{ padding: '3px 9px', fontSize: 11 }}
                            disabled={submitting}
                            onClick={() =>
                              onMasterChat({
                                message: tr('验收通过', 'Approved'),
                                trackId: msg.relatedTrackId,
                                action: 'approve',
                              })
                            }
                          >
                            {tr('验收通过', 'Approve')}
                          </button>
                          <button
                            className="btn btn-blue"
                            style={{ padding: '3px 9px', fontSize: 11 }}
                            onClick={() => {
                              setDetailTab('plan');
                              onSelectTrack(msg.relatedTrackId!);
                            }}
                          >
                            {tr('查看计划', 'View plan')}
                          </button>
                        </div>
                      )}
                  </div>
                ))}
                </>)}
                {master?.status === 'working' && master.activity?.text && !master.pendingQuestion && (
                  <div className="chat-activity" role="status" aria-live="polite">
                    <span className="chat-activity-dot" aria-hidden="true" />
                    <span className="chat-activity-text">{tr(`正在${master.activity.text}`, master.activity.text)}</span>
                  </div>
                )}
                <div ref={chatEndRef} />
              </div>

              {(master?.sessionFiles?.length ?? 0) > 0 && (
                <div className="dock-files" aria-label={tr('对话里的文件和图片', 'Files and images in this chat')}>
                  {master!.sessionFiles!.map((f) => (
                    <button
                      key={f.path}
                      type="button"
                      className={`dock-file ${f.image ? 'is-image' : ''}`}
                      title={tr(
                        `${f.from === 'user' ? '你发的' : '它发的'}：${f.caption || f.name}\n点一下打开，右键可复制路径`,
                        `${f.from === 'user' ? 'From you' : 'From the agent'}: ${f.caption || f.name}\nClick to open, right-click to copy its path`
                      )}
                      onClick={(e) => void api.openSessionFile(f.path, e.altKey).catch(() => undefined)}
                      onContextMenu={(e) => {
                        e.preventDefault();
                        const row = e.currentTarget.parentElement!;
                        const chat = row.parentElement!.getBoundingClientRect();
                        setFileMenu({ path: f.path, at: { x: e.clientX, y: e.clientY }, within: chat });
                      }}
                    >
                      {f.image ? (
                        <img src={api.sessionFileUrl(f.path)} alt={f.name} loading="lazy" />
                      ) : (
                        <span className="dock-file-icon">{(f.name.split('.').pop() || tr('文件', 'File')).slice(0, 4).toUpperCase()}</span>
                      )}
                      <span className="dock-file-name">{copiedFile === f.path ? tr('已复制路径', 'Path copied') : f.caption || f.name}</span>
                    </button>
                  ))}
                  {fileMenu && <LinkMenu link={fileMenu.path} at={fileMenu.at} within={fileMenu.within} onPick={onFileMenu} onClose={() => setFileMenu(null)} />}
                </div>
              )}
              {master?.nextStep && !master.pendingQuestion && !doneSteps.includes(master.nextStep.id || master.nextStep.recap) && (() => {
                const step = master.nextStep;
                const stepKey = step.id || step.recap;
                const close = () => setDoneSteps((all) => [...all.slice(-20), stepKey]);
                const opener = nativeOpener(master);
                const appName = clientOf(master).name;
                return (
                  <div className="dock-next-step" role="status" aria-label={tr('下一步', 'Next step')}>
                    <button type="button" className="dock-next-close" aria-label={tr('关闭下一步建议', 'Dismiss next step')} title={tr('关闭', 'Close')} onClick={close}>×</button>
                    <p className="dock-next-recap">{step.recap}</p>
                    {step.ask && <p className="dock-next-ask">{step.ask}</p>}
                    {(step.actions?.length ?? 0) > 0 && (
                      <div className="dock-next-actions">
                        {step.actions!.map((a, i) =>
                          a.action ? (
                            // The app's own actions (commit, PR…) only run inside that app.
                            <button
                              key={i}
                              type="button"
                              className="ask-btn"
                              title={tr(`这个按钮要在 ${appName} 里点`, `Opens ${appName} to do this`)}
                              disabled={!opener}
                              onClick={() => {
                                opener?.run();
                                close();
                              }}
                            >
                              {APP_ACTION_LABELS[a.action] || a.action} · {tr(`去 ${appName}`, `in ${appName}`)}
                            </button>
                          ) : (
                            <button
                              key={i}
                              type="button"
                              className={`ask-btn ${i === 0 ? 'is-primary' : ''}`}
                              disabled={submitting}
                              onClick={() => {
                                close();
                                setSubmitting(true);
                                onMasterChat({
                                  message: a.label || '',
                                  ...(currentPrimaryTrack ? { trackId: currentPrimaryTrack.id } : {}),
                                })
                                  .catch(() => setSendError(draftKey))
                                  .finally(() => setSubmitting(false));
                              }}
                            >
                              {a.label}
                            </button>
                          )
                        )}
                      </div>
                    )}
                  </div>
                );
              })()}
              {master?.openNotice && (
                <div className="dock-approval" role="status">
                  <span className="dock-approval-text">{master.openNotice.text}</span>
                </div>
              )}
              {master?.status === 'working' && master.activity?.confirmInApp && !master.pendingApproval && (() => {
                const opener = nativeOpener(master);
                return (
                  <div className="dock-approval" role="status">
                    <span className="dock-approval-text">
                      <strong>{tr('Claude 想控制电脑上的 App，要你在 Claude 里确认', 'Claude wants to control apps on this Mac. Confirm it in Claude')}</strong>
                      <span className="dock-approval-note">{tr('这是 Claude 自己的安全确认，只能在 Claude 里点', 'This is Claude’s own safety check; it can only be answered in Claude')}</span>
                    </span>
                    {opener && (
                      <button type="button" className="ask-btn is-primary" onClick={opener.run}>
                        {tr('去 Claude 确认', 'Confirm in Claude')}
                      </button>
                    )}
                  </div>
                );
              })()}
              {master?.pendingApproval && (() => {
                const ask = master.pendingApproval;
                const opener = nativeOpener(master);
                const appName = ask.provider === 'antigravity' ? 'Antigravity' : clientOf(master).name;
                const toolLabel = TOOL_ACTION[ask.tool || ''] || (ask.tool?.startsWith('mcp__') ? tr('调用工具', 'use a tool') : ask.tool ? tr(`使用 ${ask.tool}`, `use ${ask.tool}`) : '');
                const answer = (behavior: 'allow' | 'deny', always = false) => {
                  if (!ask.id) return;
                  setSubmitting(true);
                  setSendError(null);
                  api
                    .decidePermission(ask.id, behavior, always)
                    .catch(() => setSendError(`perm:${ask.id}`))
                    .finally(() => setSubmitting(false));
                };
                return (
                  <div className={`dock-approval ${ask.id ? 'is-actionable' : ''}`} role="status">
                    <span className="dock-approval-text">
                      <strong>
                        {tr(
                          `${appName} 想要${toolLabel || '执行一个操作'}，等你批准`,
                          `${appName} wants to ${toolLabel || 'take an action'}. Waiting for your approval`
                        )}
                      </strong>
                      {ask.detail && <code title={ask.detail}>{ask.detail}</code>}
                      {sendError === `perm:${ask.id}` && <span role="alert" className="dock-send-error">{tr(`没送到，可能已在 ${appName} 里回答过了。`, `Didn’t go through. It may already be answered in ${appName}.`)}</span>}
                    </span>
                    {ask.id ? (
                      <span className="dock-approval-actions">
                        <button type="button" className="ask-btn" disabled={submitting} onClick={() => answer('deny')}>{tr('拒绝', 'Deny')}</button>
                        {ask.canAlways && (
                          <button type="button" className="ask-btn" disabled={submitting} onClick={() => answer('allow', true)} title={tr('和 Claude 自己的「不再询问」选项一样', 'Same as Claude’s own “Don’t ask again”')}>
                            {ask.alwaysLabel || tr('以后都允许', 'Always allow')}
                          </button>
                        )}
                        <button type="button" className="ask-btn is-primary" disabled={submitting} onClick={() => answer('allow')}>{tr('允许', 'Allow')}</button>
                      </span>
                    ) : (
                      opener && (
                        <button type="button" className="ask-btn is-primary" onClick={opener.run}>
                          {tr(`去 ${appName} 批准`, `Approve in ${appName}`)}
                        </button>
                      )
                    )}
                  </div>
                );
              })()}
              {master?.pendingQuestion ? (<div className="dock-ask-slot">
                  <QuestionCard
                    key={master.pendingQuestion.toolUseId}
                    pending={master.pendingQuestion}
                    disabled={submitting}
                    answerIn={(() => {
                      // A Claude question answers from here only while it also waits on the
                      // board (EdgeDock's approval hook); otherwise send the user to Claude.
                      if (master.pendingQuestion.provider || master.questionRequestId) return undefined;
                      const opener = nativeOpener(master);
                      return opener ? { app: 'Claude', open: opener.run } : undefined;
                    })()}
                    onSubmit={(text, answers) => {
                      setSubmitting(true);
                      setSendError(null);
                      const requestId = master.questionRequestId;
                      if (requestId && master.pendingQuestion) {
                        const byQuestion: Record<string, string> = {};
                        master.pendingQuestion.questions.forEach((q, i) => {
                          const a = answers[i];
                          byQuestion[q.question] = [...(a?.selected ?? []), ...(a?.other ? [a.other] : [])].join(', ');
                        });
                        api
                          .decidePermission(requestId, 'allow', false, byQuestion)
                          .catch(() => setSendError(draftKey))
                          .finally(() => setSubmitting(false));
                        return;
                      }
                      api
                        .answerQuestion({
                          agentId: master.id,
                          message: text,
                          answers,
                          ...(currentPrimaryTrack ? { trackId: currentPrimaryTrack.id } : {}),
                        })
                        .catch(() => setSendError(draftKey))
                        .finally(() => setSubmitting(false));
                    }}
                  />
                  {sendError === draftKey && <span role="alert" className="dock-send-error">{tr('回答没送出去，请重试，或到原 app 里回答。', 'Your answer didn’t go through. Try again, or answer in the app.')}</span>}
              </div>) : (
              <form className="dock-chat-composer" onSubmit={handleSendChat}>
                {sendError === draftKey && <span role="alert" className="dock-send-error">{tr('发送失败，草稿已保留。请重试。', 'Couldn’t send. Your draft is kept. Try again.')}</span>}
                {voice.note && <span className={`dock-voice-note ${voice.on ? 'is-on' : ''}`} role="status">{voice.note}</span>}
                <div className="composer-input-row">
                  <input
                    ref={chatInputRef}
                    className="input"
                    aria-label={tr('给主控发消息', 'Message the agent')}
                    placeholder={suggestion || tr('给主控发消息…', 'Message the agent…')}
                    value={chatInput}
                    onKeyDown={(e) => {
                      if (e.key !== 'Tab' || e.shiftKey || e.nativeEvent.isComposing || !suggestion) return;
                      e.preventDefault();
                      takeSuggestion();
                    }}
                    onChange={(e) => {
                      const value = e.target.value;
                      setDrafts((prev) => ({ ...prev, [draftKey]: value }));
                      setSendError(null);
                    }}
                  />
                  {suggestion && (
                    <button
                      type="button"
                      className="dock-suggest-tab"
                      tabIndex={-1}
                      aria-label={tr(`填入建议：${suggestion}`, `Use suggestion: ${suggestion}`)}
                      title={tr('按 Tab 填入，不会直接发送', 'Press Tab to fill it in; nothing is sent')}
                      onClick={takeSuggestion}
                    >
                      Tab
                    </button>
                  )}
                  {voiceBridge && (
                    <button
                      type="button"
                      className={`dock-voice-btn ${voice.on ? 'is-on' : ''}`}
                      aria-label={voice.on ? tr('停止语音输入', 'Stop dictation') : tr('语音输入', 'Dictate')}
                      aria-pressed={voice.on}
                      title={voice.on ? tr('点一下结束', 'Click to stop') : tr('语音输入', 'Dictate')}
                      onClick={toggleVoice}
                    >
                      <Mic size={15} strokeWidth={2.2} />
                    </button>
                  )}
                  <button
                    type="submit"
                    aria-label={tr('发送消息', 'Send')}
                    className="btn btn-primary"
                    disabled={submitting || !chatInput.trim()}
                  >
                    <ArrowUp size={15} strokeWidth={2.4} />
                  </button>
                </div>
              </form>
              )}
            </section>
          ); })()}
        </div>
      )}

      {/* Popover B: Strictly Read-Only Sub-Agent Progress Card */}
      {showPopover && effectiveBookmark?.kind === 'agent' && (() => {
            const agent = agentsById.get(effectiveBookmark.agentId);
            if (!agent) return null;
            const info = getAgentLiveSummary(agent);
            const dept = agent.departmentId ? deptsById.get(agent.departmentId) : undefined;
            const superior = agent.reportsToAgentId
              ? agentsById.get(agent.reportsToAgentId)
              : undefined;
            const quota = quotaByModel.get(agent.model);

            return (
              <section className="bookmark-popover agent-card">
                <div className="popover-header">
                  <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                    <div className="agent-avatar" style={{ background: agent.avatarColor }}>
                      {agent.name.slice(0, 1)}
                    </div>
                    <div>
                      <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                        <strong style={{ fontSize: 13 }}>{agent.name}</strong>
                        <span className="model-chip">{agent.model}</span>
                        <span className={`tier-pill tier-${agent.tier}`}>
                          {TIER_LABEL[agent.tier]}
                        </span>
                      </div>
                      <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                        {dept ? `${dept.name} · ` : ''}
                        {superior ? tr(`上级：${superior.name} · `, `Reports to ${superior.name} · `) : ''}
                        {AGENT_STATUS_LABEL[agent.status]}
                      </div>
                    </div>
                  </div>
                  <button className="btn btn-ghost" style={{ padding: 4 }} onClick={closePopover} aria-label={tr('关闭', 'Close')}>
                    <X size={14} />
                  </button>
                </div>

                {quota && (
                  <div className="agent-quota-bar">
                    <span>
                      {quota.remainingLabel} · {tr('过去1h：', 'Last hour: ')}{Math.round((quota.usageLastHourTokens || 0) / 1000)}K tok
                    </span>
                    {typeof quota.remainingPct === 'number' ? (
                      <strong style={{ color: quotaTone(quota.remainingPct) }}>
                        {quota.remainingPct}%
                      </strong>
                    ) : (
                      <strong style={{ color: 'var(--text-muted)', fontSize: 11 }}>{tr('实测用量', 'Measured usage')}</strong>
                    )}
                  </div>
                )}

                <div className="popover-body">
                  {info.tasks.length === 0 ? (
                    <div style={{ fontSize: 12, color: 'var(--text-muted)', padding: '12px 0' }}>
                      {tr(
                        `当前无待执行小计划，等待主控 ${master?.name || '主控'} 调度。`,
                        `Nothing queued. Waiting for ${master?.name || 'the main agent'} to assign work.`
                      )}
                    </div>
                  ) : (
                    <div className="dock-plan-steps">
                      {info.tasks.map((task) => {
                        const tr = tracks.find((t) => t.id === task.trackId);
                        return (
                          <button
                            key={task.id}
                            className="popover-task-link"
                            onClick={() => {
                              setDetailTab('plan');
                              onSelectTrack(task.trackId);
                            }}
                          >
                            <div className="dock-step-top">
                              <span className="dock-step-title">{task.title}</span>
                              <span className="task-node-pct">{task.progress}%</span>
                            </div>
                            <div className="dock-step-detail">
                              {tr ? `${tr.code} v${tr.version} · ` : ''}
                              {task.outputSummary || task.detail}
                            </div>
                            <div className="progress-track" style={{ width: '100%', height: 5, marginTop: 6 }}>
                              <div
                                className={`progress-fill ${task.status}`}
                                style={{ width: `${task.progress}%` }}
                              />
                            </div>
                          </button>
                        );
                      })}
                    </div>
                  )}
                </div>
              </section>
            );
          })()}

      {/* Free-standing bookmarks tucked into the screen edge; touching one pops it out */}
      <div
        className="dock-tabs"
        onMouseEnter={() => setRailHot(true)}
        onMouseLeave={() => {
          setHoveredTab(null);
          setRailMenu(null);
          setRailHot(false);
        }}
        onKeyDown={(e) => {
          if (e.key === 'Escape') setRailMenu(null);
        }}
      >
        {orderedMasters.map((m) => {
          const { scope, primaryTrack, doneTasks, totalTasks, statusText: ownStatus, runningSubs, tone: ownTone } = tabState(m);
          const crew = crewOfRep.get(m.id);
          for (const x of crew || [m]) soundKinds[x.id] = tabState(x).soundKind;
          const crewStates = crew?.map(tabState);
          const tone = crewStates ? crewTone(crewStates.map((c) => c.tone)) : ownTone;
          const statusText = crew && crewStates ? crewStatus(crewStates) : ownStatus;
          const isOpen = crew ? crew.some((x) => x.id === openMasterId) : openMasterId === m.id;
          const crewLead = crew ? crewLeadOf(crew) : m;
          // A bookmark whose right-click menu is open stays out: the menu hangs off its edge,
          // and pulling it back in would move the menu out from under the pointer heading to it.
          // One bookmark slides out at a time: pointing at (or opening the menu of) another one
          // tucks the open one back in, so two never cover each other.
          const otherPointed =
            (hoveredTab !== null && hoveredTab !== m.id && railIds.includes(hoveredTab)) ||
            (railMenu !== null && railMenu !== m.id && railIds.includes(railMenu));
          const isOut = hoveredTab === m.id || railMenu === m.id || (isOpen && !otherPointed);
          const rowTitle = crew ? crewTitle(crew) : primaryTrack?.title || m.name;
          const shortTitle = shortLabel(crew ? rowTitle : sessionInfo(m).title || rowTitle);

          const pinnedAt = railPrefs.pinned.indexOf(m.id);
          const slotIndex = orderedMasters.indexOf(m);
          // While dragging, neighbours slide aside to show where the bookmark will land.
          let slotStyle: CSSProperties | undefined;
          if (railDrag?.moved) {
            const { from, to, pitch } = railDrag;
            if (railDrag.id === m.id) {
              slotStyle = { transform: `translateY(${railDrag.dy}px)`, zIndex: 5, transition: 'none' };
            } else if (from < to && slotIndex > from && slotIndex <= to) {
              slotStyle = { transform: `translateY(${-pitch}px)` };
            } else if (to < from && slotIndex >= to && slotIndex < from) {
              slotStyle = { transform: `translateY(${pitch}px)` };
            }
          }
          return (
            <div
              key={m.id}
              className={`dock-tab-slot ${railDrag?.moved ? 'is-sorting' : ''} ${railDrag?.moved && railDrag.id === m.id ? 'is-dragging' : ''} ${railDrag?.side && railDrag.id === m.id ? 'is-side-drag' : ''} ${railLanded ? 'is-landed' : ''}`}
              style={slotStyle}
            >
            <button
              type="button"
              data-tab={m.id}
              className={`dock-tab is-${tone} app-${clientOf(crewLead).cls} ${isOut ? 'is-out' : ''} ${isOpen ? 'is-open' : ''} ${crew ? 'is-crew' : teamOf(m.sessionId) ? (teamOf(m.sessionId)!.lead.sessionId === m.sessionId ? 'is-team-lead' : 'is-team-member') : ''}`}
              aria-expanded={isOpen}
              onMouseEnter={() => setHoveredTab(m.id)}
              onFocus={(e) => {
                // Keyboard focus only: a clicked bookmark must not pop back out by itself
                // when the window is re-activated and the browser restores focus to it.
                if (e.currentTarget.matches(':focus-visible')) setHoveredTab(m.id);
              }}
              onPointerDown={(e) => {
                if (e.button !== 0 || e.ctrlKey) return;
                e.currentTarget.setPointerCapture(e.pointerId);
                // Measure untransformed slot positions once, so sliding neighbours never
                // swap back under the cursor.
                const slots = [...(e.currentTarget.closest('.dock-tabs')?.querySelectorAll<HTMLElement>(':scope > .dock-tab-slot') || [])];
                const centers = slots.map((el) => el.offsetTop + el.offsetHeight / 2);
                const from = slotIndex;
                const pitch = centers.length > 1 ? (centers[centers.length - 1] - centers[0]) / (centers.length - 1) : 36;
                setRailDrag({ id: m.id, startX: e.clientX, startY: e.clientY, dy: 0, moved: false, from, to: from, centers, pitch });
              }}
              onPointerMove={(e) => {
                if (!railDrag || railDrag.id !== m.id) return;
                const dy = e.clientY - railDrag.startY;
                const dx = e.clientX - railDrag.startX;
                // Sideways, toward the middle of the screen: move the whole rail instead.
                const inward = dockSide === 'right' ? -dx : dx;
                if (!railDrag.side && inward > 24 && Math.abs(dx) > Math.abs(dy) * 1.2) {
                  if (sideBridge) {
                    const r = e.currentTarget.closest('.dock-tabs')?.getBoundingClientRect();
                    sideBridge.postMessage({ sideDrag: 'start', rail: r ? [r.x, r.y, r.width, r.height] : [] });
                  }
                  setRailDrag({ ...railDrag, moved: true, side: true, dy: 0, to: railDrag.from, gx: e.clientX });
                  setHoveredTab(null);
                  return;
                }
                if (railDrag.side) {
                  if (!sideBridge) {
                    const armed = dockSide === 'right' ? e.clientX < window.innerWidth / 2 : e.clientX > window.innerWidth / 2;
                    setRailDrag({ ...railDrag, gx: e.clientX, armed });
                  }
                  return;
                }
                if (railDrag.moved || Math.abs(dy) > 6) {
                  const { centers, from } = railDrag;
                  const at = (centers[from] ?? 0) + dy;
                  let to = 0;
                  centers.forEach((c, i) => { if (Math.abs(c - at) < Math.abs(centers[to] - at)) to = i; });
                  setRailDrag({ ...railDrag, dy, moved: true, to });
                  setHoveredTab(null);
                }
              }}
              onPointerUp={() => {
                const drag = railDrag;
                setRailDrag(null);
                if (!drag || drag.id !== m.id || !drag.moved) return;
                // The click that ends a drag is not a click; any later one is.
                suppressClickRef.current = true;
                window.setTimeout(() => { suppressClickRef.current = false; }, 0);
                if (drag.side) {
                  // The desktop app decides from where the pointer really is; the page only
                  // knows in a browser.
                  if (sideBridge) sideBridge.postMessage({ sideDrag: 'end' });
                  else if (drag.armed) onToggleSide();
                  return;
                }
                // Land without animating the slots back from their preview offsets.
                setRailLanded(true);
                requestAnimationFrame(() => requestAnimationFrame(() => setRailLanded(false)));
                if (drag.to !== drag.from) dropOnRail(m.id, drag.to);
              }}
              onPointerCancel={() => setRailDrag(null)}
              onLostPointerCapture={() => setRailDrag((d) => (d && d.id === m.id ? null : d))}
              onClick={(e) => {
                e.currentTarget.blur();
                if (suppressClickRef.current) {
                  suppressClickRef.current = false;
                  return;
                }
                setRailMenu(null);
                // Same as any bookmark: the open one closes, otherwise it opens on its lead.
                toggleBookmark(crew && isOpen && openMasterId ? openMasterId : crewLead.id);
              }}
              onContextMenu={(e) => {
                e.preventDefault();
                setRailMerge(false);
                setRailMenu((cur) => (cur === m.id ? null : m.id));
              }}
              aria-label={`${rowTitle} · ${statusText}${pinnedAt >= 0 ? tr(' · 已固定', ' · Pinned') : ''}`}
            >
              <span className="dock-tab-progress" aria-hidden="true">
                <span style={{ width: `${scope.mProgress}%` }} />
              </span>
              {(
                // The app's icon inside a ring: the ring's colour is the status, how far
                // round it goes is how much of the plan is done. Same when it slides out.
                <span className="dock-tab-ring" aria-hidden="true" style={{ '--p': crew ? 100 : scope.mProgress } as CSSProperties}>
                  <img src={`/app-icons/${clientOf(crewLead).cls}.png`} alt="" draggable={false} />
                  {crew && <span className="dock-tab-crew-count">{crew.length}</span>}
                  {pinnedAt >= 0 && (
                    <span className="dock-tab-pin-badge">
                      <Pin size={7} strokeWidth={2.8} />
                    </span>
                  )}
                </span>
              )}
              {!isOut && <span className="dock-tab-short" aria-hidden="true">{shortTitle}</span>}
              <span className="dock-tab-body" aria-hidden={!isOut}>
                <span className="dock-tab-title">{rowTitle}</span>
                {crew && crewStates ? (
                  <span className="dock-tab-detail dock-tab-crew-row">
                    {crew.map((x, i) => (
                      <span key={x.id} className={`dock-tab-crew-mini is-${crewStates[i].tone}`}>
                        <img src={`/app-icons/${clientOf(x).cls}.png`} alt="" draggable={false} />
                      </span>
                    ))}
                    <span className="dock-tab-status">{statusText}</span>
                  </span>
                ) : (
                <span className="dock-tab-detail">
                  <span className="dock-tab-status">{statusText}</span>
                  {' · '}
                  {compactModelLabel(m.model)}
                  {totalTasks > 0 ? ` · ${doneTasks}/${totalTasks}` : ''}
                  {runningSubs > 0 ? tr(` · 子 Agent ${runningSubs}`, ` · ${runningSubs} subagent${runningSubs === 1 ? '' : 's'}`) : ''}
                </span>
                )}
              </span>
              {isOut && !crew && totalTasks > 0 && <span className="dock-tab-pct">{scope.mProgress}%</span>}
            </button>
            {railMenu === m.id && railMerge && (
              <div className="dock-tab-flyout dock-rail-menu dock-rail-merge" role="menu">
                <div className="dock-rail-menu-head">{tr('和哪个会话合成一组？', 'Group with which session?')}</div>
                {mergeTargets(crew, m).map((x) => {
                  const xc = crewOfRep.get(x.id);
                  return (
                    <button
                      key={x.id}
                      type="button"
                      role="menuitem"
                      onClick={() => {
                        const target = (xc ? xc[0] : x).sessionId as string;
                        void api.linkCrew(crewLead.sessionId as string, target).catch(() => undefined);
                        setRailMenu(null);
                        setRailMerge(false);
                      }}
                    >
                      <img src={`/app-icons/${clientOf(xc ? xc[0] : x).cls}.png`} alt="" draggable={false} />
                      <span>{xc ? crewTitle(xc) : sessionInfo(x).title}</span>
                    </button>
                  );
                })}
                {mergeTargets(crew, m).length === 0 && (
                  <button type="button" disabled>{tr('侧栏上没有别的会话', 'No other session on the rail')}</button>
                )}
              </div>
            )}
            {railMenu === m.id && !railMerge && (
              <div className="dock-tab-flyout dock-rail-menu" role="menu">
                {crewLead.sessionId && (
                  <button type="button" role="menuitem" onClick={() => setRailMerge(true)}>
                    {tr('合并到…', 'Group with…')}
                  </button>
                )}
                {(crew || [m]).some((x) => x.sessionId && crewLinks[x.sessionId]) && (
                  <button
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      for (const x of crew || [m]) {
                        if (x.sessionId && crewLinks[x.sessionId]) void api.unlinkCrew(x.sessionId).catch(() => undefined);
                      }
                      setRailMenu(null);
                    }}
                  >
                    {tr('拆开手动合并', 'Ungroup')}
                  </button>
                )}
                <button type="button" role="menuitem" onClick={() => { togglePin(m.id); setRailMenu(null); }}>
                  {pinnedAt >= 0 ? tr('取消固定', 'Unpin') : tr('固定在侧栏', 'Pin to rail')}
                </button>
                {pinnedAt >= 0 && (
                  <>
                    <button type="button" role="menuitem" disabled={pinnedAt === 0} onClick={() => movePinned(m.id, -1)}>
                      {tr('上移', 'Move up')}
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      disabled={pinnedAt === railPrefs.pinned.length - 1}
                      onClick={() => movePinned(m.id, 1)}
                    >
                      {tr('下移', 'Move down')}
                    </button>
                  </>
                )}
                <button type="button" role="menuitem" onClick={() => { hideFromRail(m.id); setRailMenu(null); }}>
                  {tr('从侧栏去掉', 'Remove from rail')}
                </button>
              </div>
            )}
            </div>
          );
        })}

        {/* Tools group below a thin line: quotas, then sessions list + tools in one tab. */}
        <div className="dock-rail-sep" aria-hidden="true" />
        {railDrag?.side && !sideBridge && railDrag.gx != null && (() => {
          const rail = document.querySelector('.bookmark-dock-root .dock-tabs')?.getBoundingClientRect();
          if (!rail) return null;
          const target = dockSide === 'right' ? 'left' : 'right';
          return createPortal(
            <div className={`dock-side-overlay ${document.querySelector('.bookmark-dock-root.is-light') ? 'is-light' : ''}`} aria-hidden="true">
              {railDrag.armed && (
                <div
                  className={`dock-side-slot at-${target}`}
                  style={{ top: rail.y, height: rail.height, width: rail.width }}
                >
                  <span>{target === 'left' ? tr('松手移到左侧', 'Release to move left') : tr('松手移到右侧', 'Release to move right')}</span>
                </div>
              )}
              <div
                className={`dock-side-ghost ${railDrag.armed ? 'is-armed' : ''}`}
                style={{
                  top: rail.y,
                  height: rail.height,
                  width: rail.width,
                  left: Math.min(Math.max(0, railDrag.gx - rail.width / 2), window.innerWidth - rail.width),
                }}
              />
            </div>,
            document.body
          );
        })()}

        {/* One card at the bottom: quota meters on top (touch for the full rows), then the
            sessions list and the tools as two small icons. */}
        <div data-tab="quota" className="dock-tab dock-tab-quota dock-tab-card">
            {hoveredTab === 'quota' && railMenu !== 'settings' && (
              <div className="dock-tab-flyout">
                <div className="dock-quota-footer">
                  <div className="dock-quota-head">
                    <span>{tr('额度 · 剩余', 'Usage left')}</span>
                    {onToggleQuotaBalance && (
                      <button
                        className={`dock-balance-btn ${quotaBalanceEnabled ? 'is-on' : ''}`}
                        onClick={() => void onToggleQuotaBalance()}
                        title={tr(
                          '开启后，主控 Agent 将按各供应商剩余额度自动路由 Sub-Agent 以平衡配额并省 Token',
                          'When on, the main agent routes subagents by each vendor’s remaining quota to balance usage and save tokens'
                        )}
                      >
                        <Scale size={11} />
                        <span>{quotaBalanceEnabled ? tr('平衡额度 · 开', 'Balance · On') : tr('平衡额度', 'Balance')}</span>
                      </button>
                    )}
                  </div>
                  <div className="dock-q-cols" aria-hidden="true">
                    <span />
                    <span>{tr('5 小时', '5 hours')}</span>
                    <span>{tr('7 天', '7 days')}</span>
                  </div>
                  {quotaLines.map((line) => (
                    <div key={line.key} className="dock-q-row">
                      <div className="dock-q-name">
                        <span className="dock-q-title">
                          <img className="dock-q-icon" src={quotaIcon(line.key)} alt="" draggable={false} />
                          {line.name}
                        </span>
                        {line.scope && <span className="dock-q-meta">{line.scope}</span>}
                        <span className="dock-q-metarow">
                          <span className="dock-q-meta">{line.observedAtMs ? tr(`${formatReadingTime(line.observedAtMs)} 读数`, `as of ${formatReadingTime(line.observedAtMs)}`) : ''}</span>
                          <button
                            type="button"
                            className={`dock-q-eye ${railPrefs.quotaHidden.includes(line.key) ? 'is-off' : ''}`}
                            onClick={() =>
                              updateRail((p) => ({
                                ...p,
                                quotaHidden: p.quotaHidden.includes(line.key)
                                  ? p.quotaHidden.filter((k) => k !== line.key)
                                  : [...p.quotaHidden, line.key],
                              }))
                            }
                            title={railPrefs.quotaHidden.includes(line.key) ? tr('侧栏不显示 · 点一下显示', 'Hidden on rail · click to show') : tr('侧栏显示中 · 点一下隐藏', 'Shown on rail · click to hide')}
                            aria-pressed={!railPrefs.quotaHidden.includes(line.key)}
                          >
                            {railPrefs.quotaHidden.includes(line.key) ? <EyeOff size={11} /> : <Eye size={11} />}
                          </button>
                        </span>
                      </div>
                      {line.windows.length === 0 ? (
                        <span className="dock-q-note">{line.note || tr('暂无读数', 'No reading yet')}</span>
                      ) : (
                        (['5h', '7d'] as const).map((label) => {
                          const w = line.windows.find((x) => x.label === label);
                          if (!w) return <span key={label} className="dock-q-cell is-none">—</span>;
                          const tone = w.remainingPct <= 15 ? 'is-low' : w.remainingPct <= 35 ? 'is-warn' : '';
                          return (
                            <span
                              key={label}
                              className={`dock-q-cell ${tone}`}
                              title={tr(
                                `${label === '5h' ? '5 小时' : '7 天'}额度剩 ${w.remainingPct}%${
                                  w.resetsAtMs ? `，${formatUntil(w.resetsAtMs, nowMs)}后重置` : ''
                                }`,
                                `${label === '5h' ? '5-hour' : '7-day'} limit: ${w.remainingPct}% left${
                                  w.resetsAtMs ? `, resets in ${formatUntil(w.resetsAtMs, nowMs)}` : ''
                                }`
                              )}
                            >
                              <span className="dock-q-pct">
                                {w.remainingPct}
                                <small>%</small>
                              </span>
                              <span className="dock-q-bar">
                                <span className={quotaFillClass(w.remainingPct)} style={{ width: `${Math.max(2, w.remainingPct)}%` }} />
                              </span>
                              <span className="dock-q-reset">{w.resetsAtMs ? tr(`${formatUntilShort(w.resetsAtMs, nowMs)}后重置`, `resets ${formatUntilShort(w.resetsAtMs, nowMs)}`) : ' '}</span>
                            </span>
                          );
                        })
                      )}
                    </div>
                  ))}
                </div>
              </div>
            )}
              {(() => {
                // One horizontal bar per subscription the user chose to show, each for
                // whichever of 5 小时 / 7 天 runs out first.
                const items = quotaLines
                  .filter((line) => !railPrefs.quotaHidden.includes(line.key))
                  .map((line) => {
                    const w = line.windows.length
                      ? line.windows.reduce((low, x) => (x.remainingPct < low.remainingPct ? x : low))
                      : null;
                    const span = w ? (w.label === '5h' ? tr('5 小时', '5-hour') : tr('7 天', '7-day')) : '';
                    return {
                      line,
                      pct: w ? w.remainingPct : null,
                      badge: line.key.startsWith('agy-') ? (line.scope?.startsWith('Gemini') ? 'G' : 'C') : '',
                      title: tr(
                        `${line.name}${line.scope ? `（${line.scope}）` : ''}：${
                          w
                            ? `${span}剩 ${w.remainingPct}%${w.resetsAtMs ? `，${formatUntil(w.resetsAtMs, nowMs)}后重置` : ''}（先用完的那个）`
                            : line.note || '暂无读数'
                        }`,
                        `${line.name}${line.scope ? ` (${line.scope})` : ''}: ${
                          w
                            ? `${span} limit: ${w.remainingPct}% left${w.resetsAtMs ? `, resets in ${formatUntil(w.resetsAtMs, nowMs)}` : ''} (runs out first)`
                            : line.note || 'No reading yet'
                        }`
                      ),
                    };
                  });
                const tone = (pct: number | null) => (pct == null ? 'is-unknown' : pct <= 15 ? 'is-low' : pct <= 35 ? 'is-warn' : 'is-ok');
                return (
                  <span
                    className={`dock-card-meters dock-qh ${items.length ? '' : 'is-empty'}`}
                    onMouseEnter={() => setHoveredTab('quota')}
                    aria-label={tr('额度剩余', 'Usage left')}
                    title={items.length ? undefined : tr('额度 · 侧栏未选任何一家，点开勾选', 'Usage · none shown on the rail, open to pick')}
                  >
                    {items.length === 0 ? (
                      <Gauge size={12} />
                    ) : (
                      items.map((it) => (
                        <span key={it.line.key} className={`dock-qh-row ${tone(it.pct)}`} title={it.title}>
                          <span className="dock-qm-icon">
                            <img src={quotaIcon(it.line.key)} alt="" draggable={false} />
                            {it.badge && <b>{it.badge}</b>}
                          </span>
                          <span className="dock-qh-bar">
                            {it.pct != null && <span style={{ width: `${Math.max(4, it.pct)}%` }} />}
                          </span>
                        </span>
                      ))
                    )}
                  </span>
                );
              })()}
          <span className="dock-card-rule" aria-hidden="true" />
          <div className="dock-card-actions">
          {(
            <div
              data-tab="sessions"
              className={`dock-card-btn dock-tab-sessions-half ${hoveredTab === 'sessions' ? 'is-on' : ''}`}
              onMouseEnter={() => setHoveredTab('sessions')}
              aria-label={offRailMasters.length ? tr(`会话 · 另有 ${offRailMasters.length} 个`, `Sessions · ${offRailMasters.length} more`) : tr('会话 · 都在侧栏上', 'Sessions · all on the rail')}
            >
              <span className="dock-card-ico">
                <List size={12} />
                {offRailMasters.length > 0 && <span className="dock-card-count">{offRailMasters.length}</span>}
              </span>
              {hoveredTab === 'sessions' && (
                <div className="dock-tab-flyout dock-sessions-list">
                  <div className="dock-quota-head"><span>{offRailMasters.length ? tr(`会话 · 不在侧栏的 ${offRailMasters.length} 个`, `Sessions · ${offRailMasters.length} not on the rail`) : tr('会话', 'Sessions')}</span></div>
                  {offRailMasters.length === 0 && <div className="dock-sessions-empty">{tr('所有会话都在侧栏上了', 'All sessions are on the rail')}</div>}
                  {offRailMasters.slice(0, 40).map((m) => {
                    const info = sessionInfo(m);
                    const client = clientOf(m);
                    const rowScope = getMasterScope(m);
                    const rowTone = m.pendingQuestion || m.pendingApproval ? 'alert' : m.status === 'working' ? 'running' : 'done';
                    return (
                    <div key={m.id} className="dock-sessions-row">
                      <button type="button" className="dock-sessions-open" onClick={() => toggleBookmark(m.id)} title={info.title}>
                        <span className="dock-sessions-name">
                          <span
                            className={`dock-tab-ring chat-head-ring is-${rowTone}`}
                            aria-hidden="true"
                            style={{ '--p': rowScope.mProgress } as CSSProperties}
                          >
                            <img src={`/app-icons/${client.cls}.png`} alt="" draggable={false} />
                          </span>
                          <span className="dock-sessions-title">{info.title}</span>
                        </span>
                        <span className="dock-sessions-meta">
                          {[
                            info.folder,
                            m.status === 'working'
                              ? tr('进行中', 'Working')
                              : info.at
                              ? tr(`${formatAgo(new Date(info.at).toISOString(), nowMs)}活动`, `active ${formatAgo(new Date(info.at).toISOString(), nowMs)}`)
                              : '',
                            railPrefs.hidden.includes(m.id) ? tr('已从侧栏去掉', 'Removed from rail') : '',
                          ]
                            .filter(Boolean)
                            .join(' · ')}
                        </span>
                      </button>
                      <button type="button" className="dock-sessions-restore" onClick={() => restoreToRail(m.id)}>
                        {tr('放回侧栏', 'Add to rail')}
                      </button>
                    </div>
                    );
                  })}
                </div>
              )}
            </div>
          )}
          <button
            type="button"
            className={`dock-card-btn dock-settings-btn ${railMenu === 'settings' ? 'is-on' : ''}`}
            onClick={() => setRailMenu((cur) => (cur === 'settings' ? null : 'settings'))}
            onMouseEnter={() => setHoveredTab(null)}
            title={tr('设置', 'Settings')}
            aria-label={tr('设置', 'Settings')}
            aria-expanded={railMenu === 'settings'}
          >
            <Settings size={12} />
          </button>
          </div>
          {/* Settings for the whole rail. New ones go here. */}
          {railMenu === 'settings' && (
            <div className="dock-tab-flyout dock-settings" role="dialog" aria-label={tr('设置', 'Settings')}>
              <div className="dock-quota-head"><span>{tr('设置', 'Settings')}</span></div>
              <button type="button" className="dock-set-row" onClick={cycleTone}>
                <span className="dock-set-ico">
                  {toneChoice === 'auto' ? <SunMoon size={13} /> : toneChoice === 'dark' ? <Moon size={13} /> : <Sun size={13} />}
                </span>
                <span className="dock-set-text">
                  <strong>{tr('外观', 'Appearance')}</strong>
                  <span>
                    {toneNow}
                    {toneChoice === 'auto' && (dockTone === 'dark' ? tr('（现在是深色）', ' (dark now)') : tr('（现在是白色）', ' (light now)'))}
                  </span>
                </span>
                <span className="dock-set-val">{tr(`点击换成${toneNext}`, `Click for ${toneNext}`)}</span>
              </button>
              <button type="button" className="dock-set-row" role="switch" aria-checked={soundOn} onClick={toggleSound}>
                <span className="dock-set-ico">{soundOn ? <Bell size={13} /> : <BellOff size={13} />}</span>
                <span className="dock-set-text">
                  <strong>{tr('提示音', 'Sounds')}</strong>
                  <span>{tr('等你、跑完、出错时响一声', 'When a session needs you, finishes or fails')}</span>
                </span>
                <span className={`dock-set-switch ${soundOn ? 'is-on' : ''}`} aria-hidden="true"><i /></span>
              </button>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
