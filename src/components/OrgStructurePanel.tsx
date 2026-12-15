import { useEffect, useState } from 'react';
import {
  ArrowLeftRight,
  ArrowRight,
  Building2,
  Crown,
  Plus,
  Send,
  Trash2,
  X,
} from 'lucide-react';
import {
  AGENT_STATUS_LABEL,
  type Agent,
  type AgentBusMessage,
  type BusPeerCapability,
  type CommChannel,
  type Department,
  type ModelQuota,
  indexQuotasByModel,
} from '../types';
import { api } from '../api';
import { tr } from '../i18n';

interface OrgStructurePanelProps {
  agents: Agent[];
  departments: Department[];
  commChannels: CommChannel[];
  modelQuotas: ModelQuota[];
  agentMessages?: AgentBusMessage[];
  selectedAgentId?: string | null;
  onSendBusMessage?: (payload: {
    from: string;
    to: string;
    content: string;
    kind?: 'chat' | 'handoff' | 'review';
    wake?: boolean;
  }) => Promise<void>;
  onCreateDepartment: (payload: {
    name: string;
    kind: 'execution' | 'review' | 'custom';
    color: string;
    description: string;
  }) => Promise<void>;
  onUpdateAgentOrg: (
    agentId: string,
    payload: { departmentId?: string; reportsToAgentId?: string }
  ) => Promise<void>;
  onCreateChannel: (payload: {
    fromId: string;
    toId: string;
    direction: 'one_way' | 'two_way';
    rule: string;
  }) => Promise<void>;
  onToggleChannel: (channelId: string) => Promise<void>;
  onDeleteChannel: (channelId: string) => Promise<void>;
}

const DEPT_COLORS = ['#10b981', '#f59e0b', '#3b82f6', '#8b5cf6', '#ec4899'];

const DEPT_KIND_LABEL: Record<Department['kind'], string> = {
  execution: tr('办事', 'Execution'),
  review: tr('审查', 'Review'),
  custom: tr('专项', 'Special'),
};

