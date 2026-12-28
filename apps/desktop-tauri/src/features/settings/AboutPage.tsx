import { lazy, Suspense, useState, type ReactNode } from 'react';
import appIcon from '../../../src-tauri/icons/128x128.png';
import { openUrl } from '@tauri-apps/plugin-opener';
import { isTauri } from '../../bridge';
import { clipboard_write, open_backend_log } from '../../protocol/client';
import { notify, run } from '../../state/actions';
import { Modal } from '../../ui/Modal';
import { IconButton } from '../../ui/IconButton';
import type { AppUpdates } from './useAppUpdates';
import { projectUrl, releaseUrl, untilCheck } from './updates';
import './about.css';

const Details = lazy(() => import('./AboutDetails'));

function External({ href, children, className = 'about-link' }: {
  href: string; children: ReactNode; className?: string;
}) {
  return <a className={className} href={href} target="_blank" rel="noopener noreferrer" onClick={event => {
    if (!isTauri) return;
    event.preventDefault();
    void openUrl(href).catch(() => notify('无法打开浏览器，请检查默认浏览器设置。'));
  }}>{children}</a>;
}

function Switch({ label, checked, onChange }: { label: string; checked: boolean; onChange: (on: boolean) => void }) {
  return <button type="button" className="ui-button ft-settings-switch" role="switch" aria-label={label}
    aria-checked={checked} onClick={() => onChange(!checked)}>
    <span aria-hidden="true" />{checked ? '开启' : '关闭'}
  </button>;
}

function Row({ glyph, title, description, children }: {
  glyph?: string; title: ReactNode; description?: ReactNode; children: ReactNode;
}) {
  return <div className="about-row">
    <i className="ui-glyph" aria-hidden="true">{glyph}</i>
    <div className="about-label"><strong>{title}</strong>{description && <p>{description}</p>}</div>
    <div className="about-control">{children}</div>
  </div>;
}

export function UpdateNotice({ version, onDismiss }: { version: string; onDismiss: () => void }) {
  return <div className="ui-info-bar about-notice" role="status">
    <i className="ui-glyph" aria-hidden="true">&#xE896;</i>
    <span>言川 {version} 已发布</span>
    <External href={releaseUrl(version)}>前往 GitHub 下载</External>
    <IconButton className="ui-info-dismiss" label="忽略此版本的提示" glyph="&#xE711;" onClick={onDismiss} />
  </div>;
}

type Panel = 'license' | 'guide' | 'changes';
export function AboutDialog({ panel, version, onClose }: { panel: Panel; version: string; onClose: () => void }) {
  const titles = { license: '软件许可', guide: '快速上手', changes: '言川 ' + version + ' 的新功能' };
  const href = panel === 'guide' ? projectUrl + '#首次使用'
    : panel === 'changes' ? projectUrl + '/blob/main/CHANGELOG.md' : 'https://www.gnu.org/licenses/gpl-3.0.html';
  return <Modal title={titles[panel]} className="about-dialog" onClose={onClose} backdropClose
    footer={<>
      <External href={href}>{panel === 'guide' ? '完整使用指南' : panel === 'changes' ? '全部更新记录' : '在 GNU 官网查看'}</External>
      <button type="button" className="ui-button" data-modal-focus onClick={onClose}>关闭</button>
    </>}>
    <Suspense fallback={<p className="ui-modal-description">正在加载…</p>}>
      <Details panel={panel} version={version} />
    </Suspense>
  </Modal>;
}

function statusText(version: string, updates: AppUpdates) {
  if (updates.checking) return '正在检查更新…';
  if (updates.error) return updates.error;
  if (updates.available) return '发现新版本 ' + updates.available;
  if (!updates.prefs.checked) return '通过 GitHub 获取最新正式版';
  if (!untilCheck(updates.prefs.checked) || updates.prefs.attempted > updates.prefs.checked) {
    return '上次查到的正式版为 ' + updates.prefs.latest;
  }
  return updates.prefs.latest === version ? '已是最新版本' : '最新正式版为 ' + updates.prefs.latest;
}

