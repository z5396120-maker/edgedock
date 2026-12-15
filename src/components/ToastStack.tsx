import { AlertTriangle, CheckCircle2, GitBranch, X } from 'lucide-react';
import type { NotificationItem } from '../types';
import { tr } from '../i18n';

interface ToastStackProps {
  toasts: NotificationItem[];
  placement?: 'bottom-left' | 'bottom-right';
  onDismiss: (id: string) => void;
  onOpenTrack: (trackId: string) => void;
}

export function ToastStack({
  toasts,
  placement = 'bottom-left',
  onDismiss,
  onOpenTrack,
}: ToastStackProps) {
  const visible = toasts.slice(0, 1);
  const extraCount = Math.max(0, toasts.length - 1);
  if (visible.length === 0) return null;

  return (
    <div className={`toast-stack ${placement}`}>
      {visible.map((item) => (
        <div key={item.id} className={`toast-pill ${item.kind}`}>
          <span className="toast-pill-icon">
            {item.kind === 'needs_input' && <AlertTriangle size={14} color="var(--amber)" />}
            {item.kind === 'review_ready' && <CheckCircle2 size={14} color="var(--emerald)" />}
            {item.kind === 'plan_forked' && <GitBranch size={14} color="var(--text-muted)" />}
          </span>
          <span className="toast-pill-text" title={`${item.title} · ${item.message}`}>
            <strong>{item.title}</strong>
            <span className="toast-pill-sub"> · {item.message}</span>
          </span>
          {extraCount > 0 && <span className="badge-count">+{extraCount}</span>}
          <button
            className="btn btn-glass-tinted"
            style={{ padding: '3px 9px', fontSize: 11, flexShrink: 0 }}
            onClick={() => {
              onOpenTrack(item.trackId);
              onDismiss(item.id);
            }}
          >
            {tr('去处理', 'Open')}
          </button>
          <button
            className="btn-ghost"
            style={{ border: 'none', padding: 3, flexShrink: 0 }}
            onClick={() => onDismiss(item.id)}
            aria-label={tr('关闭提醒', 'Dismiss')}
          >
            <X size={13} />
          </button>
        </div>
      ))}
    </div>
  );
}
