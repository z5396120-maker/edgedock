import { useState } from 'react';
import { AlertTriangle, CheckCircle2, GitBranch, RotateCcw, X } from 'lucide-react';
import {
  TRACK_STATUS_LABEL,
  type Agent,
  type RevisionEvent,
  type Task,
  type Track,
} from '../types';
import { tr } from '../i18n';

interface TrackDetailDrawerProps {
  track: Track | null;
  initialTab: 'tasks' | 'lineage' | 'logs';
  allTracks: Track[];
  allTasks: Task[];
  agents: Agent[];
  revisions: RevisionEvent[];
  onClose: () => void;
  onSelectTrack: (trackId: string) => void;
  onRespond: (
    trackId: string,
    payload: { action: 'reply' | 'approve' | 'reject'; message?: string; selectedOption?: string }
  ) => Promise<void>;
  onOpenFork: (trackId: string) => void;
  onRestoreTrack: (trackId: string) => Promise<void>;
}

export function TrackDetailDrawer({
  track,
  initialTab,
  allTracks,
  allTasks,
  agents,
  revisions,
  onClose,
  onSelectTrack,
  onRespond,
  onOpenFork,
  onRestoreTrack,
}: TrackDetailDrawerProps) {
  const [tab, setTab] = useState<'tasks' | 'lineage' | 'logs'>(initialTab);
  const [selectedOption, setSelectedOption] = useState('');
  const [replyText, setReplyText] = useState('');
  const [submitting, setSubmitting] = useState(false);

  if (!track) return null;

  const agentsById = new Map(agents.map((a) => [a.id, a]));
  const trackTasks = allTasks
    .filter((t) => t.trackId === track.id)
    .sort((a, b) => a.order - b.order);

  const lineageTracks = allTracks
    .filter((t) => t.lineageId === track.lineageId)
    .sort((a, b) => a.version - b.version);

  const lineageRevisions = revisions.filter((r) =>
    lineageTracks.some((lt) => lt.id === r.newTrackId || lt.id === r.oldTrackId)
  );

  const handleAction = async (action: 'reply' | 'approve' | 'reject') => {
    setSubmitting(true);
    try {
      await onRespond(track.id, {
        action,
        selectedOption: selectedOption || undefined,
        message: replyText || undefined,
      });
      setReplyText('');
      setSelectedOption('');
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="overlay" onClick={onClose}>
      <div className="drawer" onClick={(e) => e.stopPropagation()}>
        <div className="panel-header">
          <div>
            <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
              <span className="version-pill">
                {track.code} · v{track.version}
              </span>
              <span className={`status-pill pill-${track.status}`}>
                {TRACK_STATUS_LABEL[track.status]}
              </span>
            </div>
            <div style={{ fontWeight: 700, fontSize: 15, marginTop: 4 }}>{track.title}</div>
          </div>
          <button className="btn btn-ghost" onClick={onClose}>
            <X size={16} />
          </button>
        </div>

        <div className="tabs">
          <button
            className={`tab-btn ${tab === 'tasks' ? 'active' : ''}`}
            onClick={() => setTab('tasks')}
          >
            {tr('任务与交互', 'Tasks')} ({trackTasks.length})
          </button>
          <button
            className={`tab-btn ${tab === 'lineage' ? 'active' : ''}`}
            onClick={() => setTab('lineage')}
          >
            {tr('版本演化 & 旧条线', 'Versions')} ({lineageTracks.length})
          </button>
          <button
            className={`tab-btn ${tab === 'logs' ? 'active' : ''}`}
            onClick={() => setTab('logs')}
          >
            {tr('执行日志', 'Logs')} ({track.logs.length})
          </button>
        </div>

        <div className="panel-body">
          {tab === 'tasks' && (
            <>
              <div style={{ fontSize: 12.5, color: 'var(--text-muted)' }}>
                {track.description}
              </div>

              {track.status === 'needs_input' && track.pendingPrompt && (
                <div className="lineage-card" style={{ borderColor: 'rgba(245, 158, 11, 0.55)' }}>
                  <div style={{ display: 'flex', alignItems: 'center', gap: 6, fontWeight: 700 }}>
                    <AlertTriangle size={15} color="var(--amber)" />
                    {track.pendingPrompt.title}
                  </div>
                  <p style={{ margin: '6px 0 10px', fontSize: 12.5, color: 'var(--text-muted)' }}>
                    {track.pendingPrompt.message}
                  </p>
                  {track.pendingPrompt.options && (
                    <div style={{ display: 'flex', flexDirection: 'column', gap: 6, marginBottom: 10 }}>
                      {track.pendingPrompt.options.map((opt) => (
                        <label
                          key={opt}
                          style={{
                            display: 'flex',
                            alignItems: 'center',
                            gap: 8,
                            padding: '7px 9px',
                            borderRadius: 7,
                            border:
                              selectedOption === opt
                                ? '1px solid var(--amber)'
                                : '1px solid var(--border)',
                            background: 'var(--bg)',
                            cursor: 'pointer',
                          }}
                        >
                          <input
                            type="radio"
                            name="decisionOption"
                            checked={selectedOption === opt}
                            onChange={() => setSelectedOption(opt)}
                          />
                          <span style={{ fontSize: 12 }}>{opt}</span>
                        </label>
                      ))}
                    </div>
                  )}
                  <textarea
                    className="textarea"
                    rows={2}
                    placeholder={tr('补充给 Sub-Agent 的指令或备注（可选）...', 'Instructions or notes for the sub-agent (optional)…')}
                    value={replyText}
                    onChange={(e) => setReplyText(e.target.value)}
                  />
                  <div style={{ marginTop: 10, display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
                    <button
                      className="btn"
                      onClick={() => onOpenFork(track.id)}
                    >
                      <GitBranch size={13} />
                      {tr('直接改计划分叉', 'Edit plan and fork')}
                    </button>
                    <button
                      className="btn btn-amber"
                      disabled={submitting}
                      onClick={() => handleAction('reply')}
                    >
                      {tr('确认决策并继续执行', 'Confirm and continue')}
                    </button>
                  </div>
                </div>
              )}

              {track.status === 'review_ready' && track.pendingPrompt && (
                <div className="lineage-card" style={{ borderColor: 'rgba(16, 185, 129, 0.55)' }}>
                  <div style={{ display: 'flex', alignItems: 'center', gap: 6, fontWeight: 700 }}>
                    <CheckCircle2 size={15} color="var(--emerald)" />
                    {track.pendingPrompt.title}
                  </div>
                  <p style={{ margin: '6px 0 10px', fontSize: 12.5, color: 'var(--text-muted)' }}>
                    {track.pendingPrompt.message}
                  </p>
                  <textarea
                    className="textarea"
                    rows={2}
                    placeholder={tr('验收意见或打回修改说明...', 'Review notes or what to change…')}
                    value={replyText}
                    onChange={(e) => setReplyText(e.target.value)}
                  />
                  <div style={{ marginTop: 10, display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
                    <button
                      className="btn"
                      disabled={submitting}
                      onClick={() => handleAction('reject')}
                    >
                      {tr('打回修改', 'Request changes')}
                    </button>
                    <button
                      className="btn btn-emerald"
                      disabled={submitting}
                      onClick={() => handleAction('approve')}
                    >
                      {tr('验收通过', 'Approve')}
                    </button>
                  </div>
                </div>
              )}

              <div className="tasks-list">
                {trackTasks.map((task) => {
                  const agent = agentsById.get(task.assignedAgentId);
                  return (
                    <div key={task.id} className="task-row">
                      <span className="task-index">#{task.order}</span>
                      <div>
                        <div className="task-title">{task.title}</div>
                        <div className="task-detail">{task.outputSummary || task.detail}</div>
                      </div>
                      <div className="task-meta">
                        <span style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                          {task.progress}%
                        </span>
                        {agent && (
                          <span className="assignee-chip">
                            {agent.name} · {agent.model}
                          </span>
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>
            </>
          )}

          {tab === 'lineage' && (
            <>
              <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
                {tr('同一条线每次修改都会保留旧版本为只读快照，可随时切换查看旧条线的子任务与日志，或一键恢复。', 'Each edit keeps the old version as a read-only snapshot. Switch to it any time to see its steps and logs, or restore it.')}
              </div>
              {lineageTracks.map((lt) => {
                const isCurrent = lt.id === track.id;
                return (
                  <div
                    key={lt.id}
                    className={`lineage-card ${lt.status === 'superseded' ? 'superseded' : ''}`}
                    style={isCurrent ? { borderColor: 'var(--primary)' } : undefined}
                  >
                    <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}>
                      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                        <span className="version-pill">v{lt.version}</span>
                        <span style={{ fontWeight: 600 }}>{lt.title}</span>
                        <span className={`status-pill pill-${lt.status}`}>
                          {TRACK_STATUS_LABEL[lt.status]}
                        </span>
                      </div>
                      <div style={{ display: 'flex', gap: 6 }}>
                        {!isCurrent && (
                          <button
                            className="btn"
                            style={{ padding: '3px 8px' }}
                            onClick={() => onSelectTrack(lt.id)}
                          >
                            {tr('查看此版本', 'View version')}
                          </button>
                        )}
                        {lt.status === 'superseded' && (
                          <button
                            className="btn btn-amber"
                            style={{ padding: '3px 8px' }}
                            onClick={() => onRestoreTrack(lt.id)}
                          >
                            <RotateCcw size={12} />
                            {tr('恢复此旧条线', 'Restore')}
                          </button>
                        )}
                      </div>
                    </div>
                    {lt.changeReason && (
                      <div style={{ fontSize: 12, color: 'var(--text-muted)', marginTop: 6 }}>
                        {tr('变更原因：', 'Reason: ')}{lt.changeReason}
                      </div>
                    )}
                  </div>
                );
              })}

              {lineageRevisions.length > 0 && (
                <>
                  <div className="sidebar-title" style={{ marginTop: 6 }}>
                    {tr('分叉 Diff 明细', 'Fork diff')}
                  </div>
                  {lineageRevisions.map((rev) => (
                    <div key={rev.id} className="lineage-card">
                      <div style={{ fontWeight: 600, fontSize: 12.5 }}>
                        v{rev.oldVersion} → v{rev.newVersion} · {rev.actor}
                      </div>
                      <div style={{ fontSize: 12, color: 'var(--text-muted)', marginTop: 4 }}>
                        {rev.reason}
                      </div>
                      <div className="diff-grid">
                        {rev.addedTasks.map((t) => (
                          <div key={`a-${t}`} className="diff-add">
                            + {tr('新增：', 'Added: ')}{t}
                          </div>
                        ))}
                        {rev.removedTasks.map((t) => (
                          <div key={`r-${t}`} className="diff-del">
                            - {tr('移除：', 'Removed: ')}{t}
                          </div>
                        ))}
                        {rev.keptTasks.map((t) => (
                          <div key={`k-${t}`} className="diff-keep">
                            = {tr('保留：', 'Kept: ')}{t}
                          </div>
                        ))}
                      </div>
                    </div>
                  ))}
                </>
              )}
            </>
          )}

          {tab === 'logs' && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              {track.logs
                .slice()
                .reverse()
                .map((log) => {
                  const agent = agentsById.get(log.agentId);
                  return (
                    <div key={log.id} className="log-item">
                      <div className="log-meta">
                        <span>
                          {agent ? `${agent.name} (${agent.model})` : tr('系统', 'System')} · {log.type}
                        </span>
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
          {track.status === 'superseded' ? (
            <button className="btn btn-amber" onClick={() => onRestoreTrack(track.id)}>
              <RotateCcw size={13} />
              {tr('从该旧条线恢复为新版本', 'Restore as a new version')}
            </button>
          ) : (
            <button className="btn btn-primary" onClick={() => onOpenFork(track.id)}>
              <GitBranch size={13} />
              {tr('修改计划并分叉新条线', 'Edit plan and fork')}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
