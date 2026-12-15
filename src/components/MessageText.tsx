import { Fragment, useState, type ReactNode } from 'react';
import { tr } from '../i18n';

/** A message laid out the way the agent apps show it: paragraphs, lists, headings, quotes,
 * code and tables from its Markdown, built as elements (never as HTML). Long messages fold. */

/** About fifteen lines of the panel: Chinese fills a line in far fewer characters. */
const FOLD_CHARS = 420;
const FOLD_LINES = 14;

function inline(text: string, key: string): ReactNode[] {
  const out: ReactNode[] = [];
  // `code`, **bold**, *italic*, [label](url)
  const re = /(`[^`\n]+`)|(\*\*[^*\n]+?\*\*)|(\*[^*\s][^*\n]*?\*)|(\[[^\]\n]+\]\([^)\s]+\))/g;
  let last = 0;
  let n = 0;
  for (let m = re.exec(text); m; m = re.exec(text)) {
    if (m.index > last) out.push(text.slice(last, m.index));
    const tok = m[0];
    const k = `${key}-${n++}`;
    if (m[1]) out.push(<code key={k} className="md-code">{tok.slice(1, -1)}</code>);
    else if (m[2]) out.push(<strong key={k}>{inline(tok.slice(2, -2), k)}</strong>);
    else if (m[3]) out.push(<em key={k}>{inline(tok.slice(1, -1), k)}</em>);
    else {
      const label = tok.slice(1, tok.indexOf(']('));
      const url = tok.slice(tok.indexOf('](') + 2, -1);
      out.push(<span key={k} className="md-link" title={url}>{label}</span>);
    }
    last = m.index + tok.length;
  }
  if (last < text.length) out.push(text.slice(last));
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

export function MessageText({ text, markdown }: { text: string; markdown: boolean }) {
  const [open, setOpen] = useState(false);
  const long = text.length > FOLD_CHARS || text.split('\n').length > FOLD_LINES;
  return (
    <div className={`chat-text ${markdown ? 'is-md' : ''}`}>
      <div className={long && !open ? 'chat-text-fold' : undefined}>{markdown ? blocks(text) : text}</div>
      {long && (
        <button type="button" className="chat-fold-btn" onClick={() => setOpen((v) => !v)}>
          {open ? tr('收起', 'Show less') : tr('展开全文', 'Show more')}
        </button>
      )}
    </div>
  );
}
