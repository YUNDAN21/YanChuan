export type MainView = 'meeting' | 'chat' | 'settings' | 'profiles';

export const viewTitles: Record<MainView, string> = {
  meeting: '会议转写', chat: '会议问答', settings: '设置', profiles: 'API 配置',
};

export function createViewState(initial: MainView = 'meeting') {
  let view = initial;
  const listeners = new Set<() => void>();
  function show(next: MainView) {
    if (view === next) return;
    view = next;
    listeners.forEach(listener => listener());
  }
  return {
    snapshot: () => view,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    show,
    back: () => show(view === 'profiles' ? 'settings' : 'meeting'),
    toggleSettings: () => show(view === 'settings' || view === 'profiles' ? 'meeting' : 'settings'),
  };
}

export function describeView(view: MainView) {
  return {
    title: viewTitles[view],
    windowTitle: '言川 · ' + viewTitles[view],
    backLabel: view === 'meeting' ? null : view === 'profiles' ? '返回 AI 连接' : '返回会议记录',
    settingsSelected: view === 'settings' || view === 'profiles',
  };
}