export function OrgStructurePanel({
  agents,
  departments,
  commChannels,
  modelQuotas,
  agentMessages = [],
  selectedAgentId,
  onSendBusMessage,
  onCreateDepartment,
  onUpdateAgentOrg,
  onCreateChannel,
  onToggleChannel,
  onDeleteChannel,
}: OrgStructurePanelProps) {
  const [editingAgentId, setEditingAgentId] = useState<string | null>(null);
  const [showNewDept, setShowNewDept] = useState(false);
  const [deptName, setDeptName] = useState('');
  const [deptKind, setDeptKind] = useState<'execution' | 'review' | 'custom'>('execution');
  const [deptColor, setDeptColor] = useState(DEPT_COLORS[0]);
  const [deptDesc, setDeptDesc] = useState('');

  const [hoveredChannel, setHoveredChannel] = useState<CommChannel | null>(null);
  const [fromId, setFromId] = useState(agents[0]?.id || '');
  const [toId, setToId] = useState(departments[0]?.id || '');
  const [direction, setDirection] = useState<'one_way' | 'two_way'>('one_way');
  const [rule, setRule] = useState('');
  const [busCaps, setBusCaps] = useState<Record<string, BusPeerCapability>>({});
  const [busFrom, setBusFrom] = useState('human');
  const [busTo, setBusTo] = useState('claude');
  const [busContent, setBusContent] = useState('');
  const [busWake, setBusWake] = useState(false);
  const [busSending, setBusSending] = useState(false);

  useEffect(() => {
    api
      .getBusMessages()
      .then((res) => setBusCaps(res.capabilities || {}))
      .catch(() => {});
  }, []);

  const handleBusSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    const text = busContent.trim();
    if (!text || !onSendBusMessage || busSending) return;
    setBusSending(true);
    try {
      await onSendBusMessage({
        from: busFrom,
        to: busTo,
        content: text,
        kind: 'chat',
        wake: busWake,
      });
      setBusContent('');
    } finally {
      setBusSending(false);
    }
  };

  const master = agents.find((a) => a.role === 'master') || agents[0];
  const subAgents = agents.filter((a) => a.role === 'sub');
  const quotaMap = indexQuotasByModel(modelQuotas);
  const editingAgent = editingAgentId
    ? subAgents.find((a) => a.id === editingAgentId) || null
    : null;

  const isHighlightedNode = (id: string) => {
    if (selectedAgentId && selectedAgentId === id) return true;
    if (!hoveredChannel) return false;
    return hoveredChannel.fromId === id || hoveredChannel.toId === id;
  };

  const resolveNodeLabel = (id: string) => {
    const dept = departments.find((d) => d.id === id);
    if (dept) return tr(`${dept.name}（部门）`, `${dept.name} (team)`);
    const ag = agents.find((a) => a.id === id);
    if (ag) return `${ag.name}${ag.role === 'master' ? tr('（主控）', ' (lead)') : ''}`;
    return id;
  };

  const handleAddDept = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!deptName.trim()) return;
    await onCreateDepartment({
      name: deptName.trim(),
      kind: deptKind,
      color: deptColor,
      description: deptDesc.trim(),
    });
    setDeptName('');
    setDeptDesc('');
    setShowNewDept(false);
  };

  const handleAddChannel = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!fromId || !toId || fromId === toId) return;
    await onCreateChannel({
      fromId,
      toId,
      direction,
      rule: rule.trim() || tr('协同汇报与任务流转', 'Report back and hand off tasks'),
    });
    setRule('');
  };

  // Recursive tree renderer for members under a department
  const renderMemberBranch = (member: Agent, deptMembers: Agent[], deptColorVal: string) => {
    const subordinates = deptMembers.filter((m) => m.reportsToAgentId === member.id);
    const quota = quotaMap.get(member.model);
    const isSelected = editingAgentId === member.id;
    const highlighted = isHighlightedNode(member.id);

    return (
      <li key={member.id}>
        <button
          type="button"
          className={`org-person-node ${isSelected ? 'selected' : ''} ${
            highlighted ? 'org-node-highlight' : ''
          }`}
          onClick={() => setEditingAgentId(isSelected ? null : member.id)}
        >
          <div className="org-node-head">
            <div
              className="agent-avatar"
              style={{ background: `${deptColorVal}18`, color: deptColorVal }}
            >
              {member.name.slice(0, 1)}
            </div>
            <div style={{ minWidth: 0, textAlign: 'left' }}>
              <div className="org-node-name">{member.name}</div>
              <div className="org-node-role">{member.title}</div>
            </div>
            <span
              className={`dot ${member.status}`}
              title={AGENT_STATUS_LABEL[member.status]}
              style={{ marginLeft: 'auto' }}
            />
          </div>
          <div className="org-node-meta">
            <span className="model-chip">{member.model}</span>
            {quota && (
              <span className="quota-mini-tag">
                {typeof quota.remainingPct === 'number'
                  ? tr(`余 ${quota.remainingPct}%`, `${quota.remainingPct}% left`)
                  : quota.remainingLabel}
              </span>
            )}
          </div>
        </button>

        {subordinates.length > 0 && (
          <ul>
            {subordinates.map((sub) => renderMemberBranch(sub, deptMembers, deptColorVal))}
          </ul>
        )}
      </li>
    );
  };

  return (
    <main className="main-canvas org-chart-page">
      <div className="org-chart-inner">
        {/* Top Toolbar */}
        <div className="org-toolbar">
          <div>
            <h2 style={{ margin: 0, fontSize: 16 }}>{tr('组织架构图与沟通渠道', 'Org chart & channels')}</h2>
            <div style={{ fontSize: 12, color: 'var(--text-muted)', marginTop: 2 }}>
              {tr('点击任意成员卡片可调整所属部门与直属上级；悬停下方沟通渠道可高亮对应节点流向。', 'Click a member to change its team and manager. Hover a channel below to highlight who talks to whom.')}
            </div>
          </div>
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
            <button
              className="btn"
              onClick={() => setShowNewDept((v) => !v)}
            >
              <Plus size={13} />
              {tr('新建部门', 'New team')}
            </button>
            <span className="org-sync-note">{tr('子 Agent 由主控会话自动同步', 'Sub-agents sync from the lead session')}</span>
          </div>
        </div>

        {/* Inline New Department Form */}
        {showNewDept && (
          <form className="org-inline-form" onSubmit={handleAddDept}>
            <div style={{ display: 'grid', gridTemplateColumns: '1fr 120px 1fr auto', gap: 8, alignItems: 'center' }}>
              <input
                className="input"
                placeholder={tr('部门名称（如：安全审计部）', 'Team name (e.g. Security audit)')}
                value={deptName}
                onChange={(e) => setDeptName(e.target.value)}
                required
              />
              <select
                className="select"
                value={deptKind}
                onChange={(e) => setDeptKind(e.target.value as 'execution' | 'review' | 'custom')}
              >
                <option value="execution">{tr('办事部门', 'Execution')}</option>
                <option value="review">{tr('审查部门', 'Review')}</option>
                <option value="custom">{tr('专项部门', 'Special')}</option>
              </select>
              <input
                className="input"
                placeholder={tr('部门职责说明...', 'What this team does…')}
                value={deptDesc}
                onChange={(e) => setDeptDesc(e.target.value)}
              />
              <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                <div style={{ display: 'flex', gap: 5 }}>
                  {DEPT_COLORS.map((c) => (
                    <button
                      type="button"
                      key={c}
                      onClick={() => setDeptColor(c)}
                      style={{
                        width: 18,
                        height: 18,
                        borderRadius: 999,
                        background: c,
                        border: deptColor === c ? '2px solid var(--primary)' : '2px solid transparent',
                      }}
                    />
                  ))}
                </div>
                <button type="submit" className="btn btn-primary">
                  {tr('创建', 'Create')}
                </button>
                <button type="button" className="btn btn-ghost" onClick={() => setShowNewDept(false)}>
                  <X size={14} />
                </button>
              </div>
            </div>
          </form>
        )}

        {/* Graphical Top-Down Org Tree */}
        <div className="org-chart-canvas">
          <div className="org-tree">
            <ul>
              <li>
                {/* Level 1: Master Agent */}
                {master && (
                  <div
                    className={`org-master-node ${
                      isHighlightedNode(master.id) ? 'org-node-highlight' : ''
                    }`}
                  >
                    <div className="org-node-head">
                      <div className="agent-avatar" style={{ background: 'var(--ink-master)' }}>
                        <Crown size={12} />
                      </div>
                      <div style={{ textAlign: 'left' }}>
                        <div className="org-node-name">
                          {master.name}
                          <span className="solid-badge dark" style={{ marginLeft: 6 }}>
                            {tr('总控', 'Lead')}
                          </span>
                        </div>
                        <div className="org-node-role">{master.title}</div>
                      </div>
                    </div>
                    <div className="org-node-meta">
                      <span className="model-chip">{master.model}</span>
                      <span className="tier-pill tier-flagship">{tr('旗舰统筹', 'Flagship')}</span>
                      {quotaMap.get(master.model) && (
                        <span className="quota-mini-tag">
                          {typeof quotaMap.get(master.model)!.remainingPct === 'number'
                            ? tr(`余 ${quotaMap.get(master.model)!.remainingPct}%`, `${quotaMap.get(master.model)!.remainingPct}% left`)
                            : quotaMap.get(master.model)!.remainingLabel}
                        </span>
                      )}
                    </div>
                  </div>
                )}

                {/* Level 2: Departments */}
                {departments.length === 0 ? (
                  <div
                    style={{
                      marginTop: 14,
                      fontSize: 12,
                      color: 'var(--text-muted)',
                      textAlign: 'center',
                    }}
                  >
                    {tr('当前由主控单独执行，暂无子部门或从属 Agent', 'The lead is working alone. No teams or sub-agents yet.')}
                  </div>
                ) : (
                  <ul>
                    {departments.map((dept) => {
                      const deptMembers = subAgents.filter((a) => a.departmentId === dept.id);
                      const memberIds = new Set(deptMembers.map((m) => m.id));
                      // Top-level leads inside this department (report to Atlas or outside dept)
                      const deptRoots = deptMembers.filter(
                        (m) => !m.reportsToAgentId || !memberIds.has(m.reportsToAgentId)
                      );
                      const deptHighlighted = isHighlightedNode(dept.id);

                      return (
                        <li key={dept.id}>
                          <div
                            className={`org-dept-node ${
                              deptHighlighted ? 'org-node-highlight' : ''
                            }`}
                          >
                            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
                              <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                                <Building2 size={14} color={dept.color} />
                                <strong style={{ fontSize: 13 }}>{dept.name}</strong>
                              </div>
                              <span
                                className="dept-count-pill"
                                style={{ background: `${dept.color}16`, color: dept.color }}
                              >
                                {DEPT_KIND_LABEL[dept.kind]} · {tr(`${deptMembers.length}人`, `${deptMembers.length}`)}
                              </span>
                            </div>
                            {dept.description && (
                              <div className="org-dept-desc">{dept.description}</div>
                            )}
                          </div>

                          {/* Level 3 & 4: Leads -> Subordinates */}
                          {deptRoots.length > 0 && (
                            <ul>
                              {deptRoots.map((rootMember) =>
                                renderMemberBranch(rootMember, deptMembers, dept.color)
                              )}
                            </ul>
                          )}
                        </li>
                      );
                    })}
                  </ul>
                )}
              </li>
            </ul>
          </div>
        </div>

        {/* Selected Agent Quick Reassignment Bar */}
        {editingAgent && (
          <div className="org-inspector-bar">
            <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
              <span className="dot" style={{ background: editingAgent.avatarColor }} />
              <strong>{tr(`调整「${editingAgent.name}」组织关系：`, `Reassign "${editingAgent.name}":`)}</strong>
            </div>
            <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
              <select
                className="select"
                style={{ width: 170, padding: '5px 8px' }}
                value={editingAgent.departmentId || ''}
                onChange={(e) =>
                  onUpdateAgentOrg(editingAgent.id, { departmentId: e.target.value })
                }
              >
                {departments.map((d) => (
                  <option key={d.id} value={d.id}>
                    {tr('所属部门：', 'Team: ')}{d.name}
                  </option>
                ))}
              </select>
              <select
                className="select"
                style={{ width: 190, padding: '5px 8px' }}
                value={editingAgent.reportsToAgentId || master?.id || ''}
                onChange={(e) =>
                  onUpdateAgentOrg(editingAgent.id, { reportsToAgentId: e.target.value })
                }
              >
                {agents
                  .filter((other) => other.id !== editingAgent.id)
                  .map((other) => (
                    <option key={other.id} value={other.id}>
                      {tr('直属上级：', 'Reports to: ')}{other.name}
                    </option>
                  ))}
              </select>
              <button
                className="btn btn-ghost"
                style={{ padding: 4 }}
                onClick={() => setEditingAgentId(null)}
              >
                <X size={14} />
              </button>
            </div>
          </div>
        )}

        {/* Live Three-Agent Bus Panel (Claude <-> Codex <-> Gemini) */}
        <section className="org-channels-panel bus-panel">
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 12, flexWrap: 'wrap', marginBottom: 10 }}>
            <div>
              <strong style={{ fontSize: 13.5 }}>{tr('三方通信总线', 'Cross-app bus')} · Claude ↔ Codex ↔ Gemini</strong>
              <div style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                {tr('三端通过统一 `edgedock_bus` MCP 互通消息；检测到独立 CLI 时支持主动唤醒', 'All three talk through the shared `edgedock_bus` MCP; a standalone CLI can be woken up when found')}
              </div>
            </div>
            <div className="bus-peer-pills">
              {(Object.keys(busCaps).length > 0 ? Object.keys(busCaps) : ['claude', 'codex', 'gemini']).map((peer) => {
                const cap = busCaps[peer];
                return (
                  <span
                    key={peer}
                    className={`bus-peer-pill ${cap?.installed ? 'is-wake' : ''}`}
                    title={cap?.bin ? `Target: ${cap.bin}` : tr('通过 MCP 收件箱互通', 'Talks through the MCP inbox')}
                  >
                    <span className={`dot ${cap?.installed ? 'working' : 'idle'}`} />
                    <strong style={{ textTransform: 'capitalize' }}>{peer}</strong>
                    <span>{cap?.installed ? tr('MCP + 自动唤醒', 'MCP + auto-wake') : tr('MCP 邮箱', 'MCP inbox')}</span>
                  </span>
                );
              })}
            </div>
          </div>

          <div className="bus-feed">
            {agentMessages.length === 0 ? (
              <div style={{ fontSize: 12, color: 'var(--text-dim)', padding: '8px 4px' }}>
                {tr('暂无跨端通信记录；任意一端调用 `edgedock_bus` 或在下方发送即可互通。', 'No cross-app messages yet. Any app can call `edgedock_bus`, or send one below.')}
              </div>
            ) : (
              agentMessages.slice(-12).map((m) => (
                <div key={m.id} className="bus-msg-card">
                  <div className="bus-msg-head">
                    <span className="bus-msg-route">
                      <strong>@{m.from}</strong> → <strong>@{m.to}</strong>
                    </span>
                    <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                      <span className="tier-pill tier-balanced">{m.kind}</span>
                      {m.wakeStatus && m.wakeStatus !== 'none' && (
                        <span className="quota-mini-tag">wake: {m.wakeStatus}</span>
                      )}
                      <span style={{ fontSize: 10.5, color: 'var(--text-dim)' }}>
                        {new Date(m.createdAt).toLocaleTimeString()}
                      </span>
                    </div>
                  </div>
                  <div className="bus-msg-body">{m.content}</div>
                </div>
              ))
            )}
          </div>

          {onSendBusMessage && (
            <form className="bus-composer" onSubmit={handleBusSubmit}>
              <select className="select" value={busFrom} onChange={(e) => setBusFrom(e.target.value)}>
                <option value="human">{tr('我（Human）', 'Me (Human)')}</option>
                {(Object.keys(busCaps).length > 0 ? Object.keys(busCaps) : ['claude', 'codex', 'gemini']).map((peer) => (
                  <option key={peer} value={peer}>
                    @{peer}
                  </option>
                ))}
              </select>
              <span style={{ color: 'var(--text-dim)', fontSize: 12 }}>→</span>
              <select className="select" value={busTo} onChange={(e) => setBusTo(e.target.value)}>
                {(Object.keys(busCaps).length > 0 ? Object.keys(busCaps) : ['claude', 'codex', 'gemini']).map((peer) => (
                  <option key={peer} value={peer}>
                    @{peer}
                  </option>
                ))}
                <option value="all">{tr('@all（广播）', '@all (broadcast)')}</option>
              </select>
              <input
                className="input"
                placeholder={tr('发送跨端协作消息...', 'Message another app…')}
                value={busContent}
                onChange={(e) => setBusContent(e.target.value)}
              />
              <label className="bus-wake-check" title={tr('若目标已安装独立 CLI，立即拉起响应', 'If the target has its CLI installed, start it right away to reply')}>
                <input
                  type="checkbox"
                  checked={busWake}
                  onChange={(e) => setBusWake(e.target.checked)}
                />
                <span>{tr('自动唤醒', 'Auto-wake')}</span>
              </label>
              <button
                type="submit"
                className="btn btn-primary"
                disabled={busSending || !busContent.trim()}
                style={{ whiteSpace: 'nowrap' }}
              >
                <Send size={12} /> {tr('发送', 'Send')}
              </button>
            </form>
          )}
        </section>

        {/* Communication Channels Configuration Strip */}
        <section className="org-channels-panel">
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 12, flexWrap: 'wrap', marginBottom: 12 }}>
            <div>
              <strong style={{ fontSize: 13.5 }}>{tr('Agent 与部门间沟通渠道', 'Channels between agents and teams')} ({commChannels.length})</strong>
              <div style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                {tr('鼠标悬停任意渠道卡片，上方组织架构图将自动高亮对应的通信双方', 'Hover a channel to highlight both ends in the org chart above')}
              </div>
            </div>
          </div>

          <form className="org-channel-add" onSubmit={handleAddChannel}>
            <select
              className="select"
              value={fromId}
              onChange={(e) => setFromId(e.target.value)}
            >
              {agents.map((a) => (
                <option key={a.id} value={a.id}>
                  {a.name}（Agent）
                </option>
              ))}
              {departments.map((d) => (
                <option key={d.id} value={d.id}>
                  {d.name}{tr('（部门）', ' (team)')}
                </option>
              ))}
            </select>
            <select
              className="select"
              value={direction}
              onChange={(e) => setDirection(e.target.value as 'one_way' | 'two_way')}
            >
              <option value="one_way">{tr('单向 →', 'One-way →')}</option>
              <option value="two_way">{tr('双向 ↔', 'Two-way ↔')}</option>
            </select>
            <select
              className="select"
              value={toId}
              onChange={(e) => setToId(e.target.value)}
            >
              {departments.map((d) => (
                <option key={d.id} value={d.id}>
                  {d.name}{tr('（部门）', ' (team)')}
                </option>
              ))}
              {agents.map((a) => (
                <option key={a.id} value={a.id}>
                  {a.name}（Agent）
                </option>
              ))}
            </select>
            <input
              className="input"
              placeholder={tr('渠道流转规则说明（如：代码提交后自动送审查部门）', 'Channel rule (e.g. send commits to the Review team)')}
              value={rule}
              onChange={(e) => setRule(e.target.value)}
            />
            <button type="submit" className="btn btn-glass-tinted" style={{ whiteSpace: 'nowrap' }}>
              <Plus size={12} /> {tr('添加渠道', 'Add channel')}
            </button>
          </form>

          <div className="org-channels-grid">
            {commChannels.map((ch) => (
              <div
                key={ch.id}
                className="lineage-card"
                style={{ opacity: ch.enabled ? 1 : 0.55 }}
                onMouseEnter={() => setHoveredChannel(ch)}
                onMouseLeave={() => setHoveredChannel(null)}
              >
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 6 }}>
                  <div style={{ display: 'flex', alignItems: 'center', gap: 6, fontSize: 12, fontWeight: 600 }}>
                    <span>{resolveNodeLabel(ch.fromId)}</span>
                    {ch.direction === 'two_way' ? (
                      <ArrowLeftRight size={13} color="var(--blue)" />
                    ) : (
                      <ArrowRight size={13} color="var(--emerald)" />
                    )}
                    <span>{resolveNodeLabel(ch.toId)}</span>
                  </div>
                  <div style={{ display: 'flex', gap: 5 }}>
                    <button
                      className={`btn ${ch.enabled ? 'btn-tinted-green' : ''}`}
                      style={{ padding: '2px 8px', fontSize: 11 }}
                      onClick={() => onToggleChannel(ch.id)}
                    >
                      {ch.enabled ? tr('已启用', 'On') : tr('已停用', 'Off')}
                    </button>
                    <button
                      className="btn btn-ghost"
                      style={{ padding: 3 }}
                      onClick={() => onDeleteChannel(ch.id)}
                      title={tr('删除渠道', 'Delete channel')}
                    >
                      <Trash2 size={12} />
                    </button>
                  </div>
                </div>
                <div style={{ fontSize: 11.5, color: 'var(--text-muted)', marginTop: 4 }}>
                  {ch.rule}
                </div>
              </div>
            ))}
          </div>
        </section>
      </div>
    </main>
  );
}
