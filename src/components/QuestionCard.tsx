import { useState } from 'react';
import type { PendingQuestion } from '../types';
import { tr } from '../i18n';

const RECOMMENDED = /\s*[(（]\s*(recommended|推荐)\s*[)）]\s*/i;

/** The multiple-choice question a session is waiting on, answered from the board the way the
 * original app does it: one question at a time, numbered options, "其他" for your own words. */
export function QuestionCard({
  pending,
  disabled,
  onSubmit,
  answerIn,
}: {
  pending: PendingQuestion;
  disabled: boolean;
  /** Set when the question can only be answered in the original app (Claude's question dialog
   * takes no outside answer): the options are shown to read, and the button opens that app. */
  answerIn?: { app: string; open: () => void };
  /** text: the answer as a message; answers[i]: what was picked / written for question i. */
  onSubmit: (text: string, answers: { selected: string[]; other: string }[]) => void;
}) {
  const qs = pending.questions;
  const [at, setAt] = useState(0);
  const [picked, setPicked] = useState<string[][]>(() => qs.map(() => []));
  const [other, setOther] = useState<string[]>(() => qs.map(() => ''));
  const q = qs[at];
  if (!q) return null;

  const answerOf = (i: number) => {
    const typed = other[i].trim();
    return [...picked[i], ...(typed ? [typed] : [])];
  };
  const ready = answerOf(at).length > 0;
  const last = at === qs.length - 1;

  const toggle = (label: string) =>
    setPicked((all) =>
      all.map((sel, i) => {
        if (i !== at) return sel;
        if (q.multiSelect) return sel.includes(label) ? sel.filter((l) => l !== label) : [...sel, label];
        return sel[0] === label ? [] : [label];
      })
    );

  const allAnswered = qs.every((_, i) => answerOf(i).length > 0);
  /** Enter / the arrow beside "其他": next question, or send on the last one. */
  const advance = () => {
    if (!ready) return;
    if (!last) setAt(at + 1);
    else if (allAnswered && !disabled) submit();
  };

  const submit = () => {
    const lines = qs.map((item, i) =>
      tr(
        `「${item.header || `问题 ${i + 1}`}」${item.question}\n→ ${answerOf(i).join('、') || '（未选）'}`,
        `[${item.header || `Question ${i + 1}`}] ${item.question}\n→ ${answerOf(i).join(', ') || '(no answer)'}`
      )
    );
    onSubmit(
      tr(`我在 EdgeDock 里回答了你的选择题：\n${lines.join('\n')}`, `I answered your questions in EdgeDock:\n${lines.join('\n')}`),
      qs.map((_, i) => ({ selected: picked[i], other: other[i].trim() }))
    );
  };

  return (
    <section className="ask-card" aria-label={tr('等你回答的选择题', 'Questions waiting for your answer')}>
      {qs.length > 1 && (
        <div className="ask-tabs" role="tablist">
          {qs.map((item, i) => (
            <button
              key={i}
              type="button"
              role="tab"
              aria-selected={i === at}
              className={`ask-tab ${i === at ? 'is-on' : ''} ${answerOf(i).length ? 'is-done' : ''}`}
              onClick={() => setAt(i)}
            >
              {item.header || tr(`问题 ${i + 1}`, `Question ${i + 1}`)}
            </button>
          ))}
        </div>
      )}
      {qs.length === 1 && q.header && <span className="ask-chip">{q.header}</span>}
      <p className="ask-question">{q.question}</p>
      <div className="ask-options" role={q.multiSelect ? 'group' : 'radiogroup'}>
        {q.options.map((opt, n) => {
          const on = picked[at].includes(opt.label);
          const recommended = RECOMMENDED.test(opt.label);
          return (
            <button
              key={opt.label}
              type="button"
              role={q.multiSelect ? 'checkbox' : 'radio'}
              aria-checked={on}
              className={`ask-option ${on ? 'is-on' : ''}`}
              disabled={Boolean(answerIn)}
              onClick={() => toggle(opt.label)}
            >
              <span className={`ask-key ${q.multiSelect ? 'is-box' : ''}`}>{on ? '✓' : n + 1}</span>
              <span className="ask-text">
                <span className="ask-label">
                  {opt.label.replace(RECOMMENDED, '')}
                  {recommended && <span className="ask-rec">{tr('推荐', 'Recommended')}</span>}
                </span>
                {opt.description && <span className="ask-desc">{opt.description}</span>}
              </span>
            </button>
          );
        })}
        {!answerIn && <label className={`ask-option ask-other ${other[at].trim() ? 'is-on' : ''}`}>
          <span className="ask-key">{q.options.length + 1}</span>
          <input
            value={other[at]}
            placeholder={tr('其他，直接写你的想法…', 'Something else? Type your answer…')}
            onChange={(e) => {
              const v = e.target.value;
              setOther((all) => all.map((t, i) => (i === at ? v : t)));
              if (!q.multiSelect && v.trim()) setPicked((all) => all.map((sel, i) => (i === at ? [] : sel)));
            }}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && !e.nativeEvent.isComposing) {
                e.preventDefault();
                advance();
              }
            }}
          />
          {other[at].trim() && (
            <button
              type="button"
              className="ask-other-send"
              aria-label={last ? tr('发送回答', 'Send answer') : tr('下一题', 'Next question')}
              title={last ? tr('发送回答（回车）', 'Send answer (Return)') : tr('下一题（回车）', 'Next question (Return)')}
              disabled={disabled || (last && !allAnswered)}
              onClick={(e) => {
                e.preventDefault();
                advance();
              }}
            >
              {last ? tr('发送', 'Send') : tr('下一题', 'Next')}
            </button>
          )}
        </label>}
      </div>
      {answerIn ? (
      <div className="ask-foot">
        <span className="ask-hint">{tr(`${answerIn.app} 的选择题只能在 ${answerIn.app} 里点选，这里先看题`, `${answerIn.app} questions can only be answered in ${answerIn.app}. You can read them here.`)}</span>
        {at > 0 && (
          <button type="button" className="ask-btn" onClick={() => setAt(at - 1)}>
            {tr('上一题', 'Back')}
          </button>
        )}
        {!last && (
          <button type="button" className="ask-btn" onClick={() => setAt(at + 1)}>
            {tr('下一题', 'Next')}
          </button>
        )}
        <button type="button" className="ask-btn is-primary" onClick={answerIn.open}>
          {tr(`去 ${answerIn.app} 回答`, `Answer in ${answerIn.app}`)}
        </button>
      </div>
      ) : (
      <div className="ask-foot">
        <span className="ask-hint">{q.multiSelect ? tr('可多选', 'Pick any') : tr('单选', 'Pick one')} · {tr('回答会送回原会话', 'Your answer goes back to the session')}</span>
        {at > 0 && (
          <button type="button" className="ask-btn" onClick={() => setAt(at - 1)}>
            {tr('上一题', 'Back')}
          </button>
        )}
        {last ? (
          <button
            type="button"
            className="ask-btn is-primary"
            disabled={disabled || !allAnswered}
            onClick={submit}
          >
            {tr('提交', 'Submit')}
          </button>
        ) : (
          <button type="button" className="ask-btn is-primary" disabled={!ready} onClick={() => setAt(at + 1)}>
            {tr('下一题', 'Next')}
          </button>
        )}
      </div>
      )}
    </section>
  );
}