export function AboutPage({ version, updates }: { version: string; updates: AppUpdates }) {
  const [panel, setPanel] = useState<Panel | null>(null);
  const { prefs, checking, check, available, error } = updates;
  const channel = version.split('+')[0].includes('-') ? '预览版' : '正式版';
  const checked = prefs.checked ? new Date(prefs.checked).toLocaleString('zh-CN',
    { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit', hour12: false }) : '';
  const copy = () => void run(async () => {
    const text = '言川 ' + version + ' · ' + channel + ' · Windows x64';
    if (isTauri) await clipboard_write({ text });
    else await navigator.clipboard.writeText(text);
    notify('已复制版本信息');
  });
  return <div className="about-page">
    <h2>关于与更新</h2>
    <header className="about-product">
      <img src={appIcon} width="86" height="86" alt="" />
      <div>
        <h3>言川 <small>YanChuan</small></h3>
        <p>Windows 实时字幕与会议记录</p>
        <p className="about-version">版本 {version} · {channel} · Windows x64
          <IconButton label="复制版本信息" glyph="&#xE8C8;" onClick={copy} /></p>
        <p className="about-legal">© 2026 YanChuan contributors</p>
        <div className="about-links">
          <External href={projectUrl + '/tree/main'}>源代码</External>
          <button className="about-link" type="button" onClick={() => setPanel('license')}>GPL 3.0 许可证</button>
          <External href={projectUrl + '#致谢与交流'}>开源致谢</External>
        </div>
      </div>
      <External className="ui-button about-star" href={projectUrl}>
        <i className="ui-glyph" aria-hidden="true">&#xE734;</i>在 GitHub 上加星
      </External>
    </header>

    <section className="about-group" aria-label="版本更新">
      <Row glyph="&#xE896;" title="版本更新" description={<span role="status" className={available && !error ? 'about-new' : ''}>
        {statusText(version, updates)}{checked && !checking && !error && ' · 上次检查 ' + checked}</span>}>
        {error && <External href={projectUrl + '/releases'}>查看发布页</External>}
        {available && !error && <External className="ui-button accent" href={releaseUrl(available)}>前往 GitHub 下载</External>}
        <button type="button" className="ui-button" disabled={checking} onClick={() => void check()}>
          {checking && <span className="spinner" />}{checking ? '检查中…' : '检查更新'}
        </button>
      </Row>
      <Row title="每日自动检查" description="言川运行时每天检查一次。发现新版时提醒，由你决定何时下载。">
        <Switch label="每日自动检查" checked={prefs.automatic} onChange={updates.setAutomatic} />
      </Row>
      <Row title="更新后显示新功能" description="升级后首次启动时显示一次。">
        <button type="button" className="about-link" onClick={() => setPanel('changes')}>本版新功能</button>
        <Switch label="更新后显示新功能" checked={prefs.highlights} onChange={updates.setHighlights} />
      </Row>
    </section>
    {updates.storageError && <p role="alert">未能保存更新设置，本次更改仅在当前窗口有效。</p>}

    <section className="about-group" aria-label="使用帮助">
      <Row glyph="&#xE82D;" title="快速上手" description="准备模型、选择音源，开始字幕或会议转写。">
        <button className="ui-button" type="button" onClick={() => setPanel('guide')}>查看指南</button>
      </Row>
      <Row glyph="&#xE939;" title="反馈问题与建议" description="在 GitHub 提交问题前，请隐去会议内容和个人信息。">
        <button className="about-link" type="button" onClick={() => void run(open_backend_log)}>诊断日志</button>
        <External className="ui-button" href={projectUrl + '/issues/new'}>提交反馈</External>
      </Row>
    </section>
    {panel && <AboutDialog panel={panel} version={version} onClose={() => setPanel(null)} />}
  </div>;
}
