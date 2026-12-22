import { useEffect, useState } from 'react';
import {
  Building2,
  GitFork,
  Palette,
  Sparkles,
} from 'lucide-react';
import { api } from './api';
import type { NotificationItem, UiSkin, WorkspaceState } from './types';
import { HeaderBar } from './components/HeaderBar';
import { AgentRoster, type ViewMode } from './components/AgentRoster';
import { PlanGraphView } from './components/PlanGraphView';
import { TrackDetailDrawer } from './components/TrackDetailDrawer';
import { ForkTrackModal } from './components/ForkTrackModal';
import { ActionInboxDrawer } from './components/ActionInboxDrawer';
import { SettingsModal } from './components/SettingsModal';
import { ToastStack } from './components/ToastStack';
import { SideDockWidget, type DockSide, type DockState } from './components/SideDockWidget';
import { OrgStructurePanel } from './components/OrgStructurePanel';
import { tr } from './i18n';

/** The full-screen workbench (组织架构 / 路线图谱) is hidden for now; flip to bring it back. */
const SHOW_FULL_MODE = false;

if (typeof document !== 'undefined') {
  document.title = tr('EdgeDock · 多智能体工程计划看板', 'EdgeDock · Multi-agent plan board');
}

/** Sessions archived or deleted in their own app, and their tasks, are left out everywhere. */
function withoutPutAway(next: WorkspaceState): WorkspaceState {
  const away = new Set((next.agents || []).filter((a) => a.putAway).map((a) => a.sessionId));
  if (!away.size) return next;
  return {
    ...next,
    agents: next.agents.filter((a) => !a.putAway),
    tracks: next.tracks.filter((t) => !t.sessionId || !away.has(t.sessionId)),
  };
}

