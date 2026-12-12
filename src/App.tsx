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

export default function App() {
  const [state, setState] = useState<WorkspaceState | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [layoutMode, setLayoutMode] = useState<'dock' | 'full'>('dock');
  const [uiSkin, setUiSkin] = useState<UiSkin>(() => {
    if (typeof window === 'undefined') return 'midnight';
    const param = new URLSearchParams(window.location.search).get('skin');
    if (param === 'orca' || param === 'midnight') return param;
    const saved = window.localStorage.getItem('vibeplan-ui-skin');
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
        (window as unknown as { webkit?: { messageHandlers?: { vibeplan?: unknown } } })
          .webkit?.messageHandlers?.vibeplan
      ));

  const toggleUiSkin = () => {
    setUiSkin((prev) => (prev === 'midnight' ? 'orca' : 'midnight'));
  };

  useEffect(() => {
    document.documentElement.dataset.skin = uiSkin;
    try {
      window.localStorage.setItem('vibeplan-ui-skin', uiSkin);
    } catch {
      // ignore storage errors
    }
  }, [uiSkin]);

  useEffect(() => {
    if (!isDesktopApp) return;
    document.documentElement.classList.add('desktop-app');
    (window as unknown as { __vibeplanDesktopCommand?: (cmd: string) => void }).__vibeplanDesktopCommand = (
      cmd: string
    ) => {
      if (cmd === 'dock') {
        setLayoutMode('dock');
        setDockState('peek');
      } else if (cmd === 'collapsed') {
        setLayoutMode('dock');
        setDockState('collapsed');
      } else if (cmd === 'org') {
        setActiveView('org');
        setLayoutMode('full');
      } else if (cmd === 'graph') {
        setActiveView('graph');
        setLayoutMode('full');
      } else if (cmd === 'toggleSide') {
        setDockSide((s) => (s === 'right' ? 'left' : 'right'));
      } else if (cmd === 'toggleSkin') {
        setUiSkin((s) => (s === 'midnight' ? 'orca' : 'midnight'));
      }
    };
    return () => {
      document.documentElement.classList.remove('desktop-app');
      delete (window as unknown as { __vibeplanDesktopCommand?: (cmd: string) => void })
        .__vibeplanDesktopCommand;
    };
  }, [isDesktopApp]);

  useEffect(() => {
    if (!isDesktopApp) return;
    const handler = (
      window as unknown as {
        webkit?: { messageHandlers?: { vibeplan?: { postMessage: (msg: unknown) => void } } };
      }
    ).webkit?.messageHandlers?.vibeplan;
    if (!handler) return;
    const hasModal = Boolean(forkTrackId || settingsOpen || inboxOpen);
    // The floating window is larger than what it draws. Report the boxes that are really on
    // screen so the shell lets clicks everywhere else fall through to the apps behind it.
    let lastRects = '';
    const report = (force: boolean) => {
// The shell draws each bookmark's and window's glass itself and animates it; the page
      // tells it where each one will END UP, so both animations run side by side instead of
      // one chasing the other. Bookmarks come first, always in the same order.
      const root = document.querySelector<HTMLElement>('.bookmark-dock-root');
      const rootStyle = root ? getComputedStyle(root) : null;
      // "#d97706" → "rgb(217, 119, 6)": the shell reads plain numbers.
      const cssRgb = (value: string) => {
        const hex = value.trim().replace('#', '');
        if (!/^[0-9a-f]{6}$/i.test(hex)) return value.trim();
        const n = parseInt(hex, 16);
        return `rgb(${n >> 16}, ${(n >> 8) & 255}, ${n & 255})`;
      };
      const glass = (name: string) => rootStyle?.getPropertyValue(name).trim() || 'rgba(0,0,0,0)';
      const boxes = [
        ...document.querySelectorAll<HTMLElement>('.dock-tab'),
        ...document.querySelectorAll<HTMLElement>('.dock-tab-flyout, .bookmark-popover'),
      ]
        .map((el, index) => {
          const r = el.getBoundingClientRect();
          const cs = getComputedStyle(el);
          const isTab = el.classList.contains('dock-tab');
          // Take out however far the slide has got and put in where it is heading.
          const nowY = cs.transform && cs.transform !== 'none' ? new DOMMatrix(cs.transform).m42 : 0;
          const goalY = isTab
            ? (parseFloat(cs.getPropertyValue('--push-up')) || 0) + (parseFloat(cs.getPropertyValue('--push-down')) || 0)
            : 0;
          const alert = el.classList.contains('is-alert');
          const error = el.classList.contains('is-error');
          return {
            // A name that stays with the thing it backs, so the shell never slides one
            // bookmark's glass over to become another's.
            id: isTab
              ? `tab-${index}`
              : el.classList.contains('dock-tab-flyout')
                ? 'flyout'
                : `pop-${el.className}`,
            x: Math.round(r.left),
            y: Math.round(r.top - (isTab ? nowY - goalY : 0)),
            w: Math.round(r.width),
            h: Math.round(r.height),
            rl: parseFloat(cs.borderTopLeftRadius) || 0,
            rr: parseFloat(cs.borderTopRightRadius) || 0,
            fill: isTab
              ? glass(el.classList.contains('is-out') ? '--tab-glass-out' : '--tab-glass')
              : glass(el.classList.contains('dock-tab-flyout') ? '--tab-glass-out' : '--pop-glass'),
            ring: alert || error ? cssRgb(cs.getPropertyValue('--bm')) : glass('--tab-ring'),
            pulse: alert,
          };
        })
        .filter((b) => b.w > 0 && b.h > 0);
      const tone = root?.classList.contains('is-light') ? 'light' : 'dark';
      const key = tone + JSON.stringify(boxes);
      if (!force && key === lastRects) return;
      lastRects = key;
      handler.postMessage({ layoutMode, dockState, dockSide, hasModal, boxes, tone });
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
    api
      .getState()
      .then((initial) => {
        if (!mounted) return;
        setState(initial);
        const activeNotifs = initial.notifications.filter((n) => !n.resolved).slice(0, 1);
        setToasts(activeNotifs);
      })
      .catch((err) => {
        if (mounted) setError(err.message);
      });

    const es = new EventSource('/api/events');
    es.addEventListener('state', (ev) => {
      try {
        const next = JSON.parse((ev as MessageEvent).data) as WorkspaceState;
        setState(next);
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
        加载失败：{error}（请确认后端服务已在端口 3456 运行）
      </div>
    );
  }

  if (!state) {
    return (
      <div style={{ padding: 32, color: 'var(--text-muted)' }}>
        正在连接 VibePlan 调度中心...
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
              <strong style={{ fontSize: 13, letterSpacing: '-0.02em' }}>VibePlan</strong>
              <span className="project-pill">{state.projectName}</span>
              <button
                className="btn btn-glass"
                style={{ padding: '4px 10px', fontSize: 11.5 }}
                onClick={() => {
                  setActiveView('org');
                  setLayoutMode('full');
                }}
              >
                <Building2 size={12} />
                组织架构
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
                路线图谱
              </button>
              <button
                className="btn btn-glass"
                style={{ padding: '4px 10px', fontSize: 11.5 }}
                onClick={toggleUiSkin}
                title="切换界面皮肤（玻璃 ↔ Orca 极简哑光）"
              >
                <Palette size={12} />
                {uiSkin === 'orca' ? 'Orca' : '玻璃'}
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
            onToggleQuotaBalance={async () => {
              await api.toggleQuotaBalance();
            }}
            onChangeDockState={setDockState}
            onToggleSide={() => setDockSide((s) => (s === 'right' ? 'left' : 'right'))}
            onSelectTrack={setDockSelectedTrackId}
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
                onOpenSpawnAgent={() => {}}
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
          onOpenTrack={() => {
            setDockSelectedTrackId(null);
            setMasterChatOpen(true);
            setOpenMasterNonce((n) => n + 1);
            setDockState('expanded');
          }}
        />
      )}
    </>
  );
}
