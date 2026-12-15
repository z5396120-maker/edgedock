import { Bell, Download, GitBranch, Palette, PanelRight } from 'lucide-react';
import { api } from '../api';
import type { UiSkin } from '../types';
import type { ViewMode } from './AgentRoster';
import { tr } from '../i18n';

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
  org: tr('多主线拓扑与跨端总线', 'Sessions & cross-app bus'),
  graph: tr('路线图谱 · 详细计划与进度', 'Roadmap · plan and progress'),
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
          {tr(`${totalTracks} 条主线 · ${supersededCount} 条已作废`, `${totalTracks} tracks · ${supersededCount} superseded`)}
        </span>
      </div>

      <div className="header-right">
        {activeView === 'graph' && (
          <button
            className={`toggle-chip ${showSuperseded ? 'active' : ''}`}
            onClick={onToggleSuperseded}
            title={tr('显示或隐藏已作废的历史分支条线', 'Show or hide superseded branches')}
          >
            <GitBranch size={13} />
            {tr('作废分支', 'Superseded')} ({supersededCount})
          </button>
        )}

        <a
          className="btn"
          href={api.exportMarkdownUrl}
          download="edgedock-roadmap.md"
          title={tr('导出当前工程路线图为 Markdown', 'Export the roadmap as Markdown')}
        >
          <Download size={13} />
          {tr('导出 MD', 'Export MD')}
        </a>

        <button className="btn" onClick={onOpenInbox}>
          <Bell size={13} />
          {tr('待处理', 'Inbox')}
          {unreadInboxCount > 0 && (
            <span className="badge-attention">{unreadInboxCount}</span>
          )}
        </button>

        <button
          className="btn"
          onClick={onToggleSkin}
          title={tr('切换界面皮肤（Midnight 玻璃 ↔ Orca 哑光极简）', 'Switch theme (Midnight glass ↔ Orca matte)')}
        >
          <Palette size={13} />
          {uiSkin === 'orca' ? tr('皮肤 · Orca', 'Theme · Orca') : tr('皮肤 · 玻璃', 'Theme · Glass')}
        </button>

        <button
          className="btn"
          onClick={onEnterDockMode}
          title={tr('收进屏幕侧面为极简书签浮窗', 'Tuck into a slim rail at the screen edge')}
        >
          <PanelRight size={13} />
          {tr('侧边模式', 'Side rail')}
        </button>
      </div>
    </header>
  );
}
