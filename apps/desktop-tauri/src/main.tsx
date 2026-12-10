import ReactDOM from 'react-dom/client';
import App from './App';
import { startup_info } from './protocol/client';
import { isTauri } from './bridge';
import { listenForUiErrors } from './uiDiagnostics';
import './App.css';

if (isTauri) listenForUiErrors();

async function main() {
  const startup = await startup_info();
  document.documentElement.dataset.theme = startup.theme;
  if (startup.accent) {
    document.documentElement.style.setProperty('--system-accent-light', startup.accent.light);
    document.documentElement.style.setProperty('--system-accent-dark', startup.accent.dark);
  }
  ReactDOM.createRoot(document.getElementById('root')!).render(<App startup={startup} />);
}
void main().catch(error => {
  document.documentElement.dataset.theme = 'light';
  const panel = document.createElement('div'); panel.className = 'startup-error';
  const title = document.createElement('h1'); title.className = 'shell-heading'; title.textContent = '无法连接本地后端';
  const detail = document.createElement('p'); detail.textContent = String(error);
  const retry = document.createElement('button'); retry.className = 'ui-button'; retry.textContent = '重新连接'; retry.onclick = () => location.reload();
  panel.append(title, detail, retry); document.getElementById('root')!.replaceChildren(panel);
});
