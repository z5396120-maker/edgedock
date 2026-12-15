import { AlertTriangle, CheckCircle2, X } from 'lucide-react';
import type { Agent, NotificationItem, Track } from '../types';
import { tr } from '../i18n';

interface ActionInboxDrawerProps {
  open: boolean;
  notifications: NotificationItem[];
  tracks: Track[];
  agents: Agent[];
  onClose: () => void;
  onOpenTrack: (trackId: string) => void;
}

export function ActionInboxDrawer({
  open,
  notifications,
  tracks,
  agents,
  onClose,
  onOpenTrack,
}: ActionInboxDrawerProps) {
  if (!open) return null;

  const pending = notifications.filter((n) => !n.resolved);
  const resolved = notifications.filter((n) => n.resolved).slice(0, 10);
  const agentsById = new Map(agents.map((a) => [a.id, a]));
  const tracksById = new Map(tracks.map((t) => [t.id, t]));

  return (
    <div className="overlay" onClick={onClose}>
      <div className="drawer" onClick={(e) => e.stopPropagation()}>
        <div className="panel-header">
          <div>
            <div style={{ fontWeight: 700, fontSize: 15 }}>{tr('待处理反馈收件箱', 'Inbox')}</div>
            <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              {tr('所有需要人工拍板或验收的任务条线都会汇总在这里', 'Everything waiting on your decision or review shows up here')}
            </div>
          </div>
          <button className="btn btn-ghost" onClick={onClose}>
            <X size={16} />
          </button>
        </div>

        <div className="panel-body">
          <div className="sidebar-title">{tr('待你处理', 'Waiting on you')} ({pending.length})</div>
          {pending.length === 0 ? (
            <div style={{ color: 'var(--text-muted)', fontSize: 12, padding: '12px 0' }}>
              {tr('当前没有卡住或待验收的任务，所有 Agent 正在自主推进中。', 'Nothing is blocked or waiting for review. All agents are working on their own.')}
            </div>
          ) : (
            pending.map((item) => {
              const agent = agentsById.get(item.agentId);
              const track = tracksById.get(item.trackId);
              return (
                <div
                  key={item.id}
                  className="lineage-card"
                  style={{
                    borderColor:
                      item.kind === 'needs_input'
                        ? 'rgba(245, 158, 11, 0.5)'
                        : 'rgba(16, 185, 129, 0.5)',
                  }}
                >
                  <div style={{ display: 'flex', alignItems: 'center', gap: 6, fontWeight: 600 }}>
                    {item.kind === 'needs_input' ? (
                      <AlertTriangle size={14} color="var(--amber)" />
                    ) : (
                      <CheckCircle2 size={14} color="var(--emerald)" />
                    )}
                    <span>{item.title}</span>
                  </div>
                  <div style={{ fontSize: 12, color: 'var(--text-muted)', marginTop: 5 }}>
                    {item.message}
                  </div>
                  <div
                    style={{
                      marginTop: 9,
                      display: 'flex',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      fontSize: 11,
                      color: 'var(--text-dim)',
                    }}
                  >
                    <span>
                      {tr('发起者：', 'From: ')}{agent?.name || 'Agent'} · {agent?.model || ''}
                      {track ? ` · ${track.code} v${track.version}` : ''}
                    </span>
                    <button
                      className="btn btn-primary"
                      style={{ padding: '4px 10px' }}
                      onClick={() => {
                        onOpenTrack(item.trackId);
                        onClose();
                      }}
                    >
                      {tr('立即处理', 'Open')}
                    </button>
                  </div>
                </div>
              );
            })
          )}

          {resolved.length > 0 && (
            <>
              <div className="sidebar-title" style={{ marginTop: 10 }}>
                {tr('近期已处理', 'Recently handled')} ({resolved.length})
              </div>
              {resolved.map((item) => (
                <div key={item.id} className="log-item" style={{ opacity: 0.7 }}>
                  <div style={{ fontWeight: 600 }}>{item.title}</div>
                  <div style={{ color: 'var(--text-muted)', marginTop: 2 }}>{item.message}</div>
                </div>
              ))}
            </>
          )}
        </div>
      </div>
    </div>
  );
}
