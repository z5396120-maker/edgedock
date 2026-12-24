import { tr } from './i18n';

export type ModelTier = 'flagship' | 'balanced' | 'fast';

export type AgentStatus = 'idle' | 'planning' | 'working' | 'waiting_human' | 'reviewing';

export interface Agent {
  id: string;
  name: string;
  role: 'master' | 'sub';
  title: string;
  model: string;
  tier: ModelTier;
  status: AgentStatus;
  avatarColor: string;
  departmentId?: string;
  reportsToAgentId?: string;
  ownerMasterId?: string;
  lifecycle?: 'active' | 'closed';
  /** Its session was archived or deleted in its own app: not shown until it comes back there. */
  putAway?: boolean;
  lastActiveTrackId?: string;
  currentTaskId?: string;
  currentTrackId?: string;
  sessionKey?: string;
  sessionId?: string;
  cwd?: string;
  /** When the agent's own session last wrote anything (synced sessions only). */
  lastActivityAt?: string;
  /** A multiple-choice question this session is waiting on (read from its own log). */
  pendingQuestion?: PendingQuestion;
  /** Set while a Claude question also waits on the board: answering it there goes through this request. */
  questionRequestId?: string;
  /** Files it sent you and pictures you sent it in the conversation, newest last. */
  sessionFiles?: { path: string; name: string; image: boolean; from: 'agent' | 'user'; at?: string; caption?: string }[];
  /** What the session is doing right now (its latest tool call), while it works. */
  activity?: { text: string; at?: string; /** It waits on a confirmation only the Claude app can take (computer control). */ confirmInApp?: boolean };
  /** What became of a click on 回到 Claude for a session the Claude app could not take right away. */
  openNotice?: { state: 'waiting' | 'terminal' | 'failed'; text: string };
  /** The Claude desktop app's "next step" box for the last turn. */
  nextStep?: { id?: string; at?: string; recap: string; ask?: string; actions?: { label?: string; action?: string }[] };
  /** Something the session waits for you to approve: in its own app (Antigravity), or on the board (Claude Code / Codex, with an id). */
  pendingApproval?: {
    provider: string;
    tool?: string;
    detail?: string;
    since?: string;
    /** Set when the request waits on the board itself: it can be answered from here. */
    id?: string;
    /** Claude offers "always allow" for this one. */
    canAlways?: boolean;
    /** What that "always" choice does, in Claude's terms ("以后「npm test」都允许"). */
    alwaysLabel?: string;
  };
  createdAt: string;
}

export interface Department {
  id: string;
  name: string;
  kind: 'execution' | 'review' | 'custom';
  color: string;
  leadAgentId?: string;
  description: string;
}

export interface CommChannel {
  id: string;
  fromId: string;
  toId: string;
  direction: 'one_way' | 'two_way';
  rule: string;
  enabled: boolean;
}

export interface ModelQuota {
  model: string;
  provider: string;
  remainingPct: number | null;
  quotaKind?: 'provider' | 'usage_only';
  remainingLabel: string;
  resetLabel: string;
  usageLastHourTokens: number;
  usageLastHourCalls: number;
  hourlyBuckets: number[];
  source?: string;
  /** When the vendor's own figure was read (ms); absent for usage-only rows. */
  observedAtMs?: number;
  /** The vendor's limit windows ("5h", "7d"), same shape for every vendor. */
  windows?: { label: string; remainingPct: number; resetsAtMs?: number | null }[];
  /** Set on the single Claude row: every Claude model folded into it, largest 5h usage first. */
  mergedModels?: { model: string; tokens5h: number }[];
}

/** Looks a quota row up by model name, including models folded into a merged row. */
export function indexQuotasByModel(quotas: ModelQuota[]): Map<string, ModelQuota> {
  const map = new Map<string, ModelQuota>();
  for (const q of quotas) {
    for (const merged of q.mergedModels || []) map.set(merged.model, q);
  }
  for (const q of quotas) map.set(q.model, q);
  return map;
}

export type QuotaVendor = 'OpenAI' | 'Google' | 'Anthropic' | '其他';

/** Which vendor's account a quota row draws on (the log it came from wins over the model name). */
export function quotaVendor(q: ModelQuota): QuotaVendor {
  if (q.source === 'codex-live') return 'OpenAI';
  if (q.source === 'antigravity-live') return 'Google';
  if (q.source === 'claude-live') return 'Anthropic';
  const text = `${q.provider} ${q.model}`;
  if (/openai|codex|gpt|^o[134]/i.test(text)) return 'OpenAI';
  if (/google|gemini|antigravity/i.test(text)) return 'Google';
  if (/anthropic|claude|fable|opus|sonnet|haiku/i.test(text)) return 'Anthropic';
  return '其他';
}

