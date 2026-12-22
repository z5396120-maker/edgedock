import { createContext, Fragment, useContext, useEffect, useRef, useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { api } from '../api';
import { tr } from '../i18n';

/** A message laid out the way the agent apps show it: paragraphs, lists, headings, quotes,
 * code and tables from its Markdown, built as elements (never as HTML). Long messages fold. */

/** About fifteen lines of the panel: Chinese fills a line in far fewer characters. */
const FOLD_CHARS = 420;
const FOLD_LINES = 14;

const MessageId = createContext('');

const isWeb = (link: string) => /^(https?|mailto):/i.test(link);

export type LinkAction = 'open' | 'reveal' | 'copy';

/** The right-click menu of a link, kept inside the chat so the rail's window takes its clicks. */
export function LinkMenu({ link, at, within, onPick, onClose }: {
  link: string;
  at: { x: number; y: number };
  within: DOMRect;
  onPick: (a: LinkAction) => void;
  onClose: () => void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    // Placed by where it landed, so a moved or scaled parent does not throw it off.
    const r = el.getBoundingClientRect();
    const x = Math.max(within.left + 6, Math.min(at.x, within.right - r.width - 6));
    const y = Math.max(within.top + 6, Math.min(at.y, within.bottom - r.height - 6));
    el.style.left = `${x - r.left}px`;
    el.style.top = `${y - r.top}px`;
    el.style.visibility = 'visible';
    el.querySelector('button')?.focus({ preventScroll: true });
    const away = (e: Event) => {
      if (!el.contains(e.target as Node)) onClose();
    };
    const key = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      e.stopPropagation();
      onClose();
    };
    window.addEventListener('pointerdown', away, true);
    window.addEventListener('wheel', away, true);
    window.addEventListener('blur', onClose);
    window.addEventListener('keydown', key, true);
    return () => {
      window.removeEventListener('pointerdown', away, true);
      window.removeEventListener('wheel', away, true);
      window.removeEventListener('blur', onClose);
      window.removeEventListener('keydown', key, true);
    };
  }, []);
  const item = (a: LinkAction, label: string) => (
    <button type="button" role="menuitem" onClick={() => onPick(a)}>{label}</button>
  );
  return createPortal(
    <div ref={ref} className="md-link-menu" role="menu" style={{ left: 0, top: 0, visibility: 'hidden' }}>
      {item('copy', isWeb(link) ? tr('复制链接', 'Copy link') : tr('复制文件路径', 'Copy file path'))}
      {item('open', tr('打开', 'Open'))}
      {!isWeb(link) && item('reveal', tr('在访达中显示', 'Show in Finder'))}
    </div>,
    document.querySelector('.bookmark-dock-root') || document.body
  );
}

/** A web address or file path: a click opens it in the browser or the file's own app. The board
 * does the opening; the rail's window itself never leaves the page. */
function Link({ link, children }: { link: string; children: ReactNode }) {
  const id = useContext(MessageId);
  const [note, setNote] = useState('');
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; within: DOMRect } | null>(null);
  const timer = useRef(0);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const run = (action: LinkAction) => {
    setMenu(null);
    setNote('');
    window.clearTimeout(timer.current);
    const failed = action === 'copy' ? tr('没能复制', 'Could not copy it') : tr('没能打开', 'Could not open it');
    api
      .openLink(id, link, action)
      .then((r) => {
        setNote(!r.ok ? r.reason || failed : action === 'copy' ? tr('已复制', 'Copied') : '');
        if (r.ok) timer.current = window.setTimeout(() => setNote(''), 1800);
      })
      .catch(() => setNote(failed));
  };
  return (
    <>
      <span
        className="md-link"
        role="link"
        tabIndex={0}
        title={`${link}\n${tr('右键可复制', 'Right-click to copy')}`}
        onClick={() => {
          // Selecting the text of a link is not a click on it.
          if (window.getSelection()?.isCollapsed !== false) run('open');
        }}
        onContextMenu={(e) => {
          e.preventDefault();
          e.stopPropagation();
          const box = e.currentTarget.closest('.chat-bubble')?.parentElement || document.body;
          setMenu({ at: { x: e.clientX, y: e.clientY }, within: box.getBoundingClientRect() });
        }}
        onKeyDown={(e) => {
          if (e.key === 'Enter') run('open');
        }}
      >
        {children}
      </span>
      {menu && <LinkMenu link={link} {...menu} onPick={run} onClose={() => setMenu(null)} />}
      {note && <span className="md-link-note" role="status">{note}</span>}
    </>
  );
}

