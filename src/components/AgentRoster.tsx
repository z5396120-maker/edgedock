import {
  Building2,
  Crown,
  GitFork,
  Settings,
  Sparkles,
} from 'lucide-react';
import { AGENT_STATUS_LABEL, TIER_LABEL, type Agent } from '../types';
import { tr } from '../i18n';

export type ViewMode = 'org' | 'graph';

interface AgentRosterProps {
  projectName: string;
  activeView: ViewMode;
  onChangeView: (view: ViewMode) => void;
  agents: Agent[];
  selectedAgentId: string | null;
  onSelectAgent: (agentId: string | null) => void;
  onOpenSettings: () => void;
}

export function AgentRoster({
  projectName,
  activeView,
  onChangeView,
  agents,
  selectedAgentId,
  onSelectAgent,
  onOpenSettings,
}: AgentRosterProps) {
  const masterAgents = agents.filter((a) => a.role === 'master');
  const subAgents = agents.filter((a) => a.role === 'sub');

  const navItems: Array<{ id: ViewMode; label: string; icon: typeof GitFork }> = [
    { id: 'org', label: tr('组织架构', 'Organization'), icon: Building2 },
    { id: 'graph', label: tr('路线图谱', 'Roadmap'), icon: GitFork },
  ];

  const renderAgentRow = (agent: Agent) => {
    const isSelected = selectedAgentId === agent.id;
    return (
      <button
        key={agent.id}
        className={`rail-agent-row ${isSelected ? 'selected' : ''}`}
        onClick={() => onSelectAgent(isSelected ? null : agent.id)}
        title={`${agent.name} · ${agent.title} · ${agent.model} (${AGENT_STATUS_LABEL[agent.status]})`}
      >
        <div className="rail-agent-main">
          <div
            className="agent-avatar"
            style={
              agent.role === 'master'
                ? { background: 'var(--ink-master)', color: '#ffffff' }
                : { background: `${agent.avatarColor}1c`, color: agent.avatarColor }
            }
          >
            {agent.role === 'master' ? <Crown size={12} /> : agent.name.slice(0, 1)}
          </div>
          <div className="rail-agent-info">
            <div className="rail-agent-name-row">
              <span className="agent-name">{agent.name}</span>
              <span className="agent-role-title">{agent.title}</span>
            </div>
            <div className="rail-agent-model-row">
              <span className="model-chip">{agent.model}</span>
              <span className={`tier-pill tier-${agent.tier}`}>{TIER_LABEL[agent.tier]}</span>
            </div>
          </div>
        </div>
        <span className={`dot ${agent.status}`} title={AGENT_STATUS_LABEL[agent.status]} />
      </button>
    );
  };

  return (
    <aside className="sidebar-rail">
      <div className="rail-brand">
        <div className="brand-icon">
          <Sparkles size={13} />
        </div>
        <div style={{ minWidth: 0 }}>
          <div className="rail-brand-name">EdgeDock</div>
          <div className="rail-project-name" title={projectName}>
            {projectName}
          </div>
        </div>
      </div>

      <nav className="rail-nav">
        <div className="sidebar-title" style={{ padding: '0 8px', marginBottom: 4 }}>
          {tr('视图', 'Views')}
        </div>
        {navItems.map((item) => {
          const Icon = item.icon;
          return (
            <button
              key={item.id}
              className={`rail-nav-item ${activeView === item.id ? 'active' : ''}`}
              onClick={() => onChangeView(item.id)}
            >
              <span className="rail-nav-left">
                <Icon size={14} />
                <span>{item.label}</span>
              </span>
            </button>
          );
        })}
      </nav>

      <div className="rail-roster">
        <div className="sidebar-section-header" style={{ padding: '0 4px' }}>
          <span className="sidebar-title">{tr('实时成员', 'Live agents')} · {agents.length}</span>
        </div>

        <div className="rail-agent-list">
          {masterAgents.map(renderAgentRow)}
          {subAgents.map(renderAgentRow)}
        </div>
      </div>

      <div className="rail-footer">
        <button className="rail-nav-item" onClick={onOpenSettings}>
          <span className="rail-nav-left">
            <Settings size={14} />
            <span>{tr('模型配置与重置', 'Models & reset')}</span>
          </span>
        </button>
      </div>
    </aside>
  );
}
