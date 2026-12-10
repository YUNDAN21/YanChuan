export type MainView = 'meeting' | 'chat' | 'settings' | 'profiles';

export const viewTitles: Record<MainView, string> = {
  meeting: '会议转写', chat: '会议问答', settings: '设置', profiles: 'API 配置',
};

export function createViewState(initial: MainView = 'meeting') {
  let view = initial;
  let question = '';
  const listeners = new Set<() => void>();
  function show(next: MainView) {
    if (view === next) return;
    view = next;
    listeners.forEach(listener => listener());
  }
  return {
    snapshot: () => view,
    question: () => question,
    setQuestion(update: string | ((previous: string) => string)) {
      const next = typeof update === 'function' ? update(question) : update;
      if (next === question) return;
      question = next;
      listeners.forEach(listener => listener());
    },
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    show,
    back: () => show(view === 'profiles' ? 'settings' : 'meeting'),
    toggleSettings: () => show(view === 'settings' || view === 'profiles' ? 'meeting' : 'settings'),
  };
}

export function describeView(view: MainView, preparation?: { text: string; started: number }, now = Date.now()) {
  const detail = preparation ? `${preparation.text} · ${Math.round(Math.max(0, now - preparation.started) / 1000)}s` : viewTitles[view];
  return {
    title: viewTitles[view],
    detail,
    windowTitle: '言川 · ' + detail,
    backLabel: view === 'meeting' ? null : view === 'profiles' ? '返回 AI 连接' : '返回会议记录',
    settingsSelected: view === 'settings' || view === 'profiles',
  };
}
