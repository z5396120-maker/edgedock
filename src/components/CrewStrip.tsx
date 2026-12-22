import type React from 'react';
import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { CrewEvent } from '../types';
import { tr } from '../i18n';

/** One session of a crew, as its avatar shows it. */
export interface CrewSeat {
  /** The rail's id for this session (its master agent). */
  id: string;
  sessionId: string;
  app: 'codex' | 'claude' | 'agy';
  /** ①② when the crew has more than one session of this app. */
  num?: number;
  state: 'work' | 'ask' | 'wait' | 'done';
  role: string;
  /** Set when you picked the role on the rail rather than the session reporting it. */
  roleByUser?: boolean;
  doing: string;
  name: string;
}

const ROLES = [tr('执行', 'Doing'), tr('评审', 'Reviewing'), tr('等同事', 'Waiting'), tr('汇总', 'Summing up')];
const KIND_COLOR: Record<CrewEvent['kind'], string> = { msg: '#ffffff', review: '#4aa8ff', report: '#3ddc84' };
const KIND_TEXT: Record<CrewEvent['kind'], string> = {
  msg: tr('消息', 'message'),
  review: tr('评审意见', 'review'),
  report: tr('报告', 'report'),
};
const NUM = ['①', '②', '③', '④', '⑤', '⑥', '⑦', '⑧', '⑨'];
/** Hand-offs newer than this still fly across when the panel shows them. */
const FRESH_MS = 20_000;

export function seatName(s: Pick<CrewSeat, 'app' | 'num'>) {
  const app = s.app === 'agy' ? 'Antigravity' : s.app === 'codex' ? 'Codex' : 'Claude';
  return s.num ? `${app} ${NUM[s.num - 1] || s.num}` : app;
}

function ago(at: string, now: number) {
  const s = Math.max(0, Math.round((now - Date.parse(at)) / 1000));
  if (s < 30) return tr('刚刚', 'just now');
  if (s < 3600) return tr(`${Math.max(1, Math.round(s / 60))} 分钟前`, `${Math.max(1, Math.round(s / 60))}m ago`);
  return tr(`${Math.round(s / 3600)} 小时前`, `${Math.round(s / 3600)}h ago`);
}

/**
 * The row of avatars at the top of a crew's panel: one per session, a thin ring around each
 * for its state, and a small dot that flies from one to another whenever a session hands
 * something to another. Picking an avatar switches the chat below to that session.
 */
