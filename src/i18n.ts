/**
 * Chinese / English. Text is written in place as `tr('中文', 'English')`; the language follows
 * the system unless picked in the rail's menu, and switching reloads the page.
 */
export type Lang = 'zh' | 'en';
export type LangSetting = 'auto' | Lang;

const KEY = 'edgedock-lang';

export function langSetting(): LangSetting {
  try {
    const v = localStorage.getItem(KEY);
    if (v === 'zh' || v === 'en') return v;
  } catch {
    /* storage off */
  }
  return 'auto';
}

function resolve(): Lang {
  const set = langSetting();
  if (set !== 'auto') return set;
  const langs = typeof navigator === 'undefined' ? [] : navigator.languages?.length ? navigator.languages : [navigator.language];
  return /^zh\b/i.test(langs[0] || '') ? 'zh' : 'en';
}

export const lang: Lang = resolve();

export function tr(zh: string, en: string): string {
  return lang === 'en' ? en : zh;
}

/** Tells the board's backend and the Mac app which language to use. */
export function announceLang(): void {
  void fetch('/api/lang', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ lang }) }).catch(
    () => {}
  );
  const shell = (window as unknown as { webkit?: { messageHandlers?: { edgedock?: { postMessage: (m: unknown) => void } } } }).webkit
    ?.messageHandlers?.edgedock;
  shell?.postMessage({ lang, langSetting: langSetting() });
}

export function setLang(next: LangSetting): void {
  try {
    if (next === 'auto') localStorage.removeItem(KEY);
    else localStorage.setItem(KEY, next);
  } catch {
    /* storage off */
  }
  window.location.reload();
}
