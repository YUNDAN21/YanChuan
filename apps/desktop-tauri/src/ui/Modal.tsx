import { useEffect, useId, useRef, type ReactNode } from 'react';
import { createPortal } from 'react-dom';

const focusable = 'button, a[href], input, select, textarea, summary, [tabindex], [contenteditable="true"]';
const dialogs: HTMLElement[] = [];

export function Modal({ title, children, footer, description, className = '', role = 'dialog', onClose }: {
  title: string; children?: ReactNode; footer?: ReactNode; description?: ReactNode;
  className?: string; role?: 'dialog' | 'alertdialog'; onClose: () => void;
}) {
  const id = useId();
  const panel = useRef<HTMLElement>(null);
  useEffect(() => {
    const node = panel.current!;
    const previous = document.activeElement;
    dialogs.push(node);
    const first = Array.from(node.querySelectorAll<HTMLElement>(focusable))
      .find(item => item.tabIndex >= 0 && !item.matches(':disabled') && item.getClientRects().length > 0);
    (node.querySelector<HTMLElement>('[data-modal-focus]:not(:disabled)') ?? first ?? node).focus();
    const containFocus = (event: FocusEvent) => {
      if (dialogs[dialogs.length - 1] === node && !node.contains(event.target as Node)) node.focus();
    };
    document.addEventListener('focusin', containFocus);
    return () => {
      document.removeEventListener('focusin', containFocus);
      dialogs.splice(dialogs.indexOf(node), 1);
      if (previous instanceof HTMLElement && previous.isConnected) previous.focus();
    };
  }, []);

  const dialog = <div className="ui-modal-backdrop"><section ref={panel} tabIndex={-1}
    className={`ui-modal ${className}`} role={role} aria-modal="true" aria-labelledby={id}
    aria-describedby={description === undefined ? undefined : id + '-description'}
    onKeyDown={event => {
      if (event.defaultPrevented || dialogs[dialogs.length - 1] !== panel.current) return;
      if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); onClose(); }
      if (event.key !== 'Tab') return;
      const items = Array.from(event.currentTarget.querySelectorAll<HTMLElement>(focusable))
        .filter(item => item.tabIndex >= 0 && !item.matches(':disabled') && item.getClientRects().length > 0);
      const index = items.indexOf(document.activeElement as HTMLElement);
      if (index === -1 || (event.shiftKey ? index === 0 : index === items.length - 1)) {
        event.preventDefault();
        (items[event.shiftKey ? items.length - 1 : 0] ?? event.currentTarget).focus();
      }
    }}>
    <h2 className="ui-modal-title" id={id}>{title}</h2>
    <div className="ui-modal-body">
      {description !== undefined && <p className="ui-modal-description" id={id + '-description'}>{description}</p>}
      {children}
    </div>
    {footer && <footer className="ui-modal-footer">{footer}</footer>}
  </section></div>;
  return typeof document === 'undefined' ? dialog : createPortal(dialog, document.body);
}
