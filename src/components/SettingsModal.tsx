import { useState } from 'react';
import { RotateCcw, X } from 'lucide-react';
import type { LLMConfig } from '../types';
import { tr } from '../i18n';

interface SettingsModalProps {
  open: boolean;
  config: LLMConfig;
  onClose: () => void;
  onSave: (cfg: LLMConfig) => Promise<void>;
  onResetWorkspace: () => Promise<void>;
}

export function SettingsModal({
  open,
  config,
  onClose,
  onSave,
  onResetWorkspace,
}: SettingsModalProps) {
  const [draft, setDraft] = useState<LLMConfig>(config);
  const [saving, setSaving] = useState(false);

  if (!open) return null;

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setSaving(true);
    try {
      await onSave(draft);
      onClose();
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="overlay center" onClick={onClose}>
      <form className="modal" style={{ width: 'min(520px, 95vw)' }} onClick={(e) => e.stopPropagation()} onSubmit={handleSubmit}>
        <div className="panel-header">
          <div>
            <div style={{ fontWeight: 700, fontSize: 15 }}>{tr('模型配置与工作区管理', 'Models & workspace')}</div>
            <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              {tr('默认使用内置模拟编排器即可零门槛体验；也可接入 OpenAI 兼容接口让主控真实拆解任务', 'Works out of the box with the built-in simulated planner, or connect an OpenAI-compatible API so the lead agent really splits up tasks')}
            </div>
          </div>
          <button type="button" className="btn btn-ghost" onClick={onClose}>
            <X size={16} />
          </button>
        </div>

        <div className="panel-body">
          <label style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 13, cursor: 'pointer' }}>
            <input
              type="checkbox"
              checked={draft.enabled}
              onChange={(e) => setDraft({ ...draft, enabled: e.target.checked })}
            />
            {tr('启用真实大模型拆解「主控出新功能」（失败时自动回退本地规划器）', 'Use a real model to plan new features (falls back to the local planner on failure)')}
          </label>

          <div className="form-field">
            <label className="form-label">API Base URL</label>
            <input
              className="input"
              value={draft.baseUrl}
              onChange={(e) => setDraft({ ...draft, baseUrl: e.target.value })}
              placeholder="https://api.openai.com/v1"
            />
          </div>

          <div className="form-field">
            <label className="form-label">API Key</label>
            <input
              className="input"
              type="password"
              value={draft.apiKey}
              onChange={(e) => setDraft({ ...draft, apiKey: e.target.value })}
              placeholder="sk-..."
            />
          </div>

          <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr 1fr', gap: 8 }}>
            <div className="form-field">
              <label className="form-label">{tr('旗舰推理模型', 'Flagship model')}</label>
              <input
                className="input"
                value={draft.models.flagship}
                onChange={(e) =>
                  setDraft({ ...draft, models: { ...draft.models, flagship: e.target.value } })
                }
              />
            </div>
            <div className="form-field">
              <label className="form-label">{tr('均衡主力模型', 'Balanced model')}</label>
              <input
                className="input"
                value={draft.models.balanced}
                onChange={(e) =>
                  setDraft({ ...draft, models: { ...draft.models, balanced: e.target.value } })
                }
              />
            </div>
            <div className="form-field">
              <label className="form-label">{tr('轻量高速模型', 'Fast model')}</label>
              <input
                className="input"
                value={draft.models.fast}
                onChange={(e) =>
                  setDraft({ ...draft, models: { ...draft.models, fast: e.target.value } })
                }
              />
            </div>
          </div>

          <div
            style={{
              marginTop: 6,
              paddingTop: 12,
              borderTop: '1px solid var(--border)',
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'center',
            }}
          >
            <span style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              {tr('重置为初始示例工程数据（星辰工单协作平台 2.0）', 'Reset to the sample project data')}
            </span>
            <button
              type="button"
              className="btn btn-amber"
              onClick={async () => {
                await onResetWorkspace();
                onClose();
              }}
            >
              <RotateCcw size={13} />
              {tr('重置示例数据', 'Reset sample data')}
            </button>
          </div>
        </div>

        <div className="panel-footer">
          <button type="button" className="btn" onClick={onClose}>
            {tr('取消', 'Cancel')}
          </button>
          <button type="submit" className="btn btn-primary" disabled={saving}>
            {saving ? tr('保存中...', 'Saving…') : tr('保存配置', 'Save')}
          </button>
        </div>
      </form>
    </div>
  );
}
