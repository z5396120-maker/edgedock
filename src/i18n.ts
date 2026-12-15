/**
 * Chinese / English, always the system language. Text is written in place as
 * `tr('中文', 'English')`.
 */
export type Lang = 'zh' | 'en';

function resolve(): Lang {
  const langs = typeof navigator === 'undefined' ? [] : navigator.languages?.length ? navigator.languages : [navigator.language];
  return /^zh\b/i.test(langs[0] || '') ? 'zh' : 'en';
}

export const lang: Lang = resolve();

export function tr(zh: string, en: string): string {
  return lang === 'en' ? en : zh;
}

/** Tells the board's backend which language to use. */
export function announceLang(): void {
  void fetch('/api/lang', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ lang }) }).catch(
    () => {}
  );
}
