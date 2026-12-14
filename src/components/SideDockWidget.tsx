import { createPortal } from 'react-dom';
import { useEffect, useRef, useState, type CSSProperties } from 'react';
import { api } from '../api';
import { MessageText } from './MessageText';
import { QuestionCard } from './QuestionCard';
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
  type Track,
  type UiSkin,
  indexQuotasByModel,
} from '../types';
import { ProgressRing } from './ProgressRing';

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
const RAIL_KEY = 'vibeplan-rail';
const RAIL_AUTO_MAX = 8;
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
  Bash: '运行命令',
  Monitor: '运行命令',
  Edit: '修改文件',
  MultiEdit: '修改文件',
  Write: '写入文件',
  NotebookEdit: '修改笔记本',
  apply_patch: '修改文件',
  WebFetch: '访问网页',
  WebSearch: '搜索网页',
  Read: '读取文件',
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
  return { label: `回到 ${app}`, run: () => void api.openSession(sid).catch(() => undefined) };
}

/** "刚刚" / "25 分钟前" / "3 小时前" / "2 天前" — how long ago a session last wrote anything. */
function formatAgo(iso?: string, nowMs = Date.now()): string {
  if (!iso) return '';
  const at = Date.parse(iso);
  if (!Number.isFinite(at)) return '';
  const min = Math.max(0, Math.floor((nowMs - at) / 60000));
  if (min < 1) return '刚刚';
  if (min < 60) return `${min} 分钟前`;
  const h = Math.floor(min / 60);
  if (h < 24) return `${h} 小时前`;
  return `${Math.floor(h / 24)} 天前`;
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
  if (min < 60) return `${min}分`;
  const h = Math.floor(min / 60);
  if (h < 24) return min % 60 ? `${h}时${min % 60}分` : `${h}时`;
  const d = Math.floor(h / 24);
  return h % 24 ? `${d}天${h % 24}时` : `${d}天`;
}