/** Addresses and full paths written out as they are. An address ends at a space or at Chinese
 * text; a path may hold Chinese names, so it ends at a space or at punctuation. */
const BARE = /https?:\/\/[^\s<>"'`|\u3000-\u303f\u4e00-\u9fff\uff00-\uffef]+|(?<![\w/.:~<])(?:file:\/\/\/|~\/|\/(?:Users|private|tmp|Applications|Volumes)\/)[^\s<>"'`|*\u3000-\u303f\uff00-\uffef]+/g;

function bareLinks(text: string, key: string): ReactNode[] {
  const out: ReactNode[] = [];
  let last = 0;
  for (const m of text.matchAll(BARE)) {
    // Closing punctuation belongs to the sentence, a closing bracket only if it opened outside.
    let link = m[0].replace(/[.,;:!?]+$/, '');
    while (/[)\]]$/.test(link) && !/[([]/.test(link)) link = link.slice(0, -1).replace(/[.,;:!?]+$/, '');
    if (m.index > last) out.push(text.slice(last, m.index));
    out.push(<Link key={`${key}-b${m.index}`} link={link}>{link}</Link>);
    last = m.index + link.length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

const isBare = (s: string) => {
  const m = [...s.matchAll(BARE)];
  return m.length === 1 && m[0][0] === s;
};
/** What a click can open: not a jump inside another app's page (`#…`) or an app's own scheme. */
const opens = (url: string) => /^(https?:|mailto:|file:)/i.test(url) || !/^(#|[a-z][a-z0-9+.-]+:(?!\d))/i.test(url);

function inline(text: string, key: string, inLink = false): ReactNode[] {
  const out: ReactNode[] = [];
  let n = 0;
  const plain = (s: string) => out.push(...(inLink ? [s] : bareLinks(s, `${key}-${n++}`)));
  // `code`, **bold**, *italic*, [label](url) or [label](<path with spaces>)
  const re = /(`[^`\n]+`)|(\*\*[^*\n]+?\*\*)|(\*[^*\s][^*\n]*?\*)|(!?\[(?:[^\]\n]|\](?!\())+\]\((?:<[^>\n]+>|(?:[^()\n]|\([^()\n]*\))+)\))/g;
  let last = 0;
  for (let m = re.exec(text); m; m = re.exec(text)) {
    if (m.index > last) plain(text.slice(last, m.index));
    const tok = m[0];
    const k = `${key}-${n++}`;
    if (m[1]) {
      const code = tok.slice(1, -1);
      const body = <code key={k} className="md-code">{code}</code>;
      out.push(!inLink && isBare(code) ? <Link key={k} link={code}>{body}</Link> : body);
    }
    else if (m[2]) out.push(<strong key={k}>{inline(tok.slice(2, -2), k, inLink)}</strong>);
    else if (m[3]) out.push(<em key={k}>{inline(tok.slice(1, -1), k, inLink)}</em>);
    else {
      const label = inline(tok.slice(tok.indexOf('[') + 1, tok.indexOf('](')), k, true);
      const raw = tok.slice(tok.indexOf('](') + 2, -1).trim();
      const url = raw.startsWith('<') ? raw.slice(1, -1) : raw.replace(/\s+"[^"]*"$/, '');
      out.push(!inLink && opens(url) ? <Link key={k} link={url}>{label}</Link> : <span key={k}>{label}</span>);
    }
    last = m.index + tok.length;
  }
  if (last < text.length) plain(text.slice(last));
  return out;
}

type ListItem = { depth: number; ordered: boolean; text: string };

function renderList(items: ListItem[], key: string): ReactNode {
  // Nest by indent: items deeper than the first one hang under the item before them.
  const base = items[0].depth;
  const groups: { item: ListItem; children: ListItem[] }[] = [];
  for (const it of items) {
    if (it.depth > base && groups.length) groups[groups.length - 1].children.push(it);
    else groups.push({ item: it, children: [] });
  }
  const Tag = items[0].ordered ? 'ol' : 'ul';
  return (
    <Tag key={key} className="md-list">
      {groups.map((g, i) => (
        <li key={i}>
          {inline(g.item.text, `${key}-${i}`)}
          {g.children.length > 0 && renderList(g.children, `${key}-${i}c`)}
        </li>
      ))}
    </Tag>
  );
}

function blocks(src: string): ReactNode[] {
  const lines = src.replace(/\r\n?/g, '\n').split('\n');
  const out: ReactNode[] = [];
  let para: string[] = [];
  let list: ListItem[] = [];
  let k = 0;
  const flushPara = () => {
    if (para.length) {
      const key = `p${k++}`;
      out.push(
        <p key={key}>
          {para.map((l, i) => (
            <Fragment key={i}>
              {i > 0 && <br />}
              {inline(l, `${key}-${i}`)}
            </Fragment>
          ))}
        </p>
      );
    }
    para = [];
  };
  const flushList = () => {
    if (list.length) out.push(renderList(list, `l${k++}`));
    list = [];
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const fence = line.match(/^\s*```/);
    if (fence) {
      flushPara();
      flushList();
      const body: string[] = [];
      i++;
      while (i < lines.length && !/^\s*```/.test(lines[i])) body.push(lines[i++]);
      out.push(<pre key={`c${k++}`} className="md-pre"><code>{body.join('\n')}</code></pre>);
      continue;
    }
    if (/^\s*\|.*\|\s*$/.test(line)) {
      flushPara();
      flushList();
      const rows: string[][] = [];
      while (i < lines.length && /^\s*\|.*\|\s*$/.test(lines[i])) {
        const cells = lines[i].trim().slice(1, -1).split('|').map((c) => c.trim());
        if (!cells.every((c) => /^:?-{2,}:?$/.test(c))) rows.push(cells);
        i++;
      }
      i--;
      const [head, ...rest] = rows;
      const key = `t${k++}`;
      out.push(
        <div key={key} className="md-table-wrap">
          <table className="md-table">
            <thead><tr>{head.map((c, j) => <th key={j}>{inline(c, `${key}-h${j}`)}</th>)}</tr></thead>
            <tbody>
              {rest.map((r, ri) => (
                <tr key={ri}>{r.map((c, j) => <td key={j}>{inline(c, `${key}-${ri}-${j}`)}</td>)}</tr>
              ))}
            </tbody>
          </table>
        </div>
      );
      continue;
    }
    if (!line.trim()) {
      flushPara();
      flushList();
      continue;
    }
    const h = line.match(/^\s{0,3}(#{1,6})\s+(.*)$/);
    if (h) {
      flushPara();
      flushList();
      out.push(<div key={`h${k++}`} className={`md-h md-h${Math.min(h[1].length, 3)}`}>{inline(h[2], `h${k}`)}</div>);
      continue;
    }
    if (/^\s*(-\s*){3,}$|^\s*(\*\s*){3,}$|^\s*(_\s*){3,}$/.test(line)) {
      flushPara();
      flushList();
      out.push(<hr key={`r${k++}`} className="md-hr" />);
      continue;
    }
    const q = line.match(/^\s*>\s?(.*)$/);
    if (q) {
      flushPara();
      flushList();
      const body = [q[1]];
      while (i + 1 < lines.length && /^\s*>/.test(lines[i + 1])) body.push(lines[++i].replace(/^\s*>\s?/, ''));
      out.push(<blockquote key={`q${k++}`} className="md-quote">{blocks(body.join('\n'))}</blockquote>);
      continue;
    }
    const li = line.match(/^(\s*)([-*•]|\d+[.)])\s+(.*)$/);
    if (li) {
      flushPara();
      list.push({ depth: li[1].replace(/\t/g, '  ').length, ordered: /\d/.test(li[2]), text: li[3] });
      continue;
    }
    if (list.length && /^\s{2,}\S/.test(line)) {
      list[list.length - 1].text += ' ' + line.trim();
      continue;
    }
    flushList();
    para.push(line.trim());
  }
  flushPara();
  flushList();
  return out;
}

export function MessageText({ id, text, markdown }: { id: string; text: string; markdown: boolean }) {
  const [open, setOpen] = useState(false);
  const long = text.length > FOLD_CHARS || text.split('\n').length > FOLD_LINES;
  return (
    <div className={`chat-text ${markdown ? 'is-md' : ''}`}>
      <div className={long && !open ? 'chat-text-fold' : undefined}>
        <MessageId.Provider value={id}>{markdown ? blocks(text) : bareLinks(text, 'u')}</MessageId.Provider>
      </div>
      {long && (
        <button type="button" className="chat-fold-btn" onClick={() => setOpen((v) => !v)}>
          {open ? tr('收起', 'Show less') : tr('展开全文', 'Show more')}
        </button>
      )}
    </div>
  );
}