export function CrewStrip({
  seats,
  selectedId,
  events,
  onSelect,
  onSetRole,
  onReorder,
}: {
  seats: CrewSeat[];
  selectedId: string | null;
  events: CrewEvent[];
  onSelect: (id: string) => void;
  onSetRole: (sessionId: string, role: string | null) => void;
  /** The new order (session ids) after you drag an avatar to another place. */
  onReorder?: (sessionIds: string[]) => void;
}) {
  const boxRef = useRef<HTMLDivElement>(null);
  const svgRef = useRef<SVGSVGElement>(null);
  const seen = useRef<Set<string> | null>(null);
  const [hit, setHit] = useState<Record<string, number>>({});
  const [now, setNow] = useState(() => Date.now());
  const [rolesOpen, setRolesOpen] = useState(false);
  // Dragging an avatar: the order shown while you drag, and which one you hold.
  const [dragOrder, setDragOrder] = useState<string[] | null>(null);
  const [held, setHeld] = useState<string | null>(null);
  const dragged = useRef(false);
  const startDrag = (sid: string) => (e: React.PointerEvent<HTMLButtonElement>) => {
    if (e.button !== 0 || !onReorder || seats.length < 2) return;
    const x0 = e.clientX;
    const y0 = e.clientY;
    const base = seats.map((s) => s.sessionId);
    let order = base;
    let moving = false;
    dragged.current = false;
    const move = (ev: PointerEvent) => {
      if (!moving) {
        if (Math.hypot(ev.clientX - x0, ev.clientY - y0) < 5) return;
        moving = true;
        dragged.current = true;
        setHeld(sid);
      }
      // Drop spot: the avatar whose middle the pointer has passed.
      const row = boxRef.current;
      if (!row) return;
      const others = base.filter((id) => id !== sid);
      let at = others.length;
      for (let i = 0; i < others.length; i++) {
        const el = row.querySelector(`[data-sid="${CSS.escape(others[i])}"]`) as HTMLElement | null;
        if (!el) continue;
        const r = el.getBoundingClientRect();
        if (ev.clientX < r.left + r.width / 2) {
          at = i;
          break;
        }
      }
      const next = [...others.slice(0, at), sid, ...others.slice(at)];
      if (next.join() !== order.join()) {
        order = next;
        setDragOrder(next);
      }
    };
    const up = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      if (moving && order.join() !== base.join()) onReorder(order);
      setHeld(null);
      // Keep the dragged order on screen until the saved one comes back down.
      window.setTimeout(() => setDragOrder(null), 0);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  };
  const shown = dragOrder
    ? (dragOrder.map((id) => seats.find((s) => s.sessionId === id)).filter(Boolean) as CrewSeat[])
    : seats;
  useEffect(() => {
    const t = window.setInterval(() => setNow(Date.now()), 15_000);
    return () => window.clearInterval(t);
  }, []);

  const bySession = new Map(seats.map((s) => [s.sessionId, s]));
  const mine = events.filter((e) => bySession.has(e.from) && (e.to === 'all' || bySession.has(e.to)));
  const latest = mine[mine.length - 1];

  // Fly a dot for each hand-off not shown yet. The first render only marks what is already
  // there, except hand-offs from the last few seconds, which you would otherwise miss.
  useLayoutEffect(() => {
    const first = seen.current === null;
    if (first) seen.current = new Set();
    const fresh = mine.filter((e) => !seen.current!.has(e.id));
    fresh.forEach((e) => seen.current!.add(e.id));
    const box = boxRef.current;
    const svg = svgRef.current;
    if (!box || !svg) return;
    fresh
      .filter((e) => Date.now() - Date.parse(e.at) < FRESH_MS)
      .forEach((e, i) => {
        const targets = e.to === 'all' ? seats.filter((s) => s.sessionId !== e.from).map((s) => s.sessionId) : [e.to];
        targets.forEach((to) => window.setTimeout(() => fly(box, svg, e.from, to, KIND_COLOR[e.kind] || '#fff', () => setHit((h) => ({ ...h, [to]: Date.now() }))), i * 500));
      });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [mine.map((e) => e.id).join(',')]);

  const sel = seats.find((s) => s.id === selectedId);
  return (
    <div className="crew">
      <div className="crew-row" ref={boxRef}>
        <svg className="crew-links" ref={svgRef} aria-hidden="true" />
        {shown.map((s) => (
          <button
            key={s.id}
            type="button"
            data-sid={s.sessionId}
            className={`crew-seat is-${s.state} ${s.id === selectedId ? 'is-sel' : ''} ${hit[s.sessionId] ? 'is-hit' : ''} ${held === s.sessionId ? 'is-held' : ''}`}
            onPointerDown={startDrag(s.sessionId)}
            onClick={() => {
              // The click that ends a drag doesn't also switch the chat.
              if (dragged.current) {
                dragged.current = false;
                return;
              }
              onSelect(s.id);
            }}
            title={`${seatName(s)} · ${s.name}`}
          >
            <span className="crew-av" key={hit[s.sessionId] || 0}>
              <svg viewBox="0 0 44 44" aria-hidden="true">
                <circle className="crew-ring-bg" cx="22" cy="22" r="20.5" />
                <circle className="crew-ring" cx="22" cy="22" r="20.5" />
              </svg>
              <img src={`/app-icons/${s.app}.png`} alt="" draggable={false} />
              {s.num ? <span className="crew-num">{s.num}</span> : null}
            </span>
            <span className="crew-role">{s.role}</span>
            <span className="crew-doing">{s.doing}</span>
          </button>
        ))}
      </div>
      <div className="crew-foot">
      <div className="crew-ticker" key={latest?.id || 'none'}>
        {latest ? (
          <>
            <i style={{ background: KIND_COLOR[latest.kind] }} />
            <b>{bySession.get(latest.from) ? seatName(bySession.get(latest.from)!) : '?'}</b>
            {' → '}
            <b>{latest.to === 'all' ? tr('所有人', 'everyone') : bySession.get(latest.to) ? seatName(bySession.get(latest.to)!) : '?'}</b>
            {`：${latest.label || KIND_TEXT[latest.kind]} · ${ago(latest.at, now)}`}
          </>
        ) : (
          <span>{tr('它们之间递东西时，这里会显示', 'Hand-offs between them show up here')}</span>
        )}
      </div>
      {sel && (
        <button type="button" className={`crew-role-btn ${rolesOpen ? 'is-on' : ''}`} onClick={() => setRolesOpen((v) => !v)}>
          {tr('角色', 'Role')}
        </button>
      )}
      </div>
      {sel && rolesOpen && (
        <div className="crew-roles">
          <span>{seatName(sel)}</span>
          {ROLES.map((r) => (
            <button
              key={r}
              type="button"
              className={sel.role === r ? 'is-on' : ''}
              onClick={() => {
                onSetRole(sel.sessionId, sel.role === r && sel.roleByUser ? null : r);
                setRolesOpen(false);
              }}
            >
              {r}
            </button>
          ))}
          <em>{sel.roleByUser ? tr('你设的', 'set by you') : sel.role ? tr('它自己报的', 'it reported this') : ''}</em>
        </div>
      )}
    </div>
  );
}

/** Draws a faint arc between two avatars and sends a dot along it. */
function fly(box: HTMLElement, svg: SVGSVGElement, from: string, to: string, color: string, done: () => void) {
  const a = box.querySelector<HTMLElement>(`[data-sid="${CSS.escape(from)}"] .crew-av`);
  const b = box.querySelector<HTMLElement>(`[data-sid="${CSS.escape(to)}"] .crew-av`);
  if (!a || !b) return;
  const o = box.getBoundingClientRect();
  const ra = a.getBoundingClientRect();
  const rb = b.getBoundingClientRect();
  const x1 = ra.left - o.left + ra.width / 2;
  const x2 = rb.left - o.left + rb.width / 2;
  const y = ra.top - o.top + 2;
  const lift = Math.min(16, 6 + Math.abs(x2 - x1) * 0.08);
  const ns = 'http://www.w3.org/2000/svg';
  const path = document.createElementNS(ns, 'path');
  path.setAttribute('d', `M ${x1} ${y} Q ${(x1 + x2) / 2} ${y - lift * 2} ${x2} ${y}`);
  path.setAttribute('class', 'crew-arc');
  path.style.stroke = color;
  svg.appendChild(path);
  const dot = document.createElementNS(ns, 'circle');
  dot.setAttribute('r', '3.4');
  dot.setAttribute('class', 'crew-dot');
  dot.style.fill = color;
  dot.style.filter = `drop-shadow(0 0 4px ${color})`;
  svg.appendChild(dot);
  const len = path.getTotalLength();
  const t0 = performance.now();
  const dur = 1000;
  path.animate([{ opacity: 0 }, { opacity: 0.45, offset: 0.2 }, { opacity: 0.45, offset: 0.8 }, { opacity: 0 }], { duration: dur + 400, fill: 'forwards' }).onfinish = () => path.remove();
  const step = (t: number) => {
    const k = Math.min(1, (t - t0) / dur);
    const e = k < 0.5 ? 2 * k * k : 1 - Math.pow(-2 * k + 2, 2) / 2;
    const p = path.getPointAtLength(e * len);
    dot.setAttribute('cx', String(p.x));
    dot.setAttribute('cy', String(p.y));
    if (k < 1) requestAnimationFrame(step);
    else {
      dot.remove();
      done();
    }
  };
  requestAnimationFrame(step);
}