/** "1 小时 3 分" / "2 天" — time left until a limit resets. */
function formatUntil(atMs: number, nowMs = Date.now()): string {
  const min = Math.max(0, Math.round((atMs - nowMs) / 60000));
  if (min < 60) return `${min} 分钟`;
  const h = Math.floor(min / 60);
  if (h < 24) return min % 60 ? `${h} 小时 ${min % 60} 分` : `${h} 小时`;
  const d = Math.floor(h / 24);
  return h % 24 ? `${d} 天 ${h % 24} 小时` : `${d} 天`;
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
    lines.push(fromRow('codex', 'Codex', q, `未读到官方额度 · ${q.remainingLabel}`));
  }
  const agy = quotas.filter((q) => q.source === 'antigravity-live');
  const agyOfficial = agy.filter((q) => q.windows?.length);
  if (agyOfficial.length) {
    for (const q of agyOfficial) {
      lines.push({
        ...fromRow(`agy-${q.model}`, 'Antigravity', q, ''),
        scope: q.model.startsWith('Gemini') ? 'Gemini 模型' : 'Claude / GPT 模型',
      });
    }
  } else if (agy.length) {
    lines.push(fromRow('agy', 'Antigravity', undefined, '正在向 Antigravity 查询，或它没有登录'));
  }
  const claude = quotas.find((q) => q.source === 'claude-live');
  if (claude) {
    lines.push(
      fromRow(
        'claude',
        'Claude Code',
        claude,
        `未连接官方额度（在终端用一次 Claude Code 即可）· ${claude.remainingLabel.replace(/^5h 已用/, '5 小时已用')}`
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
  commit: '提交',
  create_pr: '创建 PR',
  merge: '合并',
  fix_ci: '修 CI',
  address_comments: '处理评论',
  resolve_conflicts: '解决冲突',
  verify: '验证',
  archive: '归档',
  new_session: '新会话',
};

const VOICE_NAMES: Record<string, string> = { claude: 'Claude 语音', codex: 'Codex 语音', antigravity: 'Antigravity 语音', apple: '本机识别' };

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
      return JSON.parse(localStorage.getItem('vibeplan.doneNextSteps') || '[]');
    } catch {
      return [];
    }
  });
  useEffect(() => {
    try {
      localStorage.setItem('vibeplan.doneNextSteps', JSON.stringify(doneSteps));
    } catch {
      /* storage off: the box still closes for now */
    }
  }, [doneSteps]);
  const [submitting, setSubmitting] = useState(false);
  const [selectedMasterId, setSelectedMasterId] = useState<string | null>(null);
  const [expandedTracks, setExpandedTracks] = useState<Record<string, boolean>>({});
  const [showHistoryStages, setShowHistoryStages] = useState(false);
  const [showClosedSubs, setShowClosedSubs] = useState(false);
  const [expandedAgents, setExpandedAgents] = useState<Record<string, boolean>>({});
  const [hoveredTab, setHoveredTab] = useState<string | null>(null);
  // Dark, white, or whatever the system is using right now.
  const [toneChoice, setToneChoice] = useState<'auto' | 'dark' | 'light'>(() => {
    try {
      const saved = window.localStorage.getItem('vibeplan-dock-tone');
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
        window.localStorage.setItem('vibeplan-dock-tone', next);
      } catch {
        // ignore storage errors
      }
      return next;
    });
  };
  const toneLabel =
    toneChoice === 'auto' ? '外观：跟随系统' : toneChoice === 'dark' ? '外观：深色' : '外观：白色';
  const [showSteps, setShowSteps] = useState(true);
  const [showOlderRounds, setShowOlderRounds] = useState(false);
  const [railPrefs, setRailPrefs] = useState<RailPrefs>(loadRailPrefs);
  const [railMenu, setRailMenu] = useState<string | null>(null);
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
  const sideBridge = (window as Window & { webkit?: { messageHandlers?: { vibeplan?: { postMessage: (b: unknown) => void } } } })
    .webkit?.messageHandlers?.vibeplan;
  useEffect(() => {
    const w = window as Window & { __vibeplanSideDragEnd?: () => void };
    w.__vibeplanSideDragEnd = () => setRailDrag((d) => (d?.side ? null : d));
    return () => { delete w.__vibeplanSideDragEnd; };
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

  // Another conversation opens at its latest message.
  useEffect(() => {
    chatAtBottom.current = true;
  }, [selectedMasterId]);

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
    return { title, folder: cwd.split('/').filter(Boolean).pop() || '', at };
  };
  const lastActive = (m: Agent) => sessionInfo(m).at;
  const pinnedMasters = railPrefs.pinned
    .map((id) => effectiveMasters.find((m) => m.id === id))
    .filter((m): m is Agent => Boolean(m));
  const autoMasters = effectiveMasters
    .filter((m) => !railPrefs.pinned.includes(m.id) && !railPrefs.hidden.includes(m.id))
    .filter((m) => {
      const sc = getMasterScope(m);
      return sc.mHasAlert || m.status === 'working' || nowMs - lastActive(m) < RAIL_RECENT_MS;
    })
    .sort((a, b) => lastActive(b) - lastActive(a))
    .slice(0, RAIL_AUTO_MAX);
  let railIds = [...pinnedMasters, ...autoMasters].map((m) => m.id);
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
  });

  // One round = what you said plus the answers that followed it. The latest round stays open;
  // earlier ones fold away until asked for.
  const lastRoundStart = (() => {
    for (let i = scopedMasterMessages.length - 1; i >= 0; i -= 1) {
      if (scopedMasterMessages[i].role === 'user') return i;
    }
    return 0;
  })();
  const olderRounds = scopedMasterMessages.slice(0, lastRoundStart).filter((m) => m.role === 'user').length;
  const visibleMessages = showOlderRounds ? scopedMasterMessages : scopedMasterMessages.slice(lastRoundStart);
  useEffect(() => setShowOlderRounds(false), [master?.id, currentPrimaryTrack?.id]);
  // Opening the quota card asks Antigravity for a fresh figure (the server limits it to once a minute).
  useEffect(() => {
    if (hoveredTab === 'quota') void api.refreshQuota().catch(() => undefined);
  }, [hoveredTab]);

  const showPopover = dockState === 'expanded' && effectiveBookmark !== null;

  // The bookmark whose chat is open, if any.
  const openMasterId =
    dockState === 'expanded' && effectiveBookmark?.kind === 'master' ? selectedMaster?.id ?? null : null;

  const toggleBookmark = (masterId: string) => {
    if (openMasterId === masterId) {
      closePopover();
      return;
    }
    setSelectedMasterId(masterId);
    setShowHistoryStages(false);
    setShowSteps(true);
    setShowSubs(false);
    onSelectTrack(null);
    setActiveBookmark({ kind: 'master' });
    onChangeDockState('expanded');
    if (!masterChatOpen) onToggleMasterChat();
  };

  // The desktop shell stops delivering mouse events once the pointer is off everything we
  // draw, so it tells us when that happens and the popped-out bookmark goes back in.
  useEffect(() => {
    const w = window as unknown as {
      __vibeplanPointerLeft?: () => void;
      __vibeplanPointerAt?: (x: number, y: number) => void;
    };
    w.__vibeplanPointerLeft = () => {
      setHoveredTab(null);
      const focused = document.activeElement;
      if (focused instanceof HTMLElement && focused.closest('.dock-tab')) focused.blur();
    };
    // While another app is in front the web view gets no mouse-move events at all, so the
    // shell reports where the pointer is and the bookmark under it pops out all the same.
    w.__vibeplanPointerAt = (x, y) => {
      const tab = document.elementFromPoint(x, y)?.closest<HTMLElement>('[data-tab]');
      setHoveredTab(tab?.dataset.tab ?? null);
    };
    return () => {
      delete w.__vibeplanPointerLeft;
      delete w.__vibeplanPointerAt;
    };
  }, []);

  const closePopover = () => {
    setActiveBookmark(null);
    setHoveredTab(null);
    onSelectTrack(null);
    onChangeDockState('peek');
  };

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
      doing: done ? `已完成：${done.title}` : AGENT_STATUS_LABEL[agent.status],
      pct: done ? 100 : 0,
      tasks: myTasks,
    };
  };

  const draftKey = currentPrimaryTrack?.id ?? master?.id ?? 'default';
  const chatInput = drafts[draftKey] ?? '';
  // Voice input (desktop app only): the shell records, the words fill the box as you speak.
  const voiceBridge = (window as Window & { webkit?: { messageHandlers?: { vibeplan?: { postMessage: (b: unknown) => void } } } })
    .webkit?.messageHandlers?.vibeplan;
  const [voice, setVoice] = useState<{ on: boolean; note: string }>({ on: false, note: '' });
  // `live` turns off once the text has been sent, so late words never refill the box.
  const voiceBase = useRef<{ key: string; text: string; live: boolean }>({ key: '', text: '', live: false });
  useEffect(() => {
    const w = window as Window & { __vibeplanVoice?: (e: { state: string; text: string; provider: string; message: string }) => void };
    w.__vibeplanVoice = (e) => {
      const cur = voiceBase.current;
      const said = e.text.trim();
      if (cur.live && said && ['text', 'stopping', 'stopped'].includes(e.state)) {
        const base = cur.text;
        setDrafts((prev) => ({ ...prev, [cur.key]: base ? `${base}${/\s$/.test(base) ? '' : ' '}${said}` : said }));
      }
      if (e.state === 'listening') setVoice({ on: true, note: e.message || `正在听 · ${VOICE_NAMES[e.provider] || '本机识别'}` });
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
    return () => { delete w.__vibeplanVoice; };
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
        ? '已结束'
        : task.liveUnits
        ? `${task.liveUnits.done}/${task.liveUnits.total}${
            task.liveEtaSeconds ? ` · 余${formatShortSec(task.liveEtaSeconds)}` : ''
          }`
        : task.progress > 0
        ? `${task.progress}%${elapsed ? ` · ${elapsed}` : ''}${
            task.liveEtaSeconds ? ` · 余${formatShortSec(task.liveEtaSeconds)}` : ''
          }`
        : '进行中';
    const statusLabel =
      task.status === 'done'
        ? '已完成'
        : task.status === 'running'
        ? paused ? '停在这一步' : runningPill
        : task.status === 'blocked'
        ? '需拍板'
        : '待执行';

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

  return (
    <div className={`bookmark-dock-root ${dockSide} ${showPopover ? 'has-popover' : ''} is-${dockTone}`}>
      {/* State 3: Compact Floating Popover beside the Bookmark Stack */}
      {showPopover && effectiveBookmark?.kind === 'master' && (
        <div className="master-popover-stack">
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
                    返回计划列表
                  </button>
                  <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                    <button
                      className="btn btn-primary"
                      style={{ padding: '4px 9px', fontSize: 11.5 }}
                      onClick={onToggleMasterChat}
                    >
                      <MessageSquare size={12} />
                      {masterChatOpen ? '收纳对话' : `与 ${master?.name || 'Atlas'} 对话`}
                    </button>
                    <button className="btn btn-ghost" style={{ padding: 4 }} onClick={closePopover}>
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
                    具体计划与进度 ({trackTasks.length})
                  </button>
                  <button
                    className={`tab-btn ${detailTab === 'lineage' ? 'active' : ''}`}
                    onClick={() => setDetailTab('lineage')}
                  >
                    旧条线历史 ({lineageTracks.length})
                  </button>
                  <button
                    className={`tab-btn ${detailTab === 'logs' ? 'active' : ''}`}
                    onClick={() => setDetailTab('logs')}
                  >
                    日志 ({selectedTrack.logs.length})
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
                            placeholder="给主控 Atlas 的指令..."
                            value={replyText}
                            onChange={(e) => setReplyText(e.target.value)}
                          />
                          <div style={{ marginTop: 8, display: 'flex', justifyContent: 'flex-end', gap: 6 }}>
                            <button
                              className="btn btn-amber"
                              disabled={submitting}
                              onClick={() => handleTrackAction(selectedTrack.id, 'reply')}
                            >
                              回复主控继续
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
                              打回修改
                            </button>
                            <button
                              className="btn btn-emerald"
                              disabled={submitting}
                              onClick={() => handleTrackAction(selectedTrack.id, 'approve')}
                            >
                              验收通过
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
                                  查看
                                </button>
                              )}
                              {lt.status === 'superseded' && (
                                <button
                                  className="btn btn-amber"
                                  style={{ padding: '2px 7px', fontSize: 11 }}
                                  onClick={() => onRestoreTrack(lt.id)}
                                >
                                  <RotateCcw size={11} /> 恢复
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
                                <span>{a ? `${a.name} (${a.model})` : '系统'}</span>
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
                      恢复此旧条线
                    </button>
                  ) : (
                    <button
                      className="btn btn-primary"
                      onClick={() => onOpenFork(selectedTrack.id)}
                    >
                      <GitBranch size={12} />
                      修改计划 / 分叉新条线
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
            <section className="bookmark-popover master-chat-subcard">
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
                    {currentPrimaryTrack?.title || master?.name || '主控'}
                  </strong>
                  <span
                    className="chat-head-meta"
                    title={
                      activeThreadSession
                        ? `已绑定会话 ${activeThreadSession.sessionId}${activeThreadSession.cwd ? ` (${activeThreadSession.cwd})` : ''}`
                        : undefined
                    }
                  >
                    {(master?.name || '主控').split(' · ')[0]}
                    {master?.model ? ` · ${compactModelLabel(master.model)}` : ''}
                    {activeThreadSession ? ` · ${activeThreadSession.sessionId.replace(/^(codex|agy)-/, '').slice(0, 6)}` : ''}
                  </span>
                </div>
                {master && nativeOpener(master) && (() => {
                  const opener = nativeOpener(master)!;
                  return (
                    <button className="chat-head-btn" title="切到这个会话原来的窗口" onClick={opener.run}>
                      <ExternalLink size={11} /> {opener.label}
                    </button>
                  );
                })()}
                <button
                  className="chat-head-btn"
                  disabled={submitting}
                  onClick={() =>
                    onMasterChat({
                      message: '汇报一下当前进度',
                      ...(currentPrimaryTrack ? { trackId: currentPrimaryTrack.id } : {}),
                    })
                  }
                >
                  汇报进度
                </button>
                <button className="chat-head-close" onClick={closePopover} title="关闭" aria-label="关闭">
                  <X size={14} />
                </button>
              </div>

              <div className="chat-fold-area">
            <button type="button" className="dock-fold-line" aria-expanded={showSteps} onClick={() => setShowSteps((v) => !v)}>
              <span className="dock-section-title">当前进度</span>
              {currentTasks.length > 0 && (
                <>
                  <span className="dock-step-count">
                    {currentTasks.filter((t) => t.status === 'done').length}/{currentTasks.length} 步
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
                这个会话没有列计划。
              </div>
            ) : (() => {
              const unfinished = selectedScope.mActiveTracks.filter((tr) => tr.status !== 'done');
              const primaryStages = unfinished.length ? unfinished : selectedScope.mActiveTracks.slice(0, 1);
              const primaryIds = new Set(primaryStages.map((tr) => tr.id));
              const historyStages = selectedScope.mActiveTracks.filter((tr) => !primaryIds.has(tr.id));

              const renderStageCard = (tr: Track, isHistory: boolean) => {
                const stageTasks = tasks
                  .filter((t) => t.trackId === tr.id && t.status !== 'cancelled')
                  .sort((a, b) => (a.order || 0) - (b.order || 0));
                const stageDone = stageTasks.filter((t) => t.status === 'done').length;
                const isRework = Boolean(tr.supersedesTrackId) && tr.status === 'running';
                // A stage marked done with steps still open is not done: say what is happening.
                const stageStopped = Boolean(selectedMaster?.sessionId) && selectedMaster?.status !== 'working';
                const openDone = tr.status === 'done' && stageDone < stageTasks.length;
                const badgeKind = isRework ? 'rework' : openDone ? (stageStopped ? 'paused' : 'running') : tr.status;
                const badgeLabel = isRework
                  ? '修订中'
                  : openDone
                  ? stageStopped ? '空闲' : '进行中'
                  : TRACK_STATUS_LABEL[tr.status];
                const isOpen = expandedTracks[tr.id] ?? !isHistory;

                return (
                  <div
                    key={tr.id}
                    className={`dock-stage-card ${isRework ? 'is-rework' : ''} ${
                      isHistory ? 'is-history' : ''
                    }`}
                  >
                    <button
                      className="dock-plan-drop-head"
                      aria-expanded={isOpen}
                      onClick={() =>
                        setExpandedTracks((prev) => ({ ...prev, [tr.id]: !isOpen }))
                      }
                      title={`${tr.code} · ${tr.title}`}
                    >
                      <div className="dock-plan-drop-left">
                        {isOpen ? (
                          <ChevronDown size={13} className="dock-chevron-muted" />
                        ) : (
                          <ChevronRight size={13} className="dock-chevron-muted" />
                        )}
                        <span className={`dock-stage-badge is-${badgeKind}`}>{badgeLabel}</span>
                        <span className="dock-plan-drop-title">
                          {tr.code} · {tr.title}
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
                          <div className="dock-task-empty">这个会话没有列计划。</div>
                        )}
                        {(tr.status === 'review_ready' || tr.status === 'needs_input') && (
                          <button type="button" className="dock-stage-action" onClick={() => {
                            setDetailTab('plan');
                            onSelectTrack(tr.id);
                          }}>
                            {tr.status === 'review_ready' ? '查看验收内容' : '查看待回复问题'}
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
                        <span>已完成前置阶段（{historyStages.length}）</span>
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
              <span className="dock-section-title">子 Agent</span>
              <span className="dock-step-count">{runningSubsCount ? `${runningSubsCount} 个运行中` : '暂无运行中任务'}</span>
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
                    <div className="dock-task-empty">当前主线还没有子 Agent。</div>
                  )}
                  {activeDynamicSubs.length > 0 && (
                    <div className="dock-subagents-section">
                      <div className="dock-subagents-head">
                        <span>动态 Sub-Agent · {activeDynamicSubs.length}</span>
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
                                      <div className="dock-task-empty">待命中</div>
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
                        <span>已关闭的 Sub-Agent（{closedSubs.length}）</span>
                        {showClosedSubs ? <ChevronUp size={12} /> : <ChevronDown size={12} />}
                      </button>
                      {showClosedSubs && (
                        <div className="dock-closed-subs-list">
                          {closedSubs.map((sub) => (
                            <div key={sub.id} className="dock-closed-sub-row">
                              <span>{sub.name}</span>
                              <span style={{ color: 'var(--text-dim)', fontSize: 10 }}>
                                已关闭 · 新任务调用后重现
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
                    此主线暂无对话记录，直接输入即可精准发送给 {master?.name || '当前主控'}。
                  </div>
                ) : (<>
                {olderRounds > 0 && (
                  <button
                    type="button"
                    className="chat-older-rounds"
                    onClick={() => setShowOlderRounds((v) => !v)}
                  >
                    {showOlderRounds ? '收起更早的对话' : `更早的 ${olderRounds} 轮对话`}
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
                        <span className="chat-name">你</span>
                      )}
                      <span className="chat-time">
                        {new Date(msg.timestamp).toLocaleTimeString([], {
                          hour: '2-digit',
                          minute: '2-digit',
                        })}
                      </span>
                    </div>
                    <MessageText text={msg.content} markdown={msg.role === 'master'} />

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
                                message: '验收通过',
                                trackId: msg.relatedTrackId,
                                action: 'approve',
                              })
                            }
                          >
                            验收通过
                          </button>
                          <button
                            className="btn btn-blue"
                            style={{ padding: '3px 9px', fontSize: 11 }}
                            onClick={() => {
                              setDetailTab('plan');
                              onSelectTrack(msg.relatedTrackId!);
                            }}
                          >
                            查看计划
                          </button>
                        </div>
                      )}
                  </div>
                ))}
                </>)}
                {master?.status === 'working' && master.activity?.text && !master.pendingQuestion && (
                  <div className="chat-activity" role="status" aria-live="polite">
                    <span className="chat-activity-dot" aria-hidden="true" />
                    <span className="chat-activity-text">正在{master.activity.text}</span>
                  </div>
                )}
                <div ref={chatEndRef} />
              </div>

              {(master?.sessionFiles?.length ?? 0) > 0 && (
                <div className="dock-files" aria-label="对话里的文件和图片">
                  {master!.sessionFiles!.map((f) => (
                    <button
                      key={f.path}
                      type="button"
                      className={`dock-file ${f.image ? 'is-image' : ''}`}
                      title={`${f.from === 'user' ? '你发的' : '它发的'}：${f.caption || f.name}\n点一下打开，按住 ⌥ 点在访达里显示`}
                      onClick={(e) => void api.openSessionFile(f.path, e.altKey).catch(() => undefined)}
                    >
                      {f.image ? (
                        <img src={api.sessionFileUrl(f.path)} alt={f.name} loading="lazy" />
                      ) : (
                        <span className="dock-file-icon">{(f.name.split('.').pop() || '文件').slice(0, 4).toUpperCase()}</span>
                      )}
                      <span className="dock-file-name">{f.caption || f.name}</span>
                    </button>
                  ))}
                </div>
              )}
              {master?.nextStep && !master.pendingQuestion && !doneSteps.includes(master.nextStep.id || master.nextStep.recap) && (() => {
                const step = master.nextStep;
                const stepKey = step.id || step.recap;
                const close = () => setDoneSteps((all) => [...all.slice(-20), stepKey]);
                const opener = nativeOpener(master);
                const appName = clientOf(master).name;
                return (
                  <div className="dock-next-step" role="status" aria-label="下一步">
                    <button type="button" className="dock-next-close" aria-label="关闭下一步建议" title="关闭" onClick={close}>×</button>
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
                              title={`这个按钮要在 ${appName} 里点`}
                              disabled={!opener}
                              onClick={() => {
                                opener?.run();
                                close();
                              }}
                            >
                              {APP_ACTION_LABELS[a.action] || a.action} · 去 {appName}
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
              {master?.pendingApproval && (() => {
                const ask = master.pendingApproval;
                const opener = nativeOpener(master);
                const appName = ask.provider === 'antigravity' ? 'Antigravity' : clientOf(master).name;
                const toolLabel = TOOL_ACTION[ask.tool || ''] || (ask.tool?.startsWith('mcp__') ? '调用工具' : ask.tool ? `使用 ${ask.tool}` : '');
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
                      <strong>{appName} 想要{toolLabel || '执行一个操作'}，等你批准</strong>
                      {ask.detail && <code title={ask.detail}>{ask.detail}</code>}
                      {sendError === `perm:${ask.id}` && <span role="alert" className="dock-send-error">没送到，可能已在 {appName} 里回答过了。</span>}
                    </span>
                    {ask.id ? (
                      <span className="dock-approval-actions">
                        <button type="button" className="ask-btn" disabled={submitting} onClick={() => answer('deny')}>拒绝</button>
                        {ask.canAlways && (
                          <button type="button" className="ask-btn" disabled={submitting} onClick={() => answer('allow', true)} title="和 Claude 自己的「不再询问」选项一样">
                            {ask.alwaysLabel || '以后都允许'}
                          </button>
                        )}
                        <button type="button" className="ask-btn is-primary" disabled={submitting} onClick={() => answer('allow')}>允许</button>
                      </span>
                    ) : (
                      opener && (
                        <button type="button" className="ask-btn is-primary" onClick={opener.run}>
                          去 {appName} 批准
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
                      // Claude's question dialog takes no answer from outside: a reply sent from
                      // here only arrives after it is closed. Send the user there instead.
                      if (master.pendingQuestion.provider) return undefined;
                      const opener = nativeOpener(master);
                      return opener ? { app: 'Claude', open: opener.run } : undefined;
                    })()}
                    onSubmit={(text, answers) => {
                      setSubmitting(true);
                      setSendError(null);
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
                  {sendError === draftKey && <span role="alert" className="dock-send-error">回答没送出去，请重试，或到原 app 里回答。</span>}
              </div>) : (
              <form className="dock-chat-composer" onSubmit={handleSendChat}>
                {sendError === draftKey && <span role="alert" className="dock-send-error">发送失败，草稿已保留。请重试。</span>}
                {voice.note && <span className={`dock-voice-note ${voice.on ? 'is-on' : ''}`} role="status">{voice.note}</span>}
                <div className="composer-input-row">
                  <input
                    className="input"
                    aria-label="给主控发消息"
                    placeholder="给主控发消息…"
                    value={chatInput}
                    onChange={(e) => {
                      const value = e.target.value;
                      setDrafts((prev) => ({ ...prev, [draftKey]: value }));
                      setSendError(null);
                    }}
                  />
                  {voiceBridge && (
                    <button
                      type="button"
                      className={`dock-voice-btn ${voice.on ? 'is-on' : ''}`}
                      aria-label={voice.on ? '停止语音输入' : '语音输入'}
                      aria-pressed={voice.on}
                      title={voice.on ? '点一下结束' : '语音输入'}
                      onClick={toggleVoice}
                    >
                      <Mic size={15} strokeWidth={2.2} />
                    </button>
                  )}
                  <button
                    type="submit"
                    aria-label="发送消息"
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
                        {superior ? `上级：${superior.name} · ` : ''}
                        {AGENT_STATUS_LABEL[agent.status]}
                      </div>
                    </div>
                  </div>
                  <button className="btn btn-ghost" style={{ padding: 4 }} onClick={closePopover}>
                    <X size={14} />
                  </button>
                </div>

                {quota && (
                  <div className="agent-quota-bar">
                    <span>
                      {quota.remainingLabel} · 过去1h：{Math.round((quota.usageLastHourTokens || 0) / 1000)}K tok
                    </span>
                    {typeof quota.remainingPct === 'number' ? (
                      <strong style={{ color: quotaTone(quota.remainingPct) }}>
                        {quota.remainingPct}%
                      </strong>
                    ) : (
                      <strong style={{ color: 'var(--text-muted)', fontSize: 11 }}>实测用量</strong>
                    )}
                  </div>
                )}

                <div className="popover-body">
                  {info.tasks.length === 0 ? (
                    <div style={{ fontSize: 12, color: 'var(--text-muted)', padding: '12px 0' }}>
                      当前无待执行小计划，等待主控 {master?.name || '主控'} 调度。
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
        onMouseLeave={() => {
          setHoveredTab(null);
          setRailMenu(null);
        }}
        onKeyDown={(e) => {
          if (e.key === 'Escape') setRailMenu(null);
        }}
      >
        {orderedMasters.map((m) => {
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
          const approving = Boolean(m.pendingApproval);
          const tone = hasError ? 'error' : asking || approving || scope.mHasAlert ? 'alert' : isRunning ? 'running' : needsReview ? 'alert' : 'done';
          const statusText = hasError
            ? '出错 / 卡住'
            : asking
            ? '等你回答选择题'
            : approving
            ? m.pendingApproval?.id
              ? '等你批准（点开就能批）'
              : '等你在原 app 批准'
            : scope.mHasAlert
            ? '等你回复'
            : isRunning
            ? '进行中'
            : needsReview
            ? '等你验收'
            : isRunning
            ? '进行中'
            : totalTasks > 0 && doneTasks === totalTasks
            ? '已完成'
            : lastActive(m)
            ? `空闲 · 最后活动 ${formatAgo(new Date(lastActive(m)).toISOString(), nowMs)}`
            : '空闲';
          const runningSubs = scope.mSubs.filter(
            (sub) => sub.lifecycle !== 'closed' && sub.status === 'working'
          ).length;
          const isOpen = openMasterId === m.id;
          const isOut = isOpen || hoveredTab === m.id;
          const rowTitle = primaryTrack?.title || m.name;
          const shortTitle = shortLabel(sessionInfo(m).title || rowTitle);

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
              className={`dock-tab is-${tone} app-${client.cls} ${isOut ? 'is-out' : ''} ${isOpen ? 'is-open' : ''}`}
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
                toggleBookmark(m.id);
              }}
              onContextMenu={(e) => {
                e.preventDefault();
                setRailMenu((cur) => (cur === m.id ? null : m.id));
              }}
              aria-label={`${rowTitle} · ${statusText}${pinnedAt >= 0 ? ' · 已固定' : ''}`}
            >
              <span className="dock-tab-progress" aria-hidden="true">
                <span style={{ width: `${scope.mProgress}%` }} />
              </span>
              {(
                // The app's icon inside a ring: the ring's colour is the status, how far
                // round it goes is how much of the plan is done. Same when it slides out.
                <span className="dock-tab-ring" aria-hidden="true" style={{ '--p': scope.mProgress } as CSSProperties}>
                  <img src={`/app-icons/${client.cls}.png`} alt="" draggable={false} />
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
                <span className="dock-tab-detail">
                  <span className="dock-tab-status">{statusText}</span>
                  {' · '}
                  {compactModelLabel(m.model)}
                  {totalTasks > 0 ? ` · ${doneTasks}/${totalTasks}` : ''}
                  {runningSubs > 0 ? ` · 子 Agent ${runningSubs}` : ''}
                </span>
              </span>
              {isOut && totalTasks > 0 && <span className="dock-tab-pct">{scope.mProgress}%</span>}
            </button>
            {railMenu === m.id && (
              <div className="dock-tab-flyout dock-rail-menu" role="menu">
                <button type="button" role="menuitem" onClick={() => { togglePin(m.id); setRailMenu(null); }}>
                  {pinnedAt >= 0 ? '取消固定' : '固定在侧栏'}
                </button>
                {pinnedAt >= 0 && (
                  <>
                    <button type="button" role="menuitem" disabled={pinnedAt === 0} onClick={() => movePinned(m.id, -1)}>
                      上移
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      disabled={pinnedAt === railPrefs.pinned.length - 1}
                      onClick={() => movePinned(m.id, 1)}
                    >
                      下移
                    </button>
                  </>
                )}
                <button type="button" role="menuitem" onClick={() => { hideFromRail(m.id); setRailMenu(null); }}>
                  从侧栏去掉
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
                  <span>松手移到{target === 'left' ? '左' : '右'}侧</span>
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
            {hoveredTab === 'quota' && (
              <div className="dock-tab-flyout">
                <div className="dock-quota-footer">
                  <div className="dock-quota-head">
                    <span>额度 · 剩余</span>
                    {onToggleQuotaBalance && (
                      <button
                        className={`dock-balance-btn ${quotaBalanceEnabled ? 'is-on' : ''}`}
                        onClick={() => void onToggleQuotaBalance()}
                        title="开启后，主控 Agent 将按各供应商剩余额度自动路由 Sub-Agent 以平衡配额并省 Token"
                      >
                        <Scale size={11} />
                        <span>{quotaBalanceEnabled ? '平衡额度 · 开' : '平衡额度'}</span>
                      </button>
                    )}
                  </div>
                  <div className="dock-q-cols" aria-hidden="true">
                    <span />
                    <span>5 小时</span>
                    <span>7 天</span>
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
                          <span className="dock-q-meta">{line.observedAtMs ? `${formatReadingTime(line.observedAtMs)} 读数` : ''}</span>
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
                            title={railPrefs.quotaHidden.includes(line.key) ? '侧栏不显示 · 点一下显示' : '侧栏显示中 · 点一下隐藏'}
                            aria-pressed={!railPrefs.quotaHidden.includes(line.key)}
                          >
                            {railPrefs.quotaHidden.includes(line.key) ? <EyeOff size={11} /> : <Eye size={11} />}
                          </button>
                        </span>
                      </div>
                      {line.windows.length === 0 ? (
                        <span className="dock-q-note">{line.note || '暂无读数'}</span>
                      ) : (
                        (['5h', '7d'] as const).map((label) => {
                          const w = line.windows.find((x) => x.label === label);
                          if (!w) return <span key={label} className="dock-q-cell is-none">—</span>;
                          const tone = w.remainingPct <= 15 ? 'is-low' : w.remainingPct <= 35 ? 'is-warn' : '';
                          return (
                            <span
                              key={label}
                              className={`dock-q-cell ${tone}`}
                              title={`${label === '5h' ? '5 小时' : '7 天'}额度剩 ${w.remainingPct}%${
                                w.resetsAtMs ? `，${formatUntil(w.resetsAtMs, nowMs)}后重置` : ''
                              }`}
                            >
                              <span className="dock-q-pct">
                                {w.remainingPct}
                                <small>%</small>
                              </span>
                              <span className="dock-q-bar">
                                <span className={quotaFillClass(w.remainingPct)} style={{ width: `${Math.max(2, w.remainingPct)}%` }} />
                              </span>
                              <span className="dock-q-reset">{w.resetsAtMs ? `${formatUntilShort(w.resetsAtMs, nowMs)}后重置` : ' '}</span>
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
                    const span = w ? (w.label === '5h' ? '5 小时' : '7 天') : '';
                    return {
                      line,
                      pct: w ? w.remainingPct : null,
                      badge: line.key.startsWith('agy-') ? (line.scope?.startsWith('Gemini') ? 'G' : 'C') : '',
                      title: `${line.name}${line.scope ? `（${line.scope}）` : ''}：${
                        w
                          ? `${span}剩 ${w.remainingPct}%${w.resetsAtMs ? `，${formatUntil(w.resetsAtMs, nowMs)}后重置` : ''}（先用完的那个）`
                          : line.note || '暂无读数'
                      }`,
                    };
                  });
                const tone = (pct: number | null) => (pct == null ? 'is-unknown' : pct <= 15 ? 'is-low' : pct <= 35 ? 'is-warn' : 'is-ok');
                return (
                  <span
                    className={`dock-card-meters dock-qh ${items.length ? '' : 'is-empty'}`}
                    onMouseEnter={() => setHoveredTab('quota')}
                    aria-label="额度剩余"
                    title={items.length ? undefined : '额度 · 侧栏未选任何一家，点开勾选'}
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
              aria-label={offRailMasters.length ? `会话 · 另有 ${offRailMasters.length} 个` : '会话 · 都在侧栏上'}
            >
              <span className="dock-card-ico">
                <List size={12} />
                {offRailMasters.length > 0 && <span className="dock-card-count">{offRailMasters.length}</span>}
              </span>
              {hoveredTab === 'sessions' && (
                <div className="dock-tab-flyout dock-sessions-list">
                  <div className="dock-quota-head"><span>{offRailMasters.length ? `会话 · 不在侧栏的 ${offRailMasters.length} 个` : '会话'}</span></div>
                  {offRailMasters.length === 0 && <div className="dock-sessions-empty">所有会话都在侧栏上了</div>}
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
                            m.status === 'working' ? '进行中' : info.at ? `${formatAgo(new Date(info.at).toISOString(), nowMs)}活动` : '',
                            railPrefs.hidden.includes(m.id) ? '已从侧栏去掉' : '',
                          ]
                            .filter(Boolean)
                            .join(' · ')}
                        </span>
                      </button>
                      <button type="button" className="dock-sessions-restore" onClick={() => restoreToRail(m.id)}>
                        放回侧栏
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
            className="dock-card-btn dock-tone-btn"
            onClick={cycleTone}
            onMouseEnter={() => setHoveredTab(null)}
            title={`${toneLabel}（点击切换）`}
            aria-label={`${toneLabel}（点击切换）`}
          >
            {toneChoice === 'auto' ? <SunMoon size={12} /> : toneChoice === 'dark' ? <Moon size={12} /> : <Sun size={12} />}
          </button>
          </div>
        </div>
      </div>
    </div>
  );
}
