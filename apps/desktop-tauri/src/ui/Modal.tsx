import { useEffect, useId, useLayoutEffect, useRef, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { IconButton } from './IconButton';
import {
  nextTabIndex,
  selectInitialModalFocusIndex,
  shouldCloseOnBackdrop,
  shouldCloseOnEscape,
} from './modalFocus';
import './Modal.css';

const focusable = 'button, a[href], input, select, textarea, summary, [tabindex], [contenteditable="true"]';
const dialogs: HTMLElement[] = [];

function isVisibleFocusable(item: HTMLElement): boolean {
  if (item.tabIndex < 0 || item.matches(':disabled') || item.getAttribute('aria-disabled') === 'true') return false;
  if (item.closest('[inert]') || item.getClientRects().length === 0) return false;
  return getComputedStyle(item).visibility !== 'hidden';
}

function isActiveTabElement(item: HTMLElement): boolean {
  const current = item.getAttribute('aria-current');
  return item.getAttribute('aria-selected') === 'true' ||
    item.getAttribute('aria-pressed') === 'true' ||
    (current !== null && current !== 'false');
}

function isTabElement(item: HTMLElement): boolean {
  return item.getAttribute('role') === 'tab' ||
    item.hasAttribute('data-modal-tab') ||
    item.closest('[role="tablist"]') !== null ||
    item.closest('[data-modal-tablist]') !== null;
}

export function Modal({
  title, children, footer, description, className = '', role = 'dialog', onClose, anchor,
  closable = role !== 'alertdialog',
  busy = false,
  backdropClose = false,
}: {
  anchor?: DOMRect;
  title: string; children?: ReactNode; footer?: ReactNode; description?: ReactNode;
  className?: string; role?: 'dialog' | 'alertdialog'; onClose: () => void;
  closable?: boolean;
  busy?: boolean;
  backdropClose?: boolean;
}) {
  const id = useId();
  const panel = useRef<HTMLElement>(null);
  const body = useRef<HTMLDivElement>(null);
  const backdropDown = useRef(false);
  const requestClose = () => { if (!busy) onClose(); };

  useLayoutEffect(() => {
    if (!anchor || !panel.current) return;
    const node = panel.current;
    const place = () => {
      const { width, height } = node.getBoundingClientRect();
      const top = anchor.bottom + height + 18 < window.innerHeight ? anchor.bottom + 6 : anchor.top - height - 6;
      node.style.left = Math.max(12, Math.min(anchor.left, window.innerWidth - width - 12)) + 'px';
      node.style.top = Math.max(12, Math.min(top, window.innerHeight - height - 12)) + 'px';
    };
    place();
    const observer = new ResizeObserver(place);
    observer.observe(node);
    window.addEventListener('resize', place);
    return () => { observer.disconnect(); window.removeEventListener('resize', place); };
  }, [anchor]);

  useEffect(() => {
    const node = panel.current!;
    const bodyNode = body.current;
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    dialogs.push(node);

    const items = Array.from(node.querySelectorAll<HTMLElement>(focusable)).filter(isVisibleFocusable);
    const activeInside = previous && node.contains(previous) && previous !== node ? previous : null;
    const targetIndex = selectInitialModalFocusIndex(items.map(item => ({
      explicit: item.hasAttribute('data-modal-focus') ||
        (item === activeInside && !item.hasAttribute('data-modal-close') && !isActiveTabElement(item) && !isTabElement(item)),
      inBody: !!bodyNode?.contains(item),
      isClose: item.hasAttribute('data-modal-close'),
      isActiveTab: isActiveTabElement(item),
      isTab: isTabElement(item),
    })));
    (targetIndex !== -1 ? items[targetIndex] : node).focus();

    const containFocus = (event: FocusEvent) => {
      if (dialogs[dialogs.length - 1] === node && !node.contains(event.target as Node)) node.focus();
    };
    document.addEventListener('focusin', containFocus);
    return () => {
      document.removeEventListener('focusin', containFocus);
      const index = dialogs.indexOf(node);
      if (index !== -1) dialogs.splice(index, 1);
      if (previous && previous.isConnected && !previous.matches(':disabled') && !previous.closest('[inert]')) {
        previous.focus();
      } else {
        const parent = dialogs[dialogs.length - 1];
        if (parent && parent.isConnected) parent.focus();
      }
    };
  }, []);

  const dialog = <div className="ui-modal-backdrop" data-anchored={!!anchor}
    onPointerDown={event => { backdropDown.current = event.target === event.currentTarget; }}
    onMouseDown={event => {
      if (event.target === event.currentTarget && (!backdropClose || busy)) event.preventDefault();
    }}
    onClick={event => {
      const canClose = shouldCloseOnBackdrop({
        backdropClose,
        busy,
        downOnBackdrop: backdropDown.current,
        upOnBackdrop: event.target === event.currentTarget,
      });
      backdropDown.current = false;
      if (canClose) onClose();
    }}>
    <section ref={panel} tabIndex={-1}
      className={`ui-modal ${className}`} role={role} aria-modal="true" aria-labelledby={id}
      data-closable={closable ? 'true' : undefined}
      aria-describedby={description === undefined ? undefined : id + '-description'}
      onKeyDown={event => {
        const isTopmost = dialogs[dialogs.length - 1] === panel.current;
        if (event.key === 'Escape') {
          if (isTopmost && !event.defaultPrevented) {
            event.preventDefault();
            event.stopPropagation();
            if (shouldCloseOnEscape({ busy, isTopmost, defaultPrevented: false })) onClose();
          }
          return;
        }
        if (event.defaultPrevented || !isTopmost || event.key !== 'Tab') return;
        const items = Array.from(event.currentTarget.querySelectorAll<HTMLElement>(focusable)).filter(isVisibleFocusable);
        const index = items.indexOf(document.activeElement as HTMLElement);
        const target = nextTabIndex(index, items.length, event.shiftKey);
        if (target !== -1) {
          event.preventDefault();
          (items[target] ?? event.currentTarget).focus();
        } else if (items.length === 0) {
          event.preventDefault();
          event.currentTarget.focus();
        }
      }}>
      <h2 className="ui-modal-title" id={id}>{title}</h2>
      <div className="ui-modal-body" ref={body}>
        {description !== undefined && <p className="ui-modal-description" id={id + '-description'}>{description}</p>}
        {children}
      </div>
      {footer && <footer className="ui-modal-footer">{footer}</footer>}
      {closable && <IconButton className="ui-modal-close" data-modal-close label="关闭" glyph="&#xE711;"
        disabled={busy} onClick={requestClose} />}
    </section>
  </div>;
  return typeof document === 'undefined' ? dialog : createPortal(dialog, document.body);
}
