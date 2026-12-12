import { Bell, Download, GitBranch, Palette, PanelRight } from 'lucide-react';
import { api } from '../api';
import type { UiSkin } from '../types';
import type { ViewMode } from './AgentRoster';

interface HeaderBarProps {
  activeView: ViewMode;
  uiSkin: UiSkin;
  onToggleSkin: () => void;
  totalTracks: number;
  supersededCount: number;
  showSuperseded: boolean;
  onToggleSuperseded: () => void;
  unreadInboxCount: number;
  onOpenInbox: () => void;
  onEnterDockMode: () => void;
}

const VIEW_TITLES: Record<ViewMode, string> = {
  org: '多主线拓扑与跨端总线',
  graph: '路线图谱 · 详细计划与进度',
};

export function HeaderBar({
  activeView,
  uiSkin,
  onToggleSkin,
  totalTracks,
  supersededCount,
  showSuperseded,
  onToggleSuperseded,
  unreadInboxCount,
  onOpenInbox,
  onEnterDockMode,
}: HeaderBarProps) {
  return (
    <header className="header-bar">
      <div className="header-left">
        <span className="header-view-title">{VIEW_TITLES[activeView]}</span>
        <span className="header-stats">
          {totalTracks} 条主线 · {supersededCount} 条已作废
        </span>
      </div>

      <div className="header-right">
        {activeView === 'graph' && (
          <button
            className={`toggle-chip ${showSuperseded ? 'active' : ''}`}
            onClick={onToggleSuperseded}
            title="显示或隐藏已作废的历史分支条线"
          >
            <GitBranch size={13} />
            作废分支 ({supersededCount})
          </button>
        )}

        <a
          className="btn"
          href={api.exportMarkdownUrl}
          download="vibeplan-roadmap.md"
          title="导出当前工程路线图为 Markdown"
        >
          <Download size={13} />
          导出 MD
        </a>

        <button className="btn" onClick={onOpenInbox}>
          <Bell size={13} />
          待处理
          {unreadInboxCount > 0 && (
            <span className="badge-attention">{unreadInboxCount}</span>
          )}
        </button>

        <button
          className="btn"
          onClick={onToggleSkin}
          title="切换界面皮肤（Midnight 玻璃 ↔ Orca 哑光极简）"
        >
          <Palette size={13} />
          {uiSkin === 'orca' ? '皮肤 · Orca' : '皮肤 · 玻璃'}
        </button>

        <button
          className="btn"
          onClick={onEnterDockMode}
          title="收进屏幕侧面为极简书签浮窗"
        >
          <PanelRight size={13} />
          侧边模式
        </button>
      </div>
    </header>
  );
}