export default function App() {
  const [state, setState] = useState<WorkspaceState | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [layoutMode, setLayoutMode] = useState<'dock' | 'full'>('dock');
  const [uiSkin, setUiSkin] = useState<UiSkin>(() => {
    if (typeof window === 'undefined') return 'midnight';
    const param = new URLSearchParams(window.location.search).get('skin');
    if (param === 'orca' || param === 'midnight') return param;
    const saved = window.localStorage.getItem('edgedock-ui-skin');
    return saved === 'orca' ? 'orca' : 'midnight';
  });
  const [dockState, setDockState] = useState<DockState>('peek');
  const [dockSide, setDockSide] = useState<DockSide>('right');
  const [dockSelectedTrackId, setDockSelectedTrackId] = useState<string | null>(null);
  const [masterChatOpen, setMasterChatOpen] = useState(true);
  const [openMasterNonce, setOpenMasterNonce] = useState(0);

  const [activeView, setActiveView] = useState<ViewMode>('org');
  const [showSuperseded, setShowSuperseded] = useState(true);
  const [selectedAgentId, setSelectedAgentId] = useState<string | null>(null);

  const [detailTrackId, setDetailTrackId] = useState<string | null>(null);
  const [detailTab, setDetailTab] = useState<'tasks' | 'lineage' | 'logs'>('tasks');
  const [forkTrackId, setForkTrackId] = useState<string | null>(null);
  const [inboxOpen, setInboxOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [toasts, setToasts] = useState<NotificationItem[]>([]);

  const isDesktopApp =
    typeof window !== 'undefined' &&
    (new URLSearchParams(window.location.search).get('desktop') === '1' ||
      Boolean(
        (window as unknown as { webkit?: { messageHandlers?: { edgedock?: unknown } } })
          .webkit?.messageHandlers?.edgedock
      ));

  const toggleUiSkin = () => {
    setUiSkin((prev) => (prev === 'midnight' ? 'orca' : 'midnight'));
  };

  useEffect(() => {
    document.documentElement.dataset.skin = uiSkin;
    try {
      window.localStorage.setItem('edgedock-ui-skin', uiSkin);
    } catch {
      // ignore storage errors
    }
  }, [uiSkin]);

  useEffect(() => {
    if (!isDesktopApp) return;
    document.documentElement.classList.add('desktop-app');
    (window as unknown as { __edgedockDesktopCommand?: (cmd: string) => void }).__edgedockDesktopCommand = (
      cmd: string
    ) => {
      if (cmd === 'dock') {
        setLayoutMode('dock');
        setDockState('peek');
      } else if (cmd === 'collapsed') {
        setLayoutMode('dock');
        setDockState('collapsed');
      } else if (cmd === 'org' && SHOW_FULL_MODE) {
        setActiveView('org');
        setLayoutMode('full');
      } else if (cmd === 'graph' && SHOW_FULL_MODE) {
        setActiveView('graph');
        setLayoutMode('full');
      } else if (cmd === 'autotuck:1' || cmd === 'autotuck:0') {
        const on = cmd === 'autotuck:1';
        try {
          window.localStorage.setItem('edgedock-autotuck', on ? '1' : '0');
        } catch {
          // ignore storage errors
        }
        window.dispatchEvent(new CustomEvent('edgedock-autotuck', { detail: on }));
      } else if (cmd === 'toggleSide') {
        setDockSide((s) => (s === 'right' ? 'left' : 'right'));
      } else if (cmd === 'toggleSkin') {
        setUiSkin((s) => (s === 'midnight' ? 'orca' : 'midnight'));
      }
    };
    return () => {
      document.documentElement.classList.remove('desktop-app');
      delete (window as unknown as { __edgedockDesktopCommand?: (cmd: string) => void })
        .__edgedockDesktopCommand;
    };
  }, [isDesktopApp]);

  useEffect(() => {
    if (!isDesktopApp) return;
    const handler = (
      window as unknown as {
        webkit?: { messageHandlers?: { edgedock?: { postMessage: (msg: unknown) => void } } };
      }
    ).webkit?.messageHandlers?.edgedock;
    if (!handler) return;
    const hasModal = Boolean(forkTrackId || settingsOpen || inboxOpen);
    // The floating window is larger than what it draws. Report the boxes that are really on
    // screen so the shell lets clicks everywhere else fall through to the apps behind it.
    let lastRects = '';
    const report = (force: boolean) => {
      // Bookmarks first and always in the same order, so each keeps its own frosted backing;
      // windows that come and go are listed after them.
      const rects = [
        ...document.querySelectorAll('.dock-tab'),
        ...document.querySelectorAll('.dock-tab-flyout, .bookmark-popover'),
      ]
        .map((el) => {
          const r = el.getBoundingClientRect();
          const cs = getComputedStyle(el);
          // Position, size, then the left and right corner radius for the frosted backing.
          return [
            Math.round(r.left),
            Math.round(r.top),
            Math.round(r.width),
            Math.round(r.height),
            parseFloat(cs.borderTopLeftRadius) || 0,
            parseFloat(cs.borderTopRightRadius) || 0,
          ];
        })
        .filter((r) => r[2] > 0 && r[3] > 0);
      const tone = document.querySelector('.bookmark-dock-root.is-light') ? 'light' : 'dark';
      const key = tone + JSON.stringify(rects);
      if (!force && key === lastRects) return;
      lastRects = key;
      handler.postMessage({ layoutMode, dockState, dockSide, hasModal, rects, tone });
    };
    report(true);
    if (layoutMode !== 'dock') return;
    // Every frame, so the backing keeps up with a sliding bookmark.
    let frame = 0;
    const tick = () => {
      report(false);
      frame = requestAnimationFrame(tick);
    };
    frame = requestAnimationFrame(tick);
    // A hidden page gets no frames; keep a slow fallback so click-through stays right.
    const timer = setInterval(() => report(false), 250);
    return () => {
      cancelAnimationFrame(frame);
      clearInterval(timer);
    };
  }, [
    isDesktopApp,
    layoutMode,
    dockState,
    dockSide,
    forkTrackId,
    settingsOpen,
    inboxOpen,
  ]);

  useEffect(() => {
    let mounted = true;
    let receivedState = false;
    const acceptState = (next: WorkspaceState) => {
      if (!mounted) return;
      if (!receivedState) {
        // Old review notes between agents are history; only an open question is worth repeating.
        const dayAgo = Date.now() - 24 * 60 * 60_000;
        const first = next.notifications.find(
          (n) => !n.resolved && (n.kind === 'needs_input' || Date.parse(n.createdAt) > dayAgo)
        );
        if (first) setToasts((prev) => prev.length ? prev : [first]);
      }
      receivedState = true;
      setError(null);
      setState(withoutPutAway(next));
    };
    api
      .getState()
      .then((initial) => {
        // A live snapshot can arrive before the initial request finishes.
        if (!receivedState) acceptState(initial);
      })
      .catch((err) => {
        if (mounted && !receivedState) setError(err.message);
      });

    const es = new EventSource('/api/events');
    es.addEventListener('state', (ev) => {
      try {
        const next = JSON.parse((ev as MessageEvent).data) as WorkspaceState;
        acceptState(next);
      } catch {
        // ignore parse error
      }
    });
    es.addEventListener('toast', (ev) => {
      try {
        const { notification } = JSON.parse((ev as MessageEvent).data) as {
          notification: NotificationItem;
        };
        setToasts((prev) =>
          [notification, ...prev.filter((p) => p.id !== notification.id)].slice(0, 4)
        );
      } catch {
        // ignore
      }
    });

    return () => {
      mounted = false;
      es.close();
    };
  }, []);

  if (error) {
    return (
      <div style={{ padding: 32, color: 'var(--rose)' }}>
        {tr(`加载失败：${error}（请确认后端服务已在端口 3456 运行）`, `Couldn't load: ${error} (make sure the backend is running on port 3456)`)}
      </div>
    );
  }

  if (!state) {
    return (
      <div style={{ padding: 32, color: 'var(--text-muted)' }}>
        {tr('正在连接 EdgeDock 调度中心...', 'Connecting to EdgeDock…')}
      </div>
    );
  }

  const detailTrack = detailTrackId
    ? state.tracks.find((t) => t.id === detailTrackId) || null
    : null;
  const forkTrackObj = forkTrackId
    ? state.tracks.find((t) => t.id === forkTrackId) || null
    : null;

  const supersededCount = state.tracks.filter((t) => t.status === 'superseded').length;
  const unreadInboxCount = state.notifications.filter((n) => !n.resolved).length;

  const openTrack = (trackId: string, tab: 'tasks' | 'lineage' | 'logs' = 'tasks') => {
    if (layoutMode === 'dock') {
      setDockSelectedTrackId(trackId);
      setDockState('expanded');
      return;
    }
    setDetailTab(tab);
    setDetailTrackId(trackId);
  };

  return (
    <>
      {layoutMode === 'dock' ? (
        <div className="dock-open-desktop">
          {!isDesktopApp && (
            <div className="dock-corner-bar">
              <div className="brand-icon">
                <Sparkles size={13} />
              </div>
              <strong style={{ fontSize: 13, letterSpacing: '-0.02em' }}>EdgeDock</strong>
              <span className="project-pill">{state.projectName}</span>
              {SHOW_FULL_MODE && (<>
              <button
                className="btn btn-glass"
                style={{ padding: '4px 10px', fontSize: 11.5 }}
                onClick={() => {
                  setActiveView('org');
                  setLayoutMode('full');
                }}
              >
                <Building2 size={12} />
                {tr('组织架构', 'Organization')}
              </button>
              <button
                className="btn btn-glass"
                style={{ padding: '4px 10px', fontSize: 11.5 }}
                onClick={() => {
                  setActiveView('graph');
                  setLayoutMode('full');
                }}
              >
                <GitFork size={12} />
                {tr('路线图谱', 'Roadmap')}
              </button>
              </>)}
              <button
                className="btn btn-glass"
                style={{ padding: '4px 10px', fontSize: 11.5 }}
                onClick={toggleUiSkin}
                title={tr('切换界面皮肤（玻璃 ↔ Orca 极简哑光）', 'Switch theme (Glass ↔ Orca matte)')}
              >
                <Palette size={12} />
                {uiSkin === 'orca' ? 'Orca' : tr('玻璃', 'Glass')}
              </button>
            </div>
          )}

          <SideDockWidget
            dockState={dockState}
            dockSide={dockSide}
            uiSkin={uiSkin}
            onToggleSkin={toggleUiSkin}
            selectedTrackId={dockSelectedTrackId}
            milestones={state.milestones}
            epics={state.epics}
            tracks={state.tracks}
            tasks={state.tasks}
            agents={state.agents}
            departments={state.departments || []}
            modelQuotas={state.modelQuotas || []}
            revisions={state.revisions}
            notifications={state.notifications}
            masterMessages={state.masterMessages || []}
            masterChatOpen={masterChatOpen}
            openMasterNonce={openMasterNonce}
            quotaBalanceEnabled={Boolean(state.quotaBalanceEnabled)}
            harnessSession={state.harnessSession || null}
            harnessSessions={state.harnessSessions || []}
            teams={state.teams || []}
            crewRoles={state.crewRoles || {}}
            crewEvents={state.crewEvents || []}
            crewLinks={state.crewLinks || {}}
            onToggleQuotaBalance={async () => {
              await api.toggleQuotaBalance();
            }}
            onChangeDockState={setDockState}
            onToggleSide={() => setDockSide((s) => (s === 'right' ? 'left' : 'right'))}
            onSelectTrack={setDockSelectedTrackId}
            showFullMode={SHOW_FULL_MODE}
            onEnterFullMode={(initialView) => {
              if (initialView) setActiveView(initialView);
              setLayoutMode('full');
            }}
            onToggleMasterChat={() => setMasterChatOpen((v) => !v)}
            onOpenFork={(id) => setForkTrackId(id)}
            onRestoreTrack={async (id) => {
              await api.restoreTrack(id);
            }}
            onRespond={async (id, payload) => {
              await api.respondTrack(id, payload);
            }}
            onMasterChat={async (payload) => {
              await api.chatWithMaster(payload);
            }}
          />
        </div>
      ) : (
        <div className="workspace-shell">
          <AgentRoster
            projectName={state.projectName}
            activeView={activeView}
            onChangeView={setActiveView}
            agents={state.agents}
            selectedAgentId={selectedAgentId}
            onSelectAgent={setSelectedAgentId}
            onOpenSettings={() => setSettingsOpen(true)}
          />

          <div className="workspace-main">
            <HeaderBar
              activeView={activeView}
              uiSkin={uiSkin}
              onToggleSkin={toggleUiSkin}
              totalTracks={state.tracks.length}
              supersededCount={supersededCount}
              showSuperseded={showSuperseded}
              onToggleSuperseded={() => setShowSuperseded((v) => !v)}
              unreadInboxCount={unreadInboxCount}
              onOpenInbox={() => setInboxOpen(true)}
              onEnterDockMode={() => {
                setLayoutMode('dock');
                setDockState('peek');
              }}
            />

            {activeView === 'org' && (
              <OrgStructurePanel
                agents={state.agents}
                departments={state.departments || []}
                commChannels={state.commChannels || []}
                modelQuotas={state.modelQuotas || []}
                agentMessages={state.agentMessages || []}
                selectedAgentId={selectedAgentId}
                onSendBusMessage={async (payload) => {
                  await api.sendBusMessage(payload);
                }}
                onCreateDepartment={async (payload) => {
                  await api.createDepartment(payload);
                }}
                onUpdateAgentOrg={async (agentId, payload) => {
                  await api.updateAgentOrg(agentId, payload);
                }}
                onCreateChannel={async (payload) => {
                  await api.createCommChannel(payload);
                }}
                onToggleChannel={async (channelId) => {
                  await api.toggleCommChannel(channelId);
                }}
                onDeleteChannel={async (channelId) => {
                  await api.deleteCommChannel(channelId);
                }}
              />
            )}

            {activeView === 'graph' && (
              <PlanGraphView
                milestones={state.milestones}
                epics={state.epics}
                tracks={state.tracks}
                tasks={state.tasks}
                agents={state.agents}
                departments={state.departments || []}
                showSuperseded={showSuperseded}
                selectedAgentId={selectedAgentId}
                onClearAgentFilter={() => setSelectedAgentId(null)}
                onToggleSuperseded={() => setShowSuperseded(true)}
                onOpenTrack={openTrack}
                onOpenFork={(id) => setForkTrackId(id)}
                onRestoreTrack={async (id) => {
                  await api.restoreTrack(id);
                }}
              />
            )}
          </div>
        </div>
      )}

      <TrackDetailDrawer
        key={`${detailTrack?.id || 'none'}-${detailTab}`}
        track={detailTrack}
        initialTab={detailTab}
        allTracks={state.tracks}
        allTasks={state.tasks}
        agents={state.agents}
        revisions={state.revisions}
        onClose={() => setDetailTrackId(null)}
        onSelectTrack={(id) => setDetailTrackId(id)}
        onRespond={async (id, payload) => {
          await api.respondTrack(id, payload);
        }}
        onOpenFork={(id) => {
          setDetailTrackId(null);
          setForkTrackId(id);
        }}
        onRestoreTrack={async (id) => {
          await api.restoreTrack(id);
          setDetailTrackId(null);
        }}
      />

      <ForkTrackModal
        key={forkTrackObj?.id || 'none'}
        track={forkTrackObj}
        tasks={state.tasks}
        agents={state.agents}
        onClose={() => setForkTrackId(null)}
        onSubmit={async (id, payload) => {
          await api.forkTrack(id, payload);
        }}
      />

      <ActionInboxDrawer
        open={inboxOpen}
        notifications={state.notifications}
        tracks={state.tracks}
        agents={state.agents}
        onClose={() => setInboxOpen(false)}
        onOpenTrack={(id) => openTrack(id, 'tasks')}
      />

      <SettingsModal
        key={settingsOpen ? 'settings-open' : 'settings-closed'}
        open={settingsOpen}
        config={state.llmConfig}
        onClose={() => setSettingsOpen(false)}
        onSave={async (cfg) => {
          await api.saveSettings(cfg);
        }}
        onResetWorkspace={async () => {
          await api.resetWorkspace();
        }}
      />

      {!isDesktopApp && layoutMode === 'dock' && !(dockState === 'expanded' && masterChatOpen) && (
        <ToastStack
          toasts={toasts}
          placement="bottom-left"
          onDismiss={(id) => setToasts((prev) => prev.filter((t) => t.id !== id))}
          onOpenTrack={(trackId) => {
            if (!state.tracks.some((track) => track.id === trackId)) {
              setInboxOpen(true);
              return;
            }
            setDockSelectedTrackId(trackId);
            setMasterChatOpen(true);
            setOpenMasterNonce((n) => n + 1);
            setDockState('expanded');
          }}
        />
      )}
    </>
  );
}
