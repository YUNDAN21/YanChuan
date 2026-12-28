export type MainView = 'meeting' | 'chat' | 'settings' | 'profiles';

export const viewTitles: Record<MainView, string> = {
  meeting: '会议转写', chat: '会议问答', settings: '设置', profiles: 'API 配置',
};

export interface MenuAnchorRect {
  left: number;
  right: number;
  top: number;
  bottom: number;
}

export interface MenuSize {
  width: number;
  height: number;
}

export interface MenuPlacement {
  left: number;
  top: number;
  placement: 'bottom' | 'top';
  maxHeight: number;
}

export function computeMenuPosition(
  anchor: MenuAnchorRect,
  menu: MenuSize,
  viewport: MenuSize,
  margin = 8,
  gap = 4,
): MenuPlacement {
  const maxHeight = Math.max(120, viewport.height - margin * 2);
  const effectiveHeight = Math.min(menu.height, maxHeight);
  const spaceBelow = viewport.height - anchor.bottom - margin;
  const spaceAbove = anchor.top - margin;
  const openBelow = effectiveHeight + gap <= spaceBelow || spaceBelow >= spaceAbove;
  const rawTop = openBelow ? anchor.bottom + gap : anchor.top - effectiveHeight - gap;
  const top = Math.max(margin, Math.min(rawTop, viewport.height - effectiveHeight - margin));
  const preferredLeft = anchor.right - anchor.left > 0 ? anchor.right - menu.width : anchor.left;
  const maxLeft = Math.max(margin, viewport.width - menu.width - margin);
  const left = Math.max(margin, Math.min(preferredLeft, maxLeft));
  return { left, top, placement: openBelow ? 'bottom' : 'top', maxHeight };
}

export function createViewState(initial: MainView = 'meeting') {
  let view = initial;
  const drafts = new Map<string, string>();
  const listeners = new Set<() => void>();
  const draftKey = (meetingId?: string | null) => meetingId ?? '';
  function notify() {
    listeners.forEach(listener => listener());
  }
  function show(next: MainView) {
    if (view === next) return;
    view = next;
    notify();
  }
  return {
    snapshot: () => view,
    question: (meetingId?: string | null) => drafts.get(draftKey(meetingId)) ?? '',
    setQuestion(update: string | ((previous: string) => string), meetingId?: string | null) {
      const key = draftKey(meetingId);
      const previous = drafts.get(key) ?? '';
      const next = typeof update === 'function' ? update(previous) : update;
      if (next === previous) return;
      if (next) drafts.set(key, next);
      else drafts.delete(key);
      notify();
    },
    clearQuestion(meetingId?: string | null) {
      const key = draftKey(meetingId);
      if (!drafts.delete(key)) return;
      notify();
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
