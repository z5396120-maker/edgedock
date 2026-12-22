import type {
  AgentBusMessage,
  BusPeerCapability,
  LLMConfig,
  ModelTier,
  WorkspaceState,
} from './types';

async function request<T>(url: string, options?: RequestInit): Promise<T> {
  const res = await fetch(url, {
    headers: { 'Content-Type': 'application/json' },
    ...options,
  });
  const data = await res.json();
  if (!res.ok) {
    throw new Error(data?.error || `HTTP ${res.status}`);
  }
  return data as T;
}

export const api = {
  getState: () => request<WorkspaceState>('/api/state'),
  /** Ask vendors that do not report on their own (Antigravity) for a fresh reading. */
  /** Answer the question a session waits on (Antigravity natively, others as a message). */
  answerQuestion: (payload: { agentId: string; message: string; answers: { selected: string[]; other: string }[]; trackId?: string }) =>
    request<{ mode: string }>('/api/master/answer', { method: 'POST', body: JSON.stringify(payload) }),
  /** Address of a file shown in a conversation (served only if a session shows it). */
  sessionFileUrl: (path: string) => `/api/session-file?path=${encodeURIComponent(path)}`,
  /** Open a file shown in a conversation with its usual app, or show it in Finder. */
  openSessionFile: (path: string, reveal = false) =>
    request<{ ok: boolean }>('/api/session-file/open', { method: 'POST', body: JSON.stringify({ path, reveal }) }),
  /** Open a link or file path written in a message, show the file in Finder, or copy its full path. */
  openLink: (messageId: string, link: string, action: 'open' | 'reveal' | 'copy' = 'open') =>
    request<{ ok: boolean; reason?: string }>('/api/links/open', { method: 'POST', body: JSON.stringify({ messageId, link, action }) }),
  /** Copy the full path of a file shown in a conversation. */
  copySessionFilePath: (path: string) =>
    request<{ ok: boolean }>('/api/session-file/open', { method: 'POST', body: JSON.stringify({ path, copy: true }) }),
  /** Answer a permission request a Claude Code / Codex session is waiting on; `answers`
   * (question → answer) answers a Claude question that waits on the board. */
  decidePermission: (id: string, behavior: 'allow' | 'deny', always = false, answers?: Record<string, string>) =>
    request<{ ok: boolean }>('/api/permissions/decide', { method: 'POST', body: JSON.stringify({ id, behavior, always, ...(answers ? { answers } : {}) }) }),
  /** Bring a session up in the app it runs in (Codex, Claude). */
  openSession: (sessionId: string) =>
    request<{ ok: boolean }>('/api/sessions/open', { method: 'POST', body: JSON.stringify({ sessionId }) }),
  /** Ask a session to bring other agents in on its task (it leads and writes their briefs). */
  inviteTeam: (sessionId: string, providers: string[], mode: string, note: string) =>
    request<{ ok: boolean; team?: unknown }>('/api/teams/invite', { method: 'POST', body: JSON.stringify({ sessionId, providers, mode, note }) }),
  setCrewRole: (sessionId: string, role: string, clear = false) =>
    request<{ ok: boolean }>('/api/crew/role', { method: 'POST', body: JSON.stringify({ sessionId, role, by: 'user', clear }) }),
  linkCrew: (sessionId: string, withSessionId: string) =>
    request<{ ok: boolean }>('/api/crew/link', { method: 'POST', body: JSON.stringify({ sessionId, with: withSessionId }) }),
  unlinkCrew: (sessionId: string) =>
    request<{ ok: boolean }>('/api/crew/link', { method: 'POST', body: JSON.stringify({ sessionId, unlink: true }) }),
  finishTeam: (teamId: string) =>
    request<{ ok: boolean }>('/api/teams/finish', { method: 'POST', body: JSON.stringify({ teamId }) }),
  refreshQuota: () => request('/api/quota/refresh', { method: 'POST', body: '{}' }),
  createDepartment: (payload: {
    name: string;
    kind: 'execution' | 'review' | 'custom';
    color: string;
    description: string;
  }) =>
    request('/api/org/departments', {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
  updateAgentOrg: (
    agentId: string,
    payload: {
      departmentId?: string;
      reportsToAgentId?: string;
      title?: string;
      model?: string;
      tier?: ModelTier;
    }
  ) =>
    request(`/api/org/agents/${encodeURIComponent(agentId)}`, {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
  createCommChannel: (payload: {
    fromId: string;
    toId: string;
    direction: 'one_way' | 'two_way';
    rule: string;
  }) =>
    request('/api/org/channels', {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
  toggleCommChannel: (channelId: string) =>
    request(`/api/org/channels/${encodeURIComponent(channelId)}/toggle`, {
      method: 'POST',
      body: JSON.stringify({}),
    }),
  deleteCommChannel: (channelId: string) =>
    request(`/api/org/channels/${encodeURIComponent(channelId)}/delete`, {
      method: 'POST',
      body: JSON.stringify({}),
    }),
  forkTrack: (
    trackId: string,
    payload: {
      title: string;
      description: string;
      changeReason: string;
      tasks: Array<{ title: string; detail: string; assignedAgentId: string }>;
      modifiedBy?: string;
    }
  ) =>
    request(`/api/tracks/${encodeURIComponent(trackId)}/fork`, {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
  restoreTrack: (trackId: string) =>
    request(`/api/tracks/${encodeURIComponent(trackId)}/restore`, {
      method: 'POST',
      body: JSON.stringify({}),
    }),
  respondTrack: (
    trackId: string,
    payload: {
      action: 'reply' | 'approve' | 'reject';
      message?: string;
      selectedOption?: string;
    }
  ) =>
    request(`/api/tracks/${encodeURIComponent(trackId)}/respond`, {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
  saveSettings: (payload: Partial<LLMConfig>) =>
    request<LLMConfig>('/api/settings', {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
  chatWithMaster: (payload: {
    message: string;
    trackId?: string;
    selectedOption?: string;
    action?: 'reply' | 'approve' | 'reject';
  }) =>
    request('/api/master/chat', {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
  resetWorkspace: () =>
    request<WorkspaceState>('/api/reset', {
      method: 'POST',
      body: JSON.stringify({}),
    }),
  getBusMessages: () =>
    request<{
      capabilities: Record<string, BusPeerCapability>;
      messages: AgentBusMessage[];
    }>('/api/bus/messages'),
  sendBusMessage: (payload: {
    from: string;
    to: string;
    content: string;
    kind?: 'chat' | 'handoff' | 'review' | 'reply';
    wake?: boolean;
    waitSeconds?: number;
  }) =>
    request<{ ok: boolean; message: AgentBusMessage; wakeStatus: string }>('/api/bus/send', {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
  toggleQuotaBalance: (enabled?: boolean) =>
    request<{ quotaBalanceEnabled: boolean }>('/api/quota-balance/toggle', {
      method: 'POST',
      body: JSON.stringify(enabled === undefined ? {} : { enabled }),
    }),
  getRouting: (difficulty?: 'simple' | 'medium' | 'complex') =>
    request<{
      balanceEnabled: boolean;
      recommended: { model: string; peer: string; headroom: number } | null;
    }>(`/api/routing${difficulty ? `?difficulty=${difficulty}` : ''}`),
  exportMarkdownUrl: '/api/export?format=md',
};
