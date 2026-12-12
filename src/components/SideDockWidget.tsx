import { useEffect, useRef, useState } from 'react';
import {
  AlertTriangle,
  ArrowLeft,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  ChevronsDownUp,
  ChevronsUpDown,
  Cpu,
  Crown,
  GitBranch,
  Info,
  Maximize2,
  MessageSquare,
  Palette,
  Pin,
  RotateCcw,
  Scale,
  Send,
  Shield,
  Sparkles,
  User,
  X,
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
  groupQuotasByVendor,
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

export function SideDockWidget({
  dockState,
  dockSide,
  uiSkin = 'midnight',
  onToggleSkin,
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
  onEnterFullMode,
  onToggleMasterChat,
  onOpenFork,
  onRestoreTrack,
  onRespond,
  onMasterChat,
}: SideDockWidgetProps) {
  const [activeBookmark, setActiveBookmark] = useState<BookmarkTarget>(null);
  const [showSupersededList, setShowSupersededList] = useState(false);
  const [detailTab, setDetailTab] = useState<'plan' | 'lineage' | 'logs'>('plan');
  const [selectedOption, setSelectedOption] = useState('');
  const [replyText, setReplyText] = useState('');
  const [chatInput, setChatInput] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [selectedMasterId, setSelectedMasterId] = useState<string | null>(null);
  const [expandedTracks, setExpandedTracks] = useState<Record<string, boolean>>({});
  const [showHistoryStages, setShowHistoryStages] = useState(false);
  const [showClosedSubs, setShowClosedSubs] = useState(false);
  const [expandedAgents, setExpandedAgents] = useState<Record<string, boolean>>({});
  const [showAllQuotas, setShowAllQuotas] = useState(false);
  const [openVendors, setOpenVendors] = useState<Set<string>>(new Set());
  const [showThreadList, setShowThreadList] = useState(true);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const chatEndRef = useRef<HTMLDivElement | null>(null);

  const hasRunningTasks = tasks.some((t) => t.status === 'running');
  useEffect(() => {
    if (!hasRunningTasks) return;
    setNowMs(Date.now());
    const id = setInterval(() => setNowMs(Date.now()), 10_000);
    return () => clearInterval(id);
  }, [hasRunningTasks]);

  useEffect(() => {
    if (openMasterNonce > 0) {
      setActiveBookmark({ kind: 'master' });
    }
  }, [openMasterNonce]);

  useEffect(() => {
    if (dockState === 'expanded' && masterChatOpen) {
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
    effectiveMasters.find((m) => m.id === selectedMasterId) || effectiveMasters[0] || null;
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

    const liveStages = mActiveTracks.filter(
      (tr) => tr.status === 'running' || tr.status === 'needs_input'
    );
    const progressTracks = liveStages.length > 0 ? liveStages : mActiveTracks.slice(0, 1);
    const mCurrentStageIds = new Set(progressTracks.map((tr) => tr.id));

    const mProgress =
      progressTracks.length === 0
        ? 0
        : Math.round(
            progressTracks.reduce(
              (sum, tr) => sum + calcTrackProgress(tasks.filter((t) => t.trackId === tr.id)),
              0
            ) / progressTracks.length
          );
    const mIsWorking =
      mTasks.some((t) => t.status === 'running') || m.status === 'working';
    const mHasAlert =
      mActiveTracks.some((tr) => tr.status === 'needs_input') ||
      unresolved.some((n) => mTrackIds.has(n.trackId));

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

  const selectedScope = getMasterScope(selectedMaster);
  const activeTracks = selectedScope.mActiveTracks;
  const supersededTracks = selectedScope.mSupersededTracks;
  const overallProgress = selectedScope.mProgress;

  // Sort parallel Master threads cleanly: Needs You (alert) > Working > Idle
  const orderedMasters = [...effectiveMasters].sort((a, b) => {
    const sa = getMasterScope(a);
    const sb = getMasterScope(b);
    if (sa.mHasAlert !== sb.mHasAlert) return sa.mHasAlert ? -1 : 1;
    if (sa.mIsWorking !== sb.mIsWorking) return sa.mIsWorking ? -1 : 1;
    return 0;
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
  });

  const isTucked = dockState === 'collapsed';
  const showPopover = dockState === 'expanded' && effectiveBookmark !== null;

  const selectMaster = (masterId: string, openPanel = true) => {
    setSelectedMasterId(masterId);
    setShowHistoryStages(false);
    onSelectTrack(null);
    if (openPanel && isTucked) {
      onChangeDockState('peek');
    }
  };

  const shortMasterBadge = (name: string) => {
    const clean = name.replace(/\s*Agent\s*/i, '').trim();
    if (/claude/i.test(clean)) return 'Claude';
    if (/codex/i.test(clean)) return 'Codex';
    return clean.slice(0, 6) || '主控';
  };

  const openBookmark = (target: BookmarkTarget) => {
    if (target?.kind !== 'master') {
      onSelectTrack(null);
    }
    if (
      dockState === 'expanded' &&
      effectiveBookmark &&
      target &&
      effectiveBookmark.kind === target.kind &&
      (target.kind !== 'agent' ||
        (effectiveBookmark.kind === 'agent' && effectiveBookmark.agentId === target.agentId))
    ) {
      setActiveBookmark(null);
      onSelectTrack(null);
      onChangeDockState('peek');
      return;
    }
    setActiveBookmark(target);
    onChangeDockState('expanded');
  };

  const closePopover = () => {
    setActiveBookmark(null);
    onSelectTrack(null);
    onChangeDockState('peek');
  };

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

  const handleSendChat = async (e?: React.FormEvent) => {
    e?.preventDefault();
    const text = chatInput.trim();
    if (!text || submitting) return;
    setChatInput('');
    setSubmitting(true);
    try {
      await onMasterChat({
        message: text,
        ...(currentPrimaryTrack ? { trackId: currentPrimaryTrack.id } : {}),
      });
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

  const selectedTrack = selectedTrackId
    ? tracks.find((t) => t.id === selectedTrackId) || null
    : null;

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
    <div className={`bookmark-dock-root ${dockSide} ${showPopover ? 'has-popover' : ''}`}>
      {/* State 3: Compact Floating Popover beside the Bookmark Stack */}
      {showPopover && effectiveBookmark?.kind === 'master' && (
        <div className="master-popover-stack">
          <section className="bookmark-popover plan-card">
            {/* Popover A: Master Atlas -> Opens the Plan List */}
            {!selectedTrack && (
            <>
              <div className="popover-header">
                <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                  <div className="agent-avatar" style={{ background: 'var(--ink-master)' }}>
                    <Crown size={11} />
                  </div>
                  <div>
                    <strong style={{ fontSize: 13 }}>
                      {master?.name || 'Atlas'} · 工程计划列表
                    </strong>
                    <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                      {activeTracks.length} 条生效中 · {supersededTracks.length} 条已作废
                    </div>
                  </div>
                </div>
                <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                  <button
                    className="btn"
                    style={{ padding: '4px 9px', fontSize: 11.5 }}
                    onClick={onToggleMasterChat}
                  >
                    <MessageSquare size={12} />
                    {masterChatOpen ? '收纳对话' : `与 ${master?.name || 'Atlas'} 对话`}
                    {unresolved.length > 0 && (
                      <span className="badge-attention">{unresolved.length}</span>
                    )}
                  </button>
                  <button className="btn btn-ghost" style={{ padding: 4 }} onClick={closePopover}>
                    <X size={14} />
                  </button>
                </div>
              </div>

              <div className="popover-body">
                <div className="dock-compact-list">
                  {activeTracks.map((track) => {
                    const tTasks = tasks.filter(
                      (t) => t.trackId === track.id && t.status !== 'cancelled'
                    );
                    const doneCount = tTasks.filter((t) => t.status === 'done').length;
                    const pct = calcTrackProgress(tTasks);
                    return (
                      <button
                        key={track.id}
                        className={`dock-compact-row status-${track.status}`}
                        onClick={() => {
                          setDetailTab('plan');
                          onSelectTrack(track.id);
                        }}
                      >
                        <div className="dock-compact-top">
                          <div className="dock-item-title-wrap">
                            <span className="version-pill">
                              {track.code} v{track.version}
                            </span>
                            <span className={`status-pill pill-${track.status}`}>
                              {TRACK_STATUS_LABEL[track.status]}
                            </span>
                            <span className="dock-item-title">{track.title}</span>
                          </div>
                          <span className="dock-step-badge">
                            {doneCount}/{tTasks.length} · {pct}%
                          </span>
                        </div>
                        <div className="dock-item-progress">
                          <div
                            className={`dock-item-progress-fill st-${track.status}`}
                            style={{ width: `${pct}%` }}
                          />
                        </div>
                      </button>
                    );
                  })}
                </div>

                {supersededTracks.length > 0 && (
                  <div className="dock-superseded-mini">
                    <button
                      className="dock-superseded-toggle"
                      onClick={() => setShowSupersededList((v) => !v)}
                    >
                      {showSupersededList ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
                      <span>已作废旧条线 ({supersededTracks.length})</span>
                    </button>
                    {showSupersededList && (
                      <div className="dock-superseded-list">
                        {supersededTracks.map((old) => (
                          <div
                            key={old.id}
                            className="dock-item superseded"
                            onClick={() => {
                              setDetailTab('lineage');
                              onSelectTrack(old.id);
                            }}
                          >
                            <div className="dock-item-top">
                              <span className="dock-item-title superseded-strike">
                                {old.code} v{old.version} · {old.title}
                              </span>
                              <button
                                className="btn"
                                style={{ padding: '2px 7px', fontSize: 10.5 }}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  onRestoreTrack(old.id);
                                }}
                              >
                                <RotateCcw size={10} /> 恢复
                              </button>
                            </div>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
                )}
              </div>
            </>
          )}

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
                    onClick={() => onSelectTrack(null)}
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

          {/* Stacked Chat Window directly underneath Atlas Plan Window */}
          {masterChatOpen && (
            <section className="bookmark-popover master-chat-subcard">
              <div className="popover-header" style={{ padding: '8px 12px' }}>
                <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                  <MessageSquare size={13} color="var(--accent-blue)" />
                  <strong style={{ fontSize: 12.5 }}>
                    与 {master?.name || '主控'} 对话
                  </strong>
                  {activeThreadSession && (
                    <span
                      className="dock-sync-pill"
                      title={`已精准绑定会话 ${activeThreadSession.sessionId}${activeThreadSession.cwd ? ` (${activeThreadSession.cwd})` : ''}（仅同步结论）`}
                    >
                      <span
                        className={`dot ${
                          activeThreadSession.status === 'idle' ? 'idle' : 'working'
                        }`}
                      />
                      同步 {activeThreadSession.provider === 'claude' ? 'Claude' : activeThreadSession.provider} · {activeThreadSession.sessionId.slice(0, 6)}
                    </span>
                  )}
                  <span className="model-chip">{master?.model}</span>
                </div>
                <div style={{ display: 'flex', alignItems: 'center', gap: 5 }}>
                  <button
                    className="btn btn-glass-tinted"
                    style={{ padding: '3px 9px', fontSize: 11 }}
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
                  <button
                    className="btn btn-ghost"
                    style={{ padding: 3 }}
                    onClick={onToggleMasterChat}
                    title="收起对话窗口"
                  >
                    <X size={13} />
                  </button>
                </div>
              </div>

              <div className="popover-chat-list" style={{ padding: '10px 12px' }}>
                {scopedMasterMessages.length === 0 ? (
                  <div style={{ fontSize: 11.5, color: 'var(--text-muted)', padding: '12px 4px', textAlign: 'center' }}>
                    此主线暂无对话记录，直接输入即可精准发送给 {master?.name || '当前主控'}。
                  </div>
                ) : scopedMasterMessages.map((msg) => (
                  <div key={msg.id} className={`chat-bubble ${msg.role}`}>
                    <div className="chat-meta">
                      <span>{msg.role === 'master' ? `${master?.name || 'Atlas'}（主控）` : '你'}</span>
                      <span>
                        {new Date(msg.timestamp).toLocaleTimeString([], {
                          hour: '2-digit',
                          minute: '2-digit',
                        })}
                      </span>
                    </div>
                    <div className="chat-text">{msg.content}</div>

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
                <div ref={chatEndRef} />
              </div>

              <form className="dock-chat-composer" onSubmit={handleSendChat}>
                <div className="composer-input-row">
                  <input
                    className="input"
                    placeholder={`跟 ${master?.name || 'Atlas'} 交流：下发功能、改计划或回复...`}
                    value={chatInput}
                    onChange={(e) => setChatInput(e.target.value)}
                  />
                  <button
                    type="submit"
                    className="btn btn-primary"
                    disabled={submitting || !chatInput.trim()}
                  >
                    <Send size={13} />
                  </button>
                </div>
              </form>
            </section>
          )}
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

      {/* Unified Midnight Dark-Glass Floating Panel (or Tucked 52px Rail) */}
      {isTucked ? (
        <div className="glass-dock-rail">
          <button
            className="dock-rail-icon-btn"
            onClick={() => onChangeDockState('peek')}
            title="展开主控与任务面板"
          >
            <ChevronsUpDown size={14} />
          </button>

          {orderedMasters.map((m) => {
            const scope = getMasterScope(m);
            const isSelected = selectedMaster?.id === m.id;
            const accent = m.avatarColor || '#3b82f6';
            return (
              <button
                key={m.id}
                className={`dock-rail-node master ${isSelected ? 'is-active' : ''} ${
                  scope.mIsWorking ? 'is-working-breathe' : ''
                }`}
                onClick={() => selectMaster(m.id, true)}
                title={`${m.name} (${m.model}) · ${scope.mProgress}% · 点击展开计划`}
              >
                <span
                  className="dock-rail-badge master"
                  style={{
                    background: `linear-gradient(180deg, ${accent} 0%, #1d4ed8 100%)`,
                  }}
                >
                  <Crown size={12} color="#ffffff" />
                </span>
                <span className="dock-rail-master-tag">{shortMasterBadge(m.name)}</span>
                {scope.mIsWorking && <span className="dock-rail-live-dot" />}
                {scope.mHasAlert && <span className="dock-rail-dot" />}
                <span className="dock-rail-bar">
                  <span
                    className="dock-rail-bar-fill blue"
                    style={{ height: `${scope.mProgress}%`, background: accent }}
                  />
                </span>
              </button>
            );
          })}

          <div className="dock-rail-quotas" title="模型额度">
            {modelQuotas.slice(0, 3).map((q, idx) => {
              const hasPct = typeof q.remainingPct === 'number' && Number.isFinite(q.remainingPct);
              const low = hasPct && (q.remainingPct as number) <= 15;
              return (
                <div key={q.model} className="dock-rail-qtrack">
                  <div
                    className={`dock-rail-qfill q-${idx} ${low ? 'is-low' : ''} ${hasPct ? '' : 'is-usage-only'}`}
                    style={{ width: `${hasPct ? Math.max(4, q.remainingPct as number) : 40}%` }}
                  />
                </div>
              );
            })}
          </div>
        </div>
      ) : (
        <aside className="glass-dock-panel">
          {/* Top Utility Strip */}
          <div className="dock-panel-topbar">
            <button
              className="dock-top-icon-btn"
              onClick={() => {
                setActiveBookmark(null);
                onSelectTrack(null);
                onChangeDockState('collapsed');
              }}
              title="收进屏幕边缘"
            >
              <ChevronsDownUp size={14} />
            </button>

            <div className="dock-top-actions">
              {onToggleSkin && (
                <button
                  className={`dock-skin-pill ${uiSkin === 'orca' ? 'is-orca' : ''}`}
                  onClick={onToggleSkin}
                  title={`当前皮肤：${uiSkin === 'orca' ? 'Orca 哑光极简' : 'Midnight 暗夜玻璃'}（点击切换）`}
                >
                  <Palette size={11} />
                  <span>{uiSkin === 'orca' ? 'Orca' : '玻璃'}</span>
                </button>
              )}
              <button
                className="dock-top-icon-btn"
                onClick={() => onEnterFullMode('org')}
                title="全屏工作台（多主线拓扑、总线与路线图谱）"
              >
                <Maximize2 size={13} />
              </button>
              <button
                className="dock-top-icon-btn"
                onClick={onToggleSide}
                title={`切换贴边方向（当前：${dockSide === 'right' ? '右侧' : '左侧'}）`}
              >
                <Pin size={13} />
              </button>
            </div>
          </div>

          {/* Parallel Main-Thread Switcher (Clear Vertical List: Needs You > Running > Idle) */}
          {orderedMasters.length > 1 && (() => {
            const runningCnt = orderedMasters.filter((m) => getMasterScope(m).mIsWorking).length;
            const alertCnt = orderedMasters.filter((m) => getMasterScope(m).mHasAlert).length;
            const clientTagFor = (m: Agent) => {
              const label = `${m.name} ${m.model}`.toLowerCase();
              if (label.includes('antigravity') || label.includes('gemini')) return { text: 'AGY', cls: 'agy' };
              if (label.includes('codex') || label.includes('gpt')) return { text: 'CDX', cls: 'codex' };
              return { text: 'CC', cls: 'claude' };
            };

            return (
              <div className="dock-thread-list-wrap">
                <button
                  className="dock-thread-list-head"
                  onClick={() => setShowThreadList((v) => !v)}
                  title="展开或折叠并行主线切换列表"
                >
                  <span className="dock-thread-list-title">
                    <span>并行主线</span>
                    <span className="dock-thread-count-pill">{orderedMasters.length}</span>
                    {alertCnt > 0 && (
                      <span className="dock-thread-stat-pill is-alert">{alertCnt} 需拍板</span>
                    )}
                    {runningCnt > 0 && (
                      <span className="dock-thread-stat-pill is-running">{runningCnt} 运行中</span>
                    )}
                  </span>
                  {showThreadList ? (
                    <ChevronUp size={12} className="dock-chevron-muted" />
                  ) : (
                    <ChevronDown size={12} className="dock-chevron-muted" />
                  )}
                </button>

                {showThreadList && (
                  <div className="dock-thread-rows">
                    {orderedMasters.map((m) => {
                      const scope = getMasterScope(m);
                      const active = selectedMaster?.id === m.id;
                      const activeBranches = scope.mSubs.filter((s) => s.lifecycle !== 'closed').length;
                      const primaryTrack =
                        scope.mActiveTracks.find((tr) => tr.status === 'needs_input' || tr.status === 'running') ||
                        scope.mActiveTracks[0];
                      const doneTasks = scope.mTasks.filter((t) => t.status === 'done').length;
                      const totalTasks = scope.mTasks.length;
                      const allDone = totalTasks > 0 && doneTasks === totalTasks && !scope.mIsWorking;
                      const client = clientTagFor(m);
                      const rowTitle = primaryTrack?.title || m.name;

                      return (
                        <button
                          key={m.id}
                          className={`dock-thread-row ${active ? 'is-active' : ''} ${
                            scope.mHasAlert ? 'is-alert' : scope.mIsWorking ? 'is-running' : allDone ? 'is-done' : ''
                          }`}
                          onClick={() => selectMaster(m.id, false)}
                          title={`${m.name} (${compactModelLabel(m.model)}) · ${rowTitle} · ${doneTasks}/${totalTasks} (${scope.mProgress}%)`}
                        >
                          <span className="dock-thread-row-left">
                            {scope.mHasAlert ? (
                              <span className="dock-thread-status-dot is-alert" />
                            ) : scope.mIsWorking ? (
                              <span className="dock-thread-status-dot is-running" />
                            ) : allDone ? (
                              <span className="dock-thread-status-dot is-done" />
                            ) : (
                              <span className="dock-thread-status-dot is-idle" />
                            )}
                            <span className={`dock-thread-client-tag is-${client.cls}`}>
                              {client.text}
                            </span>
                            <span className="dock-thread-row-title">{rowTitle}</span>
                          </span>
                          <span className="dock-thread-row-right">
                            {activeBranches > 0 && (
                              <span className="dock-thread-branch-badge">+{activeBranches}</span>
                            )}
                            <span className="dock-thread-row-meta">
                              {totalTasks > 0 ? `${doneTasks}/${totalTasks}` : `${scope.mProgress}%`}
                            </span>
                          </span>
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>
            );
          })()}

          {/* Hero Selected Master Agent Card */}
          {master && (
            <button
              className={`dock-master-hero ${
                effectiveBookmark?.kind === 'master' ? 'is-selected' : ''
              } ${selectedScope.mIsWorking ? 'is-working-breathe' : ''}`}
              onClick={() => openBookmark({ kind: 'master' })}
              title={`${master.name} · ${master.model} · 点开查看计划详情与对话`}
            >
              <div className="dock-master-top">
                <div className="dock-master-left">
                  <span className="dock-master-icon">
                    <Crown size={16} color="#ffffff" />
                  </span>
                  <div className="dock-master-titles">
                    <span className="dock-master-name">
                      {master.name}
                      <span className="dock-master-sub">{compactModelLabel(master.model)}</span>
                      {selectedScope.mIsWorking && <span className="dock-live-pulse-dot" />}
                      {selectedScope.mHasAlert && <span className="dock-master-dot" />}
                    </span>
                  </div>
                </div>
                <div className="dock-master-right">
                  <span className="dock-master-pct">{overallProgress}%</span>
                  <ChevronRight size={14} className="dock-chevron-muted" />
                </div>
              </div>
              <div className="dock-master-progress-track">
                <div
                  className={`dock-master-progress-fill ${
                    selectedScope.mIsWorking ? 'is-working-breathe' : ''
                  }`}
                  style={{ width: `${overallProgress}%` }}
                />
              </div>
            </button>
          )}

          {/* Auto-Dropdown Plan & Dynamic Sub-Agents */}
          <div className="dock-tree-scroll">
            {selectedScope.mActiveTracks.length === 0 ? (
              <div className="dock-empty-plan">
                {master?.name || '主控'} 暂无进行中计划，等待通过 MCP 同步。
              </div>
            ) : (() => {
              const liveOrPending = selectedScope.mActiveTracks.filter(
                (tr) =>
                  tr.status === 'running' ||
                  tr.status === 'needs_input' ||
                  tr.status === 'pending'
              );
              const primaryStages =
                liveOrPending.length > 0
                  ? liveOrPending
                  : selectedScope.mActiveTracks.slice(0, 1);
              const primaryIds = new Set(primaryStages.map((tr) => tr.id));
              const historyStages = selectedScope.mActiveTracks.filter(
                (tr) => !primaryIds.has(tr.id)
              );

              const renderTaskLeaf = (task: Task, stepIdx: number) => {
                const assignee = agentsById.get(task.assignedAgentId);
                const isSubTask = assignee && assignee.role === 'sub';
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
                    : `${task.progress}%${elapsed ? ` · ${elapsed}` : ''}${
                        task.liveEtaSeconds ? ` · 余${formatShortSec(task.liveEtaSeconds)}` : ''
                      }`;
                const statusLabel =
                  task.status === 'done'
                    ? '已完成'
                    : task.status === 'running'
                    ? runningPill
                    : task.status === 'blocked'
                    ? '需拍板'
                    : '待执行';

                return (
                  <button
                    key={task.id}
                    className={`dock-task-leaf is-${task.status} ${
                      task.status === 'running' ? 'is-working-breathe' : ''
                    }`}
                    onClick={() => {
                      setActiveBookmark({ kind: 'master' });
                      setDetailTab('plan');
                      onSelectTrack(task.trackId);
                      onChangeDockState('expanded');
                    }}
                    title={`${stepIdx + 1}. ${task.title}${assignee ? ` · ${assignee.name}` : ''} (${task.progress}%)${task.outputSummary ? ` · ${task.outputSummary}` : ''}`}
                  >
                    <span className="dock-task-left">
                      <span className={`dock-task-glyph is-${task.status}`}>
                        {task.status === 'done' ? <Check size={9} strokeWidth={3} /> : null}
                      </span>
                      <span className="dock-task-step-num">{stepIdx + 1}.</span>
                      <span className="dock-task-title">{task.title}</span>
                    </span>
                    <span style={{ display: 'inline-flex', alignItems: 'center', gap: 5, flexShrink: 0 }}>
                      {isSubTask && (
                        <span className="dock-task-assignee-tag">{assignee.name}</span>
                      )}
                      <span className={`dock-task-pill is-${task.status}`}>
                        {statusLabel}
                      </span>
                    </span>
                  </button>
                );
              };

              const renderStageCard = (tr: Track, isHistory: boolean) => {
                const stageTasks = tasks
                  .filter((t) => t.trackId === tr.id && t.status !== 'cancelled')
                  .sort((a, b) => (a.order || 0) - (b.order || 0));
                const stageDone = stageTasks.filter((t) => t.status === 'done').length;
                const isRework =
                  !isHistory &&
                  historyStages.length > 0 &&
                  (tr.status === 'running' || tr.status === 'needs_input');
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
                        {isRework && (
                          <span className="dock-stage-badge is-rework">返修</span>
                        )}
                        {!isRework && !isHistory && tr.status === 'running' && (
                          <span className="dock-stage-badge is-running">进行中</span>
                        )}
                        {isHistory && (
                          <span className="dock-stage-badge is-done">已完成</span>
                        )}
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
            })()}

            {/* Dynamic Sub-Agents: ONLY show active/invoked/re-opened sub-agents for this Master/task */}
            {(() => {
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
                                      memberTasks.map((task) => {
                                        const elapsed =
                                          task.status === 'running'
                                            ? formatElapsedShort(
                                                task.startedAt || task.updatedAt || task.createdAt,
                                                nowMs
                                              )
                                            : '';
                                        const runningPill =
                                          task.watchState === 'exited'
                                            ? '已结束'
                                            : task.liveUnits
                                            ? `${task.liveUnits.done}/${task.liveUnits.total}${
                                                task.liveEtaSeconds
                                                  ? ` · 余${formatShortSec(task.liveEtaSeconds)}`
                                                  : ''
                                              }`
                                            : `${task.progress}%${elapsed ? ` · ${elapsed}` : ''}${
                                                task.liveEtaSeconds
                                                  ? ` · 余${formatShortSec(task.liveEtaSeconds)}`
                                                  : ''
                                              }`;
                                        const statusLabel =
                                          task.status === 'done'
                                            ? '已完成'
                                            : task.status === 'running'
                                            ? runningPill
                                            : task.status === 'blocked'
                                            ? '需拍板'
                                            : '待执行';

                                        return (
                                          <button
                                            key={task.id}
                                            className={`dock-task-leaf is-${task.status} ${
                                              task.status === 'running' ? 'is-working-breathe' : ''
                                            }`}
                                            onClick={() => {
                                              setActiveBookmark({ kind: 'master' });
                                              setDetailTab('plan');
                                              onSelectTrack(task.trackId);
                                              onChangeDockState('expanded');
                                            }}
                                            title={`${task.title} (${task.progress}%)`}
                                          >
                                            <span className="dock-task-left">
                                              <span className={`dock-task-glyph is-${task.status}`}>
                                                {task.status === 'done' ? (
                                                  <Check size={9} strokeWidth={3} />
                                                ) : null}
                                              </span>
                                              <span className="dock-task-title">{task.title}</span>
                                            </span>
                                            <span className={`dock-task-pill is-${task.status}`}>
                                              {statusLabel}
                                            </span>
                                          </button>
                                        );
                                      })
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

          {/* Model Quota Footer */}
          {modelQuotas.length > 0 && (() => {
            const vendorQuotas = groupQuotasByVendor(modelQuotas);
            const hasLiveTelemetry = modelQuotas.some((q) => q.source?.endsWith('-live'));

            return (
              <div className="dock-quota-footer">
                <div className="dock-quota-head">
                  <span>{hasLiveTelemetry ? '厂商额度 · 实测' : '厂商额度'}</span>
                  <div className="dock-quota-head-actions">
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
                    <button
                      className="dock-quota-info-btn"
                      onClick={() => setShowAllQuotas((v) => !v)}
                      title={showAllQuotas ? '收起全部厂商' : '展开全部厂商，查看各模型及过去 1 小时用量'}
                    >
                      <Info size={13} />
                    </button>
                  </div>
                </div>

                {quotaBalanceEnabled && (() => {
                  const best = [...modelQuotas].sort((a, b) => {
                    const ha = typeof a.remainingPct === 'number' ? a.remainingPct : 60;
                    const hb = typeof b.remainingPct === 'number' ? b.remainingPct : 60;
                    return hb - ha;
                  })[0];
                  return best ? (
                    <div className="dock-balance-hint">
                      自动平衡已开启 · 优先 Sub-Agent：{compactModelLabel(best.model)} · 省 Token 分级
                    </div>
                  ) : null;
                })()}

                <div className="dock-quota-rows">
                  {vendorQuotas.map((g) => {
                    const q = g.head;
                    const hasProviderPct =
                      typeof q.remainingPct === 'number' && Number.isFinite(q.remainingPct);
                    const isLowQuota = hasProviderPct && (q.remainingPct as number) <= 15;
                    const isWarnQuota = hasProviderPct && !isLowQuota && (q.remainingPct as number) <= 35;
                    const vendorTone =
                      g.vendor === 'OpenAI' ? 'blue' : g.vendor === 'Google' ? 'green' : g.vendor === 'Anthropic' ? 'purple' : 'amber';
                    const tone = isLowQuota ? 'rose' : isWarnQuota ? 'amber' : vendorTone;
                    const hourK = Math.round(g.usageLastHourTokens / 1000);
                    const shortReset = (q.resetLabel || '')
                      .replace(/后重置$/, '')
                      .replace(/^5h 已重置$/, '已重置');
                    const isOpen = showAllQuotas || openVendors.has(g.vendor);
                    const formatTokens = (n: number) =>
                      n >= 1_000_000 ? `${(n / 1_000_000).toFixed(1)}M` : `${Math.round(n / 1000)}K`;

                    return (
                      <div
                        key={g.vendor}
                        className="dock-quota-item-wrap"
                        title={`${g.vendor} (${q.provider}): ${q.remainingLabel} · 过去1h ${hourK}K tok / ${g.usageLastHourCalls}次 · ${q.resetLabel}`}
                      >
                        <button
                          type="button"
                          className={`dock-quota-row dock-quota-vendor-btn ${hasProviderPct ? 'has-reset' : 'is-usage-only'}`}
                          aria-expanded={isOpen}
                          onClick={() =>
                            setOpenVendors((prev) => {
                              const next = new Set(prev);
                              if (next.has(g.vendor)) next.delete(g.vendor);
                              else next.add(g.vendor);
                              return next;
                            })
                          }
                        >
                          <span className="dock-quota-name">
                            {g.vendor === 'OpenAI' ? (
                              <Cpu size={12} className="q-ico blue" />
                            ) : (
                              <Sparkles size={12} className={`q-ico ${vendorTone}`} />
                            )}
                            <span>{g.vendor}</span>
                            <ChevronRight size={11} className={`dock-quota-chevron ${isOpen ? 'is-open' : ''}`} />
                          </span>
                          {hasProviderPct ? (
                            <>
                              <div className="dock-quota-bar-track">
                                <div
                                  className={`dock-quota-bar-fill ${tone}`}
                                  style={{ width: `${Math.max(2, q.remainingPct as number)}%` }}
                                />
                              </div>
                              <span className={`dock-quota-pct ${isLowQuota ? 'is-low' : ''}`}>
                                {q.remainingPct}%
                                {shortReset && shortReset !== '5h 滚动窗口' && (
                                  <span className="dock-quota-reset-tag">{shortReset}</span>
                                )}
                              </span>
                            </>
                          ) : (
                            <span className="dock-quota-usage-pill" title="该厂商本机没有官方剩余百分比，显示 5h 实测用量">
                              {q.remainingLabel}
                            </span>
                          )}
                        </button>
                        {isOpen && (
                          <div className="dock-quota-models">
                            <div className="dock-quota-1h">
                              {q.remainingLabel} · 1h {hourK}K tok · {g.usageLastHourCalls}次 · {q.resetLabel}
                            </div>
                            {g.rows.flatMap((row) =>
                              row.mergedModels?.length
                                ? row.mergedModels.map((m) => (
                                    <div key={m.model} className="dock-quota-model-line">
                                      <span>{compactModelLabel(m.model)}</span>
                                      <span>5h 已用 {formatTokens(m.tokens5h)}</span>
                                    </div>
                                  ))
                                : [
                                    <div key={row.model} className="dock-quota-model-line">
                                      <span>{compactModelLabel(row.model)}</span>
                                      <span>
                                        {typeof row.remainingPct === 'number' ? `余 ${row.remainingPct}%` : row.remainingLabel}
                                        {' · '}1h {Math.round((row.usageLastHourTokens || 0) / 1000)}K
                                      </span>
                                    </div>,
                                  ]
                            )}
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              </div>
            );
          })()}
        </aside>
      )}
    </div>
  );
}
