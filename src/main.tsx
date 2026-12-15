import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import App from './App';
import { announceLang, lang } from './i18n';
import './styles.css';
import './components/dock-details.css';
import './components/dock-glass.css';

// Called VibePlan Studio before: the look you picked comes along once.
try {
  for (const key of ['ui-skin', 'dock-tone']) {
    const old = localStorage.getItem(`vibeplan-${key}`);
    if (old !== null && localStorage.getItem(`edgedock-${key}`) === null) localStorage.setItem(`edgedock-${key}`, old);
  }
  // A language picked in the old settings menu: the system decides now.
  localStorage.removeItem('edgedock-lang');
  const done = localStorage.getItem('vibeplan.doneNextSteps');
  if (done !== null && localStorage.getItem('edgedock.doneNextSteps') === null) localStorage.setItem('edgedock.doneNextSteps', done);
} catch {
  /* storage off */
}

document.documentElement.lang = lang === 'en' ? 'en' : 'zh-CN';
announceLang();

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>
);
