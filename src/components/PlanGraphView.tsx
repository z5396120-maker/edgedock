import {
  AlertTriangle,
  Check,
  CheckCircle2,
  Crown,
  GitBranch,
  History,
  RotateCcw,
} from 'lucide-react';
import {
  AGENT_STATUS_LABEL,
  TIER_LABEL,
  TRACK_STATUS_LABEL,
  type Agent,
  type Department,
  type Epic,
  type Milestone,
  type Task,
  type Track,
} from '../types';
import { ProgressRing } from './ProgressRing';
import { tr } from '../i18n';

interface PlanGraphViewProps {
  milestones: Milestone[];
  epics: Epic[];
  tracks: Track[];
  tasks: Task[];
  agents: Agent[];
  departments: Department[];
  showSuperseded: boolean;
  selectedAgentId: string | null;
  onClearAgentFilter: () => void;
  onToggleSuperseded: () => void;
  onOpenTrack: (trackId: string, tab?: 'tasks' | 'lineage' | 'logs') => void;
  onOpenFork: (trackId: string) => void;
  onRestoreTrack: (trackId: string) => void;
}

function trackProgress(tasks: Task[]): number {
  const active = tasks.filter((t) => t.status !== 'cancelled');
  if (active.length === 0) return 0;
  const sum = active.reduce((acc, t) => acc + t.progress, 0);
  return Math.round(sum / active.length);
}

function ringColorForStatus(status: Track['status']): string {
  if (status === 'done' || status === 'review_ready') return 'var(--emerald-accent)';
  if (status === 'needs_input') return 'var(--amber-accent)';
  if (status === 'superseded') return 'var(--text-dim)';
  return 'var(--primary)';
}