export interface VendorQuota {
  vendor: QuotaVendor;
  /** The row that stands for the vendor: its tightest official percentage, else its first row. */
  head: ModelQuota;
  rows: ModelQuota[];
  modelCount: number;
  usageLastHourTokens: number;
  usageLastHourCalls: number;
}

/** One entry per vendor, in first-appearance order. */
export function groupQuotasByVendor(quotas: ModelQuota[]): VendorQuota[] {
  const groups = new Map<QuotaVendor, ModelQuota[]>();
  for (const q of quotas) {
    const vendor = quotaVendor(q);
    groups.set(vendor, [...(groups.get(vendor) || []), q]);
  }
  return [...groups].map(([vendor, rows]) => {
    const withPct = rows.filter((r) => typeof r.remainingPct === 'number');
    const head = withPct.length
      ? withPct.reduce((a, b) => ((b.remainingPct as number) < (a.remainingPct as number) ? b : a))
      : rows[0];
    return {
      vendor,
      head,
      rows,
      modelCount: rows.reduce((n, r) => n + (r.mergedModels?.length || 1), 0),
      usageLastHourTokens: rows.reduce((n, r) => n + (r.usageLastHourTokens || 0), 0),
      usageLastHourCalls: rows.reduce((n, r) => n + (r.usageLastHourCalls || 0), 0),
    };
  });
}

export interface Milestone {
  id: string;
  code: string;
  title: string;
  summary: string;
  order: number;
}

export interface Epic {
  id: string;
  milestoneId: string;
  code: string;
  title: string;
  goal: string;
  ownerAgentId: string;
  order: number;
}

export type UiSkin = 'midnight' | 'orca';

export type TrackStatus =
  | 'pending'
  | 'running'
  | 'needs_input'
  | 'review_ready'
  | 'done'
  | 'superseded';

export interface PendingPrompt {
  id: string;
  agentId: string;
  kind: 'decision' | 'review';
  title: string;
  message: string;
  options?: string[];
  createdAt: string;
}

export interface TrackLog {
  id: string;
  timestamp: string;
  agentId: string;
  type: 'info' | 'supervisor' | 'warning' | 'decision' | 'fork';
  message: string;
}

export interface Track {
  id: string;
  epicId: string;
  code: string;
  title: string;
  description: string;
  ownerAgentId?: string;
  sessionKey?: string;
  sessionId?: string;
  cwd?: string;
  harnessSession?: HarnessSession | null;
  version: number;
  lineageId: string;
  status: TrackStatus;
  supersedesTrackId?: string;
  supersededByTrackId?: string;
  changeReason?: string;
  modifiedBy?: string;
  createdAt: string;
  updatedAt: string;
  supersededAt?: string;
  pendingPrompt?: PendingPrompt;
  logs: TrackLog[];
}

export type TaskStatus = 'todo' | 'running' | 'blocked' | 'done' | 'cancelled';

export interface Task {
  id: string;
  trackId: string;
  title: string;
  detail: string;
  assignedAgentId: string;
  status: TaskStatus;
  progress: number;
  order: number;
  outputSummary?: string;
  startedAt?: string;
  updatedAt?: string;
  createdAt?: string;
  liveEtaSeconds?: number;
  liveUnits?: { done: number; total: number };
  watchState?: 'watching' | 'alive' | 'exited' | 'finished';
}

export interface RevisionEvent {
  id: string;
  timestamp: string;
  epicId: string;
  oldTrackId: string;
  newTrackId: string;
  oldVersion: number;
  newVersion: number;
  reason: string;
  actor: string;
  addedTasks: string[];
  removedTasks: string[];
  keptTasks: string[];
}

export interface NotificationItem {
  id: string;
  trackId: string;
  taskId?: string;
  agentId: string;
  kind: 'needs_input' | 'review_ready' | 'plan_forked' | 'task_done';
  title: string;
  message: string;
  read: boolean;
  resolved: boolean;
  createdAt: string;
}

export interface LLMConfig {
  enabled: boolean;
  baseUrl: string;
  apiKey: string;
  models: {
    flagship: string;
    balanced: string;
    fast: string;
  };
}

export interface MasterMessage {
  id: string;
  externalId?: string;
  source?: string;
  sessionId?: string;
  role: 'master' | 'user';
  timestamp: string;
  content: string;
  relatedTrackId?: string;
  kind?: 'brief' | 'decision' | 'review' | 'reply' | 'fork';
  options?: string[];
  resolved?: boolean;
}

