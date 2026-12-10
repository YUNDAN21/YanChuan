import { useEffect, useId, useRef, useState, type ReactNode } from 'react';

export function Flyout({ label, trigger, children, className = '', disabled, placement = 'bottom' }: {
  label: string; trigger: ReactNode; className?: string; disabled?: boolean; placement?: 'bottom' | 'top';
  children: (close: () => void) => ReactNode;
}) {
  const id = useId();
  const root = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const close = () => { setOpen(false); button.current?.focus(); };

  useEffect(() => {
    if (!open) return;
    content.current?.focus();
    const outside = (event: Event) => {
      if (!root.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener('pointerdown', outside);
    document.addEventListener('focusin', outside);
    return () => {
      document.removeEventListener('pointerdown', outside);
      document.removeEventListener('focusin', outside);
    };
  }, [open]);

  return <div className={`ui-flyout ui-flyout-${placement} ${className}`} ref={root} onKeyDown={event => {
    if (open && event.key === 'Escape' && !event.defaultPrevented) {
      event.preventDefault(); event.stopPropagation(); close();
    }
  }}>
    <button ref={button} type="button" className="ui-button" disabled={disabled} title={label} aria-label={label}
      aria-haspopup="dialog" aria-expanded={open} aria-controls={open ? id : undefined}
      onClick={() => setOpen(!open)}>{trigger}</button>
    {open && <div className="ui-flyout-content" id={id} ref={content} tabIndex={-1}
      role="dialog" aria-label={label}>{children(close)}</div>}
  </div>;
}
