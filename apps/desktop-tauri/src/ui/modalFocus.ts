export interface ModalFocusCandidate {
  explicit: boolean;
  inBody: boolean;
  isClose: boolean;
  isActiveTab: boolean;
  isTab: boolean;
}

export function selectInitialModalFocusIndex(candidates: readonly ModalFocusCandidate[]): number {
  const explicit = candidates.findIndex(item => item.explicit);
  if (explicit !== -1) return explicit;
  const bodyControl = candidates.findIndex(item => item.inBody && !item.isClose && !item.isActiveTab && !item.isTab);
  if (bodyControl !== -1) return bodyControl;
  const nonCloseAction = candidates.findIndex(item => !item.inBody && !item.isClose && !item.isActiveTab && !item.isTab);
  if (nonCloseAction !== -1) return nonCloseAction;
  return -1;
}

export function shouldCloseOnBackdrop(options: {
  backdropClose: boolean;
  busy: boolean;
  downOnBackdrop: boolean;
  upOnBackdrop: boolean;
}): boolean {
  return options.backdropClose && !options.busy && options.downOnBackdrop && options.upOnBackdrop;
}

export function shouldCloseOnEscape(options: {
  busy: boolean;
  isTopmost: boolean;
  defaultPrevented: boolean;
}): boolean {
  return !options.defaultPrevented && options.isTopmost && !options.busy;
}

export function nextTabIndex(currentIndex: number, count: number, shiftKey: boolean): number {
  if (count <= 0) return -1;
  if (currentIndex < 0 || currentIndex >= count) return shiftKey ? count - 1 : 0;
  if (shiftKey && currentIndex === 0) return count - 1;
  if (!shiftKey && currentIndex === count - 1) return 0;
  return -1;
}