export function PlanGraphView({
  milestones,
  epics,
  tracks,
  tasks,
  agents,
  departments,
  showSuperseded,
  selectedAgentId,
  onClearAgentFilter,
  onToggleSuperseded,
  onOpenTrack,
  onOpenFork,
  onRestoreTrack,
}: PlanGraphViewProps) {
  const agentsById = new Map(agents.map((a) => [a.id, a]));
  const deptsById = new Map(departments.map((d) => [d.id, d]));
  const master = agents.find((a) => a.role === 'master') || agents[0];
  const selectedAgent = selectedAgentId ? agentsById.get(selectedAgentId) : undefined;

  const activeTracks = tracks.filter((t) => t.status !== 'superseded');
  const activeTrackIds = new Set(activeTracks.map((t) => t.id));
  const activeSubTasks = tasks.filter(
    (t) => activeTrackIds.has(t.trackId) && t.status !== 'cancelled'
  );
  const doneSubTasks = activeSubTasks.filter((t) => t.status === 'done').length;
  const attentionCount = activeTracks.filter(
    (t) => t.status === 'needs_input' || t.status === 'review_ready'
  ).length;
  const supersededTotal = tracks.filter((t) => t.status === 'superseded').length;
  const overallPct =
    activeTracks.length === 0
      ? 0
      : Math.round(
          activeTracks.reduce(
            (sum, tr) => sum + trackProgress(tasks.filter((t) => t.trackId === tr.id)),
            0
          ) / activeTracks.length
        );

  return (
    <main className="main-canvas graph-canvas">
      <div className="graph-inner">
        {selectedAgent && (
          <div className="filter-banner">
            <span>
              {tr('已高亮筛选：', 'Highlighting: ')}<strong>{selectedAgent.name}</strong>{tr('（', ' (')}{selectedAgent.title} ·{' '}
              {selectedAgent.model}{tr('）', ')')}
            </span>
            <button className="btn" onClick={onClearAgentFilter}>
              {tr('清除筛选', 'Clear filter')}
            </button>
          </div>
        )}

        {/* Executive Overview & Progress Hub */}
        {master && (
          <div className="master-hub">
            <div className="master-hub-left">
              <div className="master-hub-avatar" style={{ background: 'var(--ink-master)' }}>
                <Crown size={15} />
              </div>
              <div>
                <div className="master-hub-title">
                  <span>{master.name}</span>
                  <span className="solid-badge dark">{tr('总控统筹', 'Lead')}</span>
                  <span className="model-chip">{master.model}</span>
                  <span className={`tier-pill tier-${master.tier}`}>
                    {TIER_LABEL[master.tier]}
                  </span>
                </div>
                <div className="master-hub-sub">
                  {AGENT_STATUS_LABEL[master.status]} · {tr('详细计划总览、版本分叉与全局进度', 'Plan overview, forks and overall progress')}
                </div>
              </div>
            </div>

            <div className="master-hub-stats">
              <div className="hub-progress-box">
                <ProgressRing progress={overallPct} size={30} strokeWidth={3} />
                <div>
                  <strong style={{ fontSize: 15 }}>{overallPct}%</strong>
                  <div style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>{tr('总进度', 'Overall')}</div>
                </div>
              </div>
              <div className="hub-stat">
                <strong>
                  {milestones.length} / {epics.length}
                </strong>
                <span>{tr('大标题 / 大计划', 'Milestones / epics')}</span>
              </div>
              <div className="hub-stat">
                <strong>
                  {doneSubTasks} / {activeSubTasks.length}
                </strong>
                <span>{tr('已完成小计划', 'Steps done')}</span>
              </div>
              <div className="hub-stat">
                <strong style={{ color: attentionCount > 0 ? 'var(--amber)' : undefined }}>
                  {attentionCount}
                </strong>
                <span>{tr('待拍板 / 验收', 'To decide / review')}</span>
              </div>
              <div className="hub-stat">
                <strong>{supersededTotal}</strong>
                <span>{tr('已作废旧线', 'Superseded')}</span>
              </div>
            </div>
          </div>
        )}

        {/* Milestones & Graphical Epic Swimlanes */}
        {milestones
          .slice()
          .sort((a, b) => a.order - b.order)
          .map((ms) => {
            const msEpics = epics
              .filter((e) => e.milestoneId === ms.id)
              .sort((a, b) => a.order - b.order);
            const msEpicIds = new Set(msEpics.map((e) => e.id));
            const activeMsTracks = tracks.filter(
              (t) => msEpicIds.has(t.epicId) && t.status !== 'superseded'
            );
            const msProgress =
              activeMsTracks.length === 0
                ? 0
                : Math.round(
                    activeMsTracks.reduce(
                      (sum, tr) =>
                        sum + trackProgress(tasks.filter((t) => t.trackId === tr.id)),
                      0
                    ) / activeMsTracks.length
                  );

            return (
              <section key={ms.id} className="graph-milestone">
                <div className="graph-ms-header">
                  <div className="graph-ms-title-wrap">
                    <span className="code-badge">{ms.code}</span>
                    <h2 className="graph-ms-title">{ms.title}</h2>
                    <span className="graph-ms-summary">{ms.summary}</span>
                  </div>
                  <div className="graph-ms-progress">
                    <div className="progress-track" style={{ width: 72, height: 4 }}>
                      <div className="progress-fill" style={{ width: `${msProgress}%` }} />
                    </div>
                    <span>{msProgress}%</span>
                  </div>
                </div>

                <div className="graph-lanes">
                  {msEpics.map((epic) => {
                    const owner = agentsById.get(epic.ownerAgentId);
                    const allEpicTracks = tracks
                      .filter((t) => t.epicId === epic.id)
                      .sort((a, b) => a.version - b.version);
                    const epicActiveTracks = allEpicTracks.filter(
                      (t) => t.status !== 'superseded'
                    );
                    const supersededTracks = allEpicTracks.filter(
                      (t) => t.status === 'superseded'
                    );
                    const primaryTrack = epicActiveTracks[0] || allEpicTracks[0];
                    const epicPct = primaryTrack
                      ? trackProgress(tasks.filter((t) => t.trackId === primaryTrack.id))
                      : 0;
                    const primaryTasks = primaryTrack
                      ? tasks
                          .filter((t) => t.trackId === primaryTrack.id)
                          .sort((a, b) => a.order - b.order)
                      : [];

                    return (
                      <div key={epic.id} className="graph-lane">
                        {/* Col 1: Epic Node */}
                        <div className="graph-col-epic">
                          <div className="graph-node epic-node">
                            <div className="node-top-row">
                              <span className="code-badge">{epic.code}</span>
                              <span className="epic-pct-label">{epicPct}%</span>
                            </div>
                            <div className="node-title">{epic.title}</div>
                            <div className="node-sub">{epic.goal}</div>
                            <div className="progress-track" style={{ width: '100%', height: 3.5, marginTop: 10 }}>
                              <div className="progress-fill" style={{ width: `${epicPct}%` }} />
                            </div>
                            {owner && (
                              <div className="node-footer-meta">
                                <span
                                  className="dot"
                                  style={{ background: owner.avatarColor }}
                                />
                                <span>{owner.name}</span>
                                <span className="model-chip">{owner.model}</span>
                              </div>
                            )}
                          </div>
                        </div>

                        {/* SVG Connector 1: Epic -> Track(s) */}
                        <div className="graph-connector" aria-hidden="true">
                          <svg viewBox="0 0 48 120" preserveAspectRatio="none">
                            <path
                              d="M 0 36 C 24 36, 24 36, 48 36"
                              fill="none"
                              stroke="rgba(148, 163, 184, 0.35)"
                              strokeWidth="1.5"
                            />
                            {showSuperseded && supersededTracks.length > 0 && (
                              <>
                                <path
                                  d="M 0 36 C 24 36, 20 92, 48 92"
                                  fill="none"
                                  stroke="rgba(148, 163, 184, 0.24)"
                                  strokeWidth="1.5"
                                  strokeDasharray="4 4"
                                />
                                <circle
                                  cx="22"
                                  cy="64"
                                  r="3"
                                  fill="#0d1322"
                                  stroke="rgba(148, 163, 184, 0.45)"
                                  strokeWidth="1.5"
                                />
                              </>
                            )}
                          </svg>
                        </div>

                        {/* Col 2: Track & Superseded Branch Nodes */}
                        <div className="graph-col-tracks">
                          {epicActiveTracks.map((track) => {
                            const tTasks = tasks
                              .filter((t) => t.trackId === track.id)
                              .sort((a, b) => a.order - b.order);
                            const pct = trackProgress(tTasks);

                            return (
                              <div
                                key={track.id}
                                className={`graph-node track-node status-${track.status}`}
                                onClick={() => onOpenTrack(track.id, 'tasks')}
                              >
                                <div className="node-top-row">
                                  <div className="node-badges">
                                    <span className="version-pill">
                                      {track.code} · v{track.version}
                                    </span>
                                    <span className={`status-pill pill-${track.status}`}>
                                      {TRACK_STATUS_LABEL[track.status]}
                                    </span>
                                    {supersededTracks.length > 0 && (
                                      <button
                                        className="lineage-link-pill"
                                        onClick={(e) => {
                                          e.stopPropagation();
                                          onOpenTrack(track.id, 'lineage');
                                        }}
                                        title={tr('查看被替代的旧条线与变更原因', 'See replaced tracks and why they changed')}
                                      >
                                        <History size={10} />
                                        {tr(`替代 ${supersededTracks.length} 条旧线`, `Replaces ${supersededTracks.length}`)}
                                      </button>
                                    )}
                                  </div>
                                </div>

                                <div className="node-title">{track.title}</div>
                                <div className="node-sub">{track.description}</div>

                                {track.changeReason && (
                                  <div className="graph-reason-note">
                                    {tr('变更：', 'Change: ')}{track.changeReason}
                                  </div>
                                )}

                                <div className="track-linear-progress">
                                  <div className="track-linear-meta">
                                    <span>
                                      {tTasks.filter((t) => t.status === 'done').length}/{tTasks.length}{tr(' 步', ' steps')}
                                    </span>
                                    <span>{pct}%</span>
                                  </div>
                                  <div className="progress-track" style={{ width: '100%', height: 4 }}>
                                    <div
                                      className="progress-fill"
                                      style={{ width: `${pct}%`, background: ringColorForStatus(track.status) }}
                                    />
                                  </div>
                                </div>

                                {track.status === 'needs_input' && (
                                  <div className="graph-action-strip needs_input">
                                    <AlertTriangle size={12} color="var(--amber)" />
                                    <span>{tr('需你拍板 · 点击处理', 'Needs your call · click to open')}</span>
                                  </div>
                                )}

                                {track.status === 'review_ready' && (
                                  <div className="graph-action-strip review_ready">
                                    <CheckCircle2 size={12} color="var(--emerald)" />
                                    <span>{tr('已完成 · 点击验收', 'Done · click to review')}</span>
                                  </div>
                                )}

                                <div className="node-hover-actions">
                                  <button
                                    className="btn btn-glass-tinted"
                                    style={{ padding: '3px 9px', fontSize: 11 }}
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      onOpenFork(track.id);
                                    }}
                                  >
                                    <GitBranch size={11} />
                                    {tr('分叉改计划', 'Fork plan')}
                                  </button>
                                </div>
                              </div>
                            );
                          })}

                          {showSuperseded &&
                            supersededTracks.map((old) => (
                              <div
                                key={old.id}
                                className="graph-node track-node superseded-node"
                                onClick={() => onOpenTrack(old.id, 'lineage')}
                              >
                                <div className="node-top-row">
                                  <div className="node-badges">
                                    <span className="version-pill">
                                      {old.code} · v{old.version}
                                    </span>
                                    <span className="status-pill pill-superseded">{tr('已作废', 'Superseded')}</span>
                                  </div>
                                  <button
                                    className="btn"
                                    style={{ padding: '2px 7px', fontSize: 11 }}
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      onRestoreTrack(old.id);
                                    }}
                                  >
                                    <RotateCcw size={11} />
                                    {tr('恢复', 'Restore')}
                                  </button>
                                </div>
                                <div className="node-title superseded-strike">{old.title}</div>
                                <div className="node-sub">{tr('点击查看历史冻结进度与日志', 'Click to see its frozen progress and logs')}</div>
                              </div>
                            ))}

                          {!showSuperseded && supersededTracks.length > 0 && (
                            <button
                              className="superseded-stub-btn"
                              onClick={onToggleSuperseded}
                            >
                              <GitBranch size={11} />
                              {tr(`有 ${supersededTracks.length} 条已作废分支（点击展开对比）`, `${supersededTracks.length} superseded branches (click to compare)`)}
                            </button>
                          )}
                        </div>

                        {/* SVG Connector 2: Track -> Task Step Nodes */}
                        <div className="graph-connector" aria-hidden="true">
                          <svg viewBox="0 0 48 160" preserveAspectRatio="none">
                            {primaryTasks.map((_, idx) => {
                              const count = Math.max(primaryTasks.length, 1);
                              const y = Math.round(((idx + 0.5) / count) * 160);
                              return (
                                <path
                                  key={idx}
                                  d={`M 0 42 C 22 42, 24 ${y}, 48 ${y}`}
                                  fill="none"
                                  stroke="rgba(148, 163, 184, 0.35)"
                                  strokeWidth="1.4"
                                />
                              );
                            })}
                          </svg>
                        </div>

                        {/* Col 3: Sub-Task Detailed Execution Nodes */}
                        <div className="graph-col-tasks">
                          {primaryTasks.map((task) => {
                            const assignee = agentsById.get(task.assignedAgentId);
                            const dept = assignee?.departmentId
                              ? deptsById.get(assignee.departmentId)
                              : undefined;
                            const isMatch =
                              !selectedAgentId || task.assignedAgentId === selectedAgentId;
                            return (
                              <div
                                key={task.id}
                                className={`graph-node task-node ${
                                  selectedAgentId
                                    ? isMatch
                                      ? 'highlighted'
                                      : 'dimmed'
                                    : ''
                                }`}
                                onClick={() =>
                                  primaryTrack && onOpenTrack(primaryTrack.id, 'tasks')
                                }
                              >
                                <div className="task-node-top">
                                  <span className={`task-status-circle st-${task.status}`}>
                                    {task.status === 'done' ? (
                                      <Check size={10} />
                                    ) : task.status === 'blocked' ? (
                                      '!'
                                    ) : (
                                      task.order
                                    )}
                                  </span>
                                  <span className="task-node-title">{task.title}</span>
                                  <span className="task-node-pct">{task.progress}%</span>
                                </div>
                                <div className="task-node-detail">
                                  {task.outputSummary || task.detail}
                                </div>
                                <div
                                  className="progress-track"
                                  style={{ width: '100%', height: 5, marginTop: 6 }}
                                >
                                  <div
                                    className={`progress-fill ${task.status}`}
                                    style={{ width: `${task.progress}%` }}
                                  />
                                </div>
                                {assignee && (
                                  <div className="task-node-agent">
                                    <span
                                      className="dot"
                                      style={{ background: assignee.avatarColor }}
                                    />
                                    <span>{assignee.name}</span>
                                    {dept && (
                                      <span
                                        className="quiet-dept-tag"
                                        style={{ background: `${dept.color}16`, color: dept.color }}
                                      >
                                        {dept.name.slice(0, 2)}
                                      </span>
                                    )}
                                    <span className="model-chip">{assignee.model}</span>
                                  </div>
                                )}
                              </div>
                            );
                          })}
                        </div>
                      </div>
                    );
                  })}
                </div>
              </section>
            );
          })}
      </div>
    </main>
  );
}