export interface HarnessSession {
  provider: string;
  sessionId: string;
  cwd?: string;
  name?: string;
  status?: string;
  alive?: boolean;
  updatedAt?: string;
}

export interface PendingAlignment {
  id: string;
  rawPrompt: string;
  plainRestatement: string;
  questions: string[];
  answers: Array<{ q: string; a: string }>;
  currentQuestionIdx: number;
  status: 'clarifying' | 'confirmed';
  createdAt: string;
}

export interface AgentBusMessage {
  id: string;
  from: string;
  to: string;
  content: string;
  kind: 'chat' | 'handoff' | 'review' | 'reply' | 'wake';
  replyToId?: string;
  trackId?: string;
  readBy: string[];
  wakeStatus?: 'none' | 'dispatched' | 'blocked' | 'completed' | 'failed' | 'unavailable';
  wakeOutput?: string;
  createdAt: string;
}

export interface BusPeerCapability {
  installed: boolean;
  bin: string | null;
  mode: 'bus+wake' | 'bus-only';
}

export type TeamProvider = 'codex' | 'claude' | 'antigravity';
export type TeamMode = 'split' | 'solo' | 'race';

/** One session that joined a team: its own session, its own copy of the project. */
export interface TeamMember {
  id: string;
  provider: TeamProvider;
  sessionId?: string | null;
  status: 'starting' | 'working' | 'idle' | 'failed' | string;
  cwd: string;
  branch?: string;
  brief?: string;
  error?: string;
}

/** Sessions working on one task together: a lead (the session it started from) and members. */
export interface Team {
  id: string;
  title: string;
  mode: TeamMode;
  status: 'running' | 'done';
  cwd: string;
  sharedDir: string;
  isGit: boolean;
  lead: { provider: TeamProvider; sessionId: string };
  members: TeamMember[];
  log?: { at: string; text: string }[];
  createdAt: string;
}

/** What one session says its role is right now (or what you set on the rail). */
export interface CrewRole {
  role: string;
  doing?: string;
  /** Session id (or name) it waits on. */
  waitingOn?: string;
  by?: 'agent' | 'user';
  at?: string;
}

/** One hand-off between sessions of a crew, for the rail to animate. */
export interface CrewEvent {
  id: string;
  at: string;
  from: string;
  /** A session id, or "all". */
  to: string;
  kind: 'msg' | 'review' | 'report';
  label: string;
}

export interface WorkspaceState {
  projectName: string;
  llmConfig: LLMConfig;
  agents: Agent[];
  departments: Department[];
  commChannels: CommChannel[];
  modelQuotas: ModelQuota[];
  milestones: Milestone[];
  epics: Epic[];
  tracks: Track[];
  tasks: Task[];
  revisions: RevisionEvent[];
  notifications: NotificationItem[];
  masterMessages: MasterMessage[];
  agentMessages?: AgentBusMessage[];
  quotaBalanceEnabled?: boolean;
  harnessSession?: HarnessSession | null;
  harnessSessions?: HarnessSession[];
  teams?: Team[];
  crewRoles?: Record<string, CrewRole>;
  crewEvents?: CrewEvent[];
  /** Sessions you grouped on the rail: session id → group id. */
  crewLinks?: Record<string, string>;
  pendingAlignment?: PendingAlignment | null;
}

export const TIER_LABEL: Record<ModelTier, string> = {
  flagship: tr('旗舰统筹', 'Flagship'),
  balanced: tr('均衡主力', 'Balanced'),
  fast: tr('轻量高速', 'Fast'),
};

export const AGENT_STATUS_LABEL: Record<AgentStatus, string> = {
  idle: tr('空闲待命', 'Idle'),
  planning: tr('全局规划中', 'Planning'),
  working: tr('执行中', 'Working'),
  waiting_human: tr('等待人工交互', 'Waiting for you'),
  reviewing: tr('提交验收中', 'In review'),
};

export const TRACK_STATUS_LABEL: Record<TrackStatus, string> = {
  pending: tr('待启动', 'Not started'),
  running: tr('进行中', 'In progress'),
  needs_input: tr('需你交互', 'Needs input'),
  review_ready: tr('待验收', 'Ready for review'),
  done: tr('已完成', 'Done'),
  superseded: tr('已作废', 'Superseded'),
};

export interface PendingQuestion {
  toolUseId: string;
  askedAt?: string;
  /** Set for Codex / Antigravity; absent for Claude. */
  provider?: string;
  questions: {
    question: string;
    header?: string;
    multiSelect?: boolean;
    options: { label: string; description?: string; id?: string }[];
  }[];
}
